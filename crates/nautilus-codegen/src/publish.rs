//! Publishing a generated package: build it aside, then swap it into place.
//!
//! The generator owns its output directory outright and replaces it wholesale,
//! so the previous run's files never linger next to the new ones. It takes over
//! only a directory it wrote itself, recognised by the [`MARKER`] file every
//! generation leaves in it, or one that is empty: anything else may hold the
//! user's own files, which the swap would delete. Replacing the directory is
//! only safe if the new tree already exists, which is why every file is
//! written into a staging directory beside the target first: a template that
//! fails to render, or a write that fails half-way, leaves the client that was
//! already published untouched.

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_STAGE_ID: AtomicU64 = AtomicU64::new(0);

/// The file that marks a directory as written by `nautilus generate`.
const MARKER: &str = ".nautilus-generated";

const MARKER_TEXT: &str = "This directory is written by `nautilus generate`, which replaces it whole \
on every run. Keep hand-written files outside it.\n";

/// A name no two generations share, even when they run at the same time.
fn unique_suffix() -> String {
    format!(
        "{}-{}",
        std::process::id(),
        NEXT_STAGE_ID.fetch_add(1, Ordering::Relaxed)
    )
}

/// Create a uniquely named directory under `parent` whose name starts with
/// `prefix`.
pub(crate) fn unique_dir(parent: &Path, prefix: &str) -> Result<PathBuf> {
    let path = parent.join(format!("{prefix}-{}", unique_suffix()));
    std::fs::create_dir_all(&path)
        .with_context(|| format!("Failed to create directory: {}", path.display()))?;
    Ok(path)
}

/// Build the package for `output_path` in a staging directory, then swap it in.
///
/// `write` receives the staging directory and must produce the complete tree;
/// only once it returns does anything under `output_path` change. Every file
/// under `output_path` belongs to the generator: whatever was there before is
/// removed by the swap, so an existing directory is replaced only when it is
/// empty or carries the [`MARKER`] an earlier generation left.
pub(crate) fn publish_into(
    output_path: &str,
    write: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    let target = validated_target(output_path)?;
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    std::fs::create_dir_all(&parent).with_context(|| {
        format!(
            "Failed to create parent of output directory: {}",
            parent.display()
        )
    })?;

    let staging = Staging::beside(&target)?;
    write(staging.path())?;
    std::fs::write(staging.path().join(MARKER), MARKER_TEXT)
        .with_context(|| format!("Failed to write {MARKER} into the generated files"))?;
    staging.swap_into(&target)
}

/// A file watcher can hold a Windows handle that briefly prevents a rename.
fn rename_directory(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    for delay_ms in [10, 20, 40, 80, 160] {
        match std::fs::rename(from, to) {
            Err(error) if matches!(error.raw_os_error(), Some(5 | 32 | 33)) => {
                std::thread::sleep(std::time::Duration::from_millis(delay_ms));
            }
            result => return result,
        }
    }
    std::fs::rename(from, to)
}

/// Reject an output path the generator must not replace wholesale.
fn validated_target(output_path: &str) -> Result<PathBuf> {
    if output_path.trim().is_empty() {
        bail!("generator output path is empty");
    }
    let target = PathBuf::from(output_path);
    if target.file_name().is_none() {
        bail!(
            "generator output path {} names a filesystem root, which cannot be replaced",
            target.display()
        );
    }
    if target.exists() && !target.is_dir() {
        bail!(
            "generator output path {} exists and is not a directory",
            target.display()
        );
    }
    if target.is_dir() && !target.join(MARKER).is_file() && !is_empty_dir(&target)? {
        bail!(
            "generator output path {} is a directory `nautilus generate` did not write: \
             it is not empty and has no {MARKER} file. Generating replaces the output \
             directory whole, which would delete its files. Point `output` at a new or \
             empty directory, or delete {} first if it only holds a client generated \
             before Nautilus 2.0",
            target.display(),
            target.display()
        );
    }
    Ok(target)
}

fn is_empty_dir(path: &Path) -> Result<bool> {
    let mut entries = std::fs::read_dir(path)
        .with_context(|| format!("Failed to read output directory: {}", path.display()))?;
    Ok(entries.next().is_none())
}

