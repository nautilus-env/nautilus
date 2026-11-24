//! Moving running executables out of a package manager's way on Windows.
//!
//! Windows refuses to overwrite or delete an executable while it runs, but lets
//! it be renamed, also into another directory of the same volume. pip, cargo and
//! dist's installer all fail on the running `nautilus.exe` (pip half-way, with
//! the wrapper and the binary package at different versions), and npm leaves
//! the old package behind. So before they run, each binary they replace moves
//! into a directory of Nautilus's own (or beside itself as `<name>.old` on
//! another volume) and a copy of it takes its place: the copy runs nowhere, so
//! the package manager can replace it, and the install keeps a working binary
//! even when this process is killed half-way. The moved binaries are listed as
//! soon as they move and deleted once nothing runs them any more: right after
//! the update when possible, otherwise by a later `nautilus` start.

use anyhow::{Context, Result};
use std::{
    fs,
    path::{Path, PathBuf},
};

/// The file, inside the directory binaries move to, that lists the moved
/// binaries still waiting to be deleted.
const PENDING_FILE: &str = "pending-removal.txt";

#[derive(Debug)]
struct Moved {
    original: PathBuf,
    aside: PathBuf,
}

/// Binaries moved out of the way, until [`MovedAside::restore`] puts back the
/// ones the update removed or [`MovedAside::finish`] deletes them.
#[derive(Debug)]
#[must_use]
pub(super) struct MovedAside {
    trash: Option<PathBuf>,
    moves: Vec<Moved>,
}

/// Move each existing file of `paths` into `trash`, or beside itself when that
/// fails, and copy it back to its place. A file that cannot move at all puts
/// back the ones moved before it.
pub(super) fn move_aside(paths: &[PathBuf], trash: Option<&Path>) -> Result<MovedAside> {
    let mut moved = MovedAside {
        trash: trash.map(Path::to_path_buf),
        moves: Vec::new(),
    };
    for (index, path) in paths.iter().enumerate() {
        if !path.is_file() {
            continue;
        }
        match move_one(path, trash, index) {
            Ok(aside) => moved.moves.push(Moved {
                original: path.clone(),
                aside,
            }),
            Err(err) => {
                moved.restore();
                return Err(err.context(format!(
                    "Could not move {} out of the way of the update; close the programs that run it and try again",
                    path.display()
                )));
            }
        }
    }
    if let Some(trash) = trash {
        record_pending(trash, moved.moves.iter().map(|moved| &moved.aside));
    }
    Ok(moved)
}

fn move_one(path: &Path, trash: Option<&Path>, index: usize) -> Result<PathBuf> {
    let aside = rename_aside(path, trash, index)?;
    if let Err(err) = fs::copy(&aside, path) {
        let _ = fs::rename(&aside, path);
        return Err(anyhow::Error::new(err).context(format!(
            "Failed to copy {} back to its place",
            path.display()
        )));
    }
    Ok(aside)
}

fn rename_aside(path: &Path, trash: Option<&Path>, index: usize) -> Result<PathBuf> {
    if let Some(trash) = trash
        && fs::create_dir_all(trash).is_ok()
    {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let aside = trash.join(format!("{}-{index}-{name}", std::process::id()));
        if fs::rename(path, &aside).is_ok() {
            return Ok(aside);
        }
    }

    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".old");
    let aside = path.with_file_name(name);
    if aside.exists() {
        fs::remove_file(&aside).with_context(|| {
            format!(
                "{} is left from an earlier update and is still in use",
                aside.display()
            )
        })?;
    }
    fs::rename(path, &aside)?;
    Ok(aside)
}

impl MovedAside {
    /// Put back every binary the update removed without writing a new one,
    /// then delete what is left aside.
    pub(super) fn restore(self) {
        for moved in self.moves.iter().rev() {
            if !moved.original.exists() {
                let _ = fs::rename(&moved.aside, &moved.original);
            }
        }
        self.finish();
    }

    /// Delete the moved binaries; those still running wait for a later start.
    pub(super) fn finish(self) {
        for moved in &self.moves {
            let _ = fs::remove_file(&moved.aside);
        }
        if let Some(trash) = &self.trash {
            remove_leftovers(trash);
        }
    }
}

fn record_pending<'a>(trash: &Path, paths: impl Iterator<Item = &'a PathBuf>) {
    let file = trash.join(PENDING_FILE);
    let mut lines = fs::read_to_string(&file).unwrap_or_default();
    let before = lines.len();
    for path in paths {
        lines.push_str(&path.to_string_lossy());
        lines.push('\n');
    }
    if lines.len() != before && fs::create_dir_all(trash).is_ok() {
        let _ = fs::write(file, lines);
    }
}

/// Delete the binaries an earlier update moved aside and could not delete
/// while they ran.
pub(crate) fn remove_leftovers(trash: &Path) {
    let file = trash.join(PENDING_FILE);
    let Ok(lines) = fs::read_to_string(&file) else {
        return;
    };
    let remaining: String = lines
        .lines()
        .filter(|line| !line.is_empty())
        .filter(|line| {
            let path = Path::new(line);
            fs::remove_file(path).is_err() && path.exists()
        })
        .map(|line| format!("{line}\n"))
        .collect();
    if remaining.is_empty() {
        let _ = fs::remove_file(file);
    } else if remaining != lines {
        let _ = fs::write(file, remaining);
    }
}