/// A directory being filled in beside the location it will take over.
///
/// Staging beside the target keeps both on one filesystem, so the swap is a
/// pair of renames rather than a copy — which also means Windows never has to
/// delete the live directory before the replacement exists.
struct Staging {
    path: PathBuf,
    published: bool,
}

impl Staging {
    fn beside(target: &Path) -> Result<Self> {
        let parent = target.parent().unwrap_or_else(|| Path::new("."));
        let name = target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("output");
        let path = unique_dir(parent, &format!(".{name}.nautilus-stage"))?;
        Ok(Self {
            path,
            published: false,
        })
    }

    fn path(&self) -> &Path {
        &self.path
    }

    /// Move the staged tree onto `target`, putting the previous tree back if
    /// the move cannot be completed.
    fn swap_into(mut self, target: &Path) -> Result<()> {
        if !target.exists() {
            rename_directory(&self.path, target).with_context(|| {
                format!("Failed to publish generated files to {}", target.display())
            })?;
            self.published = true;
            return Ok(());
        }

        let parent = target.parent().unwrap_or_else(|| Path::new("."));
        let name = target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("output");
        let previous = parent.join(format!(".{name}.nautilus-old-{}", unique_suffix()));

        rename_directory(target, &previous).with_context(|| {
            format!(
                "Failed to move the previously generated files out of {}; \
                 is a file in it still open?",
                target.display()
            )
        })?;

        match rename_directory(&self.path, target) {
            Ok(()) => {
                self.published = true;
                let _ = std::fs::remove_dir_all(&previous);
                Ok(())
            }
            Err(e) => {
                let restored = rename_directory(&previous, target);
                Err(anyhow::Error::new(e).context(if restored.is_ok() {
                    format!(
                        "Failed to publish generated files to {}; \
                         the previously generated files were put back",
                        target.display()
                    )
                } else {
                    format!(
                        "Failed to publish generated files to {}; \
                         the previously generated files are left in {}",
                        target.display(),
                        previous.display()
                    )
                }))
            }
        }
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        if !self.published {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).expect("generated file")
    }

    fn previously_generated(path: &Path) {
        std::fs::create_dir_all(path).unwrap();
        std::fs::write(path.join(MARKER), MARKER_TEXT).unwrap();
    }

    #[test]
    fn a_failed_write_leaves_the_previous_output_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("client");
        previously_generated(&out);
        std::fs::write(out.join("model.rs"), "previous").unwrap();

        let err = publish_into(&out.to_string_lossy(), |staging| {
            std::fs::write(staging.join("model.rs"), "new").unwrap();
            bail!("rendering failed")
        })
        .unwrap_err();

        assert!(err.to_string().contains("rendering failed"));
        assert_eq!(read(&out.join("model.rs")), "previous");
    }

    #[test]
    fn publishing_replaces_the_whole_directory() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("client");
        previously_generated(&out);
        std::fs::create_dir_all(out.join("src")).unwrap();
        std::fs::write(out.join("src").join("stale.rs"), "stale").unwrap();

        publish_into(&out.to_string_lossy(), |staging| {
            std::fs::create_dir_all(staging.join("src"))?;
            std::fs::write(staging.join("src").join("fresh.rs"), "fresh")?;
            Ok(())
        })
        .unwrap();

        assert_eq!(read(&out.join("src").join("fresh.rs")), "fresh");
        assert!(
            !out.join("src").join("stale.rs").exists(),
            "the output directory belongs to the generator and is replaced whole"
        );
    }

    #[test]
    fn a_file_dropped_into_the_output_does_not_survive_a_generation() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("client");
        previously_generated(&out);
        std::fs::write(out.join("notes.md"), "mine").unwrap();

        publish_into(&out.to_string_lossy(), |staging| {
            std::fs::write(staging.join("model.rs"), "new")?;
            Ok(())
        })
        .unwrap();

        assert!(!out.join("notes.md").exists());
        assert_eq!(read(&out.join("model.rs")), "new");
    }

    #[test]
    fn a_directory_the_generator_did_not_write_is_refused_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("src");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("app.js"), "mine").unwrap();

        let err = publish_into(&out.to_string_lossy(), |staging| {
            std::fs::write(staging.join("index.js"), "generated")?;
            Ok(())
        })
        .unwrap_err();

        assert!(err.to_string().contains("did not write"), "{err}");
        assert_eq!(read(&out.join("app.js")), "mine");
        assert!(!out.join("index.js").exists());
        let leftovers: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(leftovers.len(), 1, "no staging directory is left behind");
    }

    #[test]
    fn an_empty_directory_is_taken_over_and_marked() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("client");
        std::fs::create_dir_all(&out).unwrap();

        publish_into(&out.to_string_lossy(), |staging| {
            std::fs::write(staging.join("model.rs"), "first")?;
            Ok(())
        })
        .unwrap();
        assert!(out.join(MARKER).is_file());

        publish_into(&out.to_string_lossy(), |staging| {
            std::fs::write(staging.join("model.rs"), "second")?;
            Ok(())
        })
        .unwrap();
        assert_eq!(read(&out.join("model.rs")), "second");
    }

    #[test]
    fn staging_directories_of_two_generations_never_collide() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("client");
        let first = Staging::beside(&target).unwrap();
        let second = Staging::beside(&target).unwrap();
        assert_ne!(first.path(), second.path());
    }

    #[cfg(windows)]
    fn hold_directory_without_delete_sharing(path: &Path) -> std::fs::File {
        use std::os::windows::fs::OpenOptionsExt;

        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        const FILE_SHARE_READ_WRITE: u32 = 0x0000_0003;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
            .unwrap()
    }

    #[cfg(windows)]
    #[test]
    fn publishing_retries_while_a_transient_handle_blocks_the_stage_rename() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("client");
        let mut release = None;
        publish_into(&out.to_string_lossy(), |staging| {
            std::fs::write(staging.join("model.rs"), "new")?;
            let handle = hold_directory_without_delete_sharing(staging);
            let error = std::fs::rename(staging, &out).unwrap_err();
            assert!(matches!(error.raw_os_error(), Some(5 | 32 | 33)), "{error}");
            release = Some(std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(70));
                drop(handle);
            }));
            Ok(())
        })
        .unwrap();
        release.unwrap().join().unwrap();
        assert_eq!(read(&out.join("model.rs")), "new");
    }

    #[cfg(windows)]
    #[test]
    fn a_persistently_blocked_stage_rename_restores_the_previous_output() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("client");
        previously_generated(&out);
        std::fs::write(out.join("model.rs"), "previous").unwrap();
        let mut handle = None;
        let error = publish_into(&out.to_string_lossy(), |staging| {
            std::fs::write(staging.join("model.rs"), "new")?;
            handle = Some(hold_directory_without_delete_sharing(staging));
            Ok(())
        })
        .unwrap_err();
        drop(handle);
        assert!(error.to_string().contains("were put back"), "{error}");
        assert_eq!(read(&out.join("model.rs")), "previous");
    }

    #[test]
    fn a_staging_directory_is_removed_when_it_is_not_published() {
        let dir = tempfile::tempdir().unwrap();
        let staged = {
            let staging = Staging::beside(&dir.path().join("client")).unwrap();
            staging.path().to_path_buf()
        };
        assert!(!staged.exists());
    }

    #[test]
    fn an_output_path_that_is_a_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("client");
        std::fs::write(&file, "not a directory").unwrap();

        let err = publish_into(&file.to_string_lossy(), |_| Ok(())).unwrap_err();
        assert!(err.to_string().contains("is not a directory"), "{err}");
        assert_eq!(read(&file), "not a directory");
    }

    #[test]
    fn an_empty_output_path_is_refused() {
        let err = publish_into("  ", |_| Ok(())).unwrap_err();
        assert!(err.to_string().contains("empty"), "{err}");
    }

    #[test]
    fn a_filesystem_root_is_refused() {
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        let err = publish_into(root, |_| Ok(())).unwrap_err();
        assert!(err.to_string().contains("filesystem root"), "{err}");
    }
}