#[cfg(test)]
mod tests {
    use super::{PENDING_FILE, move_aside, remove_leftovers};
    use std::fs;

    #[test]
    fn a_copy_takes_the_place_of_each_moved_binary_and_comes_back_if_removed() {
        let dir = tempfile::TempDir::new().unwrap();
        let trash = dir.path().join("old");
        let cli = dir.path().join("bin").join("nautilus.exe");
        let lsp = dir.path().join("bin").join("nautilus-lsp.exe");
        let missing = dir.path().join("bin").join("absent.exe");
        fs::create_dir_all(cli.parent().unwrap()).unwrap();
        fs::write(&cli, "old cli").unwrap();
        fs::write(&lsp, "old lsp").unwrap();

        let moved = move_aside(&[cli.clone(), missing.clone(), lsp.clone()], Some(&trash)).unwrap();
        assert_eq!(fs::read_to_string(&cli).unwrap(), "old cli");
        assert_eq!(fs::read_to_string(&lsp).unwrap(), "old lsp");
        assert!(!missing.exists());
        let pending = fs::read_to_string(trash.join(PENDING_FILE)).unwrap();
        assert_eq!(pending.lines().count(), 2, "listed as soon as they move");
        assert!(pending.ends_with("-2-nautilus-lsp.exe\n"), "{pending}");

        fs::remove_file(&cli).unwrap();
        fs::write(&lsp, "new lsp").unwrap();
        moved.restore();

        assert_eq!(fs::read_to_string(&cli).unwrap(), "old cli");
        assert_eq!(fs::read_to_string(&lsp).unwrap(), "new lsp");
        assert!(!trash.join(PENDING_FILE).exists());
        assert_eq!(fs::read_dir(&trash).unwrap().count(), 0);
    }

    #[test]
    fn a_finished_update_deletes_what_it_moved() {
        let dir = tempfile::TempDir::new().unwrap();
        let trash = dir.path().join("old");
        let cli = dir.path().join("nautilus.exe");
        fs::write(&cli, "old").unwrap();

        let moved = move_aside(std::slice::from_ref(&cli), Some(&trash)).unwrap();
        fs::write(&cli, "new").unwrap();
        moved.finish();

        assert_eq!(fs::read_to_string(&cli).unwrap(), "new");
        assert_eq!(fs::read_dir(&trash).unwrap().count(), 0);
    }

    #[test]
    fn a_binary_that_cannot_reach_the_trash_moves_beside_itself() {
        let dir = tempfile::TempDir::new().unwrap();
        let trash = dir.path().join("not-a-directory");
        fs::write(&trash, "").unwrap();
        let cli = dir.path().join("nautilus.exe");
        let beside = dir.path().join("nautilus.exe.old");
        fs::write(&cli, "old").unwrap();
        fs::write(&beside, "from an earlier update").unwrap();

        let moved = move_aside(std::slice::from_ref(&cli), Some(&trash)).unwrap();
        assert_eq!(fs::read_to_string(&cli).unwrap(), "old");
        assert_eq!(fs::read_to_string(&beside).unwrap(), "old");

        moved.restore();
        assert_eq!(fs::read_to_string(&cli).unwrap(), "old");
        assert!(!beside.exists());
    }

    #[test]
    fn leftovers_still_in_use_stay_listed() {
        let dir = tempfile::TempDir::new().unwrap();
        let trash = dir.path().join("old");
        fs::create_dir_all(&trash).unwrap();
        let gone = trash.join("1-0-nautilus.exe");
        let kept = trash.join("busy");
        fs::write(&gone, "").unwrap();
        fs::create_dir_all(&kept).unwrap();
        fs::write(
            trash.join(PENDING_FILE),
            format!("{}\n{}\n", gone.display(), kept.display()),
        )
        .unwrap();

        remove_leftovers(&trash);

        assert!(!gone.exists());
        assert_eq!(
            fs::read_to_string(trash.join(PENDING_FILE)).unwrap(),
            format!("{}\n", kept.display())
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_running_executable_moves_aside_and_its_copy_can_be_replaced() {
        use std::process::{Command, Stdio};

        let dir = tempfile::TempDir::new().unwrap();
        let trash = dir.path().join("old");
        let exe = dir.path().join("bin").join("ping-copy.exe");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        let system = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        fs::copy(format!(r"{system}\System32\PING.EXE"), &exe).unwrap();

        let mut child = Command::new(&exe)
            .args(["-n", "30", "127.0.0.1"])
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        assert!(fs::write(&exe, "new").is_err(), "a running exe is locked");

        let moved = move_aside(std::slice::from_ref(&exe), Some(&trash)).unwrap();
        fs::remove_file(&exe).unwrap();
        fs::write(&exe, "new").unwrap();
        moved.finish();
        let pending = fs::read_to_string(trash.join(PENDING_FILE)).unwrap();
        assert_eq!(pending.lines().count(), 1, "the running one cannot go yet");

        child.kill().unwrap();
        child.wait().unwrap();
        remove_leftovers(&trash);
        assert!(!trash.join(PENDING_FILE).exists());
        assert_eq!(fs::read_to_string(&exe).unwrap(), "new");
    }
}
