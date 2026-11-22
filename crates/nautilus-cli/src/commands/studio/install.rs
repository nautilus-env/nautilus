use anyhow::{Context, Result};
use serde::Deserialize;
use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
    process::Command,
};
use zip::ZipArchive;

use crate::{local_paths, tui};

use super::{
    process::{npm_executable, run_logged_command},
    release::{download_release_archive, latest_release_asset},
};

const STUDIO_DIR_NAME: &str = "studio";
/// The directory a download is prepared in, beside the installation it replaces.
const STAGING_DIR_PREFIX: &str = ".studio-update-";
/// The most entries and unpacked bytes a Studio archive may hold.
const MAX_ARCHIVE_ENTRIES: usize = 100_000;
const MAX_UNPACKED_BYTES: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Debug, Deserialize)]
struct StudioPackageManifest {
    version: String,
}

pub(super) fn studio_install_root() -> Result<PathBuf> {
    Ok(local_paths::nautilus_home()?.join(STUDIO_DIR_NAME))
}

pub(super) fn install_or_update_from_release(
    install_root: &Path,
    app_dir: &Path,
    archive_path: &Path,
) -> Result<()> {
    tui::print_section("Studio Download");

    std::fs::create_dir_all(install_root)
        .with_context(|| format!("Failed to create {}", install_root.display()))?;

    // The current installation stays in place until the new one is downloaded,
    // verified, extracted and has its dependencies; any failure before then
    // leaves it as it was.
    let staging =
        Staging::create(&install_root.join(format!("{STAGING_DIR_PREFIX}{}", std::process::id())))?;
    let staged_archive = staging.path().join("studio.zip");
    let staged_app = staging.path().join("app");

    let asset = latest_release_asset()?;
    download_release_archive(&asset, &staged_archive)?;
    extract_release_archive(&staged_archive, &staged_app)?;

    let app_root = resolve_app_root(&staged_app).ok_or_else(|| {
        anyhow::anyhow!(
            "Studio release extracted successfully, but no package.json was found under {}",
            staged_app.display()
        )
    })?;

    install_runtime_dependencies(&app_root)?;
    replace_dir(&staged_app, app_dir)?;
    if archive_path.exists() {
        std::fs::remove_file(archive_path)
            .with_context(|| format!("Failed to remove {}", archive_path.display()))?;
    }
    std::fs::rename(&staged_archive, archive_path)
        .with_context(|| format!("Failed to move the archive to {}", archive_path.display()))?;

    tui::print_summary_ok("Studio ready", &format!("Downloaded {}", asset.name));
    Ok(())
}

/// A directory removed, with whatever is left in it, when dropped.
struct Staging(PathBuf);

impl Staging {
    fn create(path: &Path) -> Result<Self> {
        if path.exists() {
            std::fs::remove_dir_all(path)
                .with_context(|| format!("Failed to clear {}", path.display()))?;
        }
        std::fs::create_dir_all(path)
            .with_context(|| format!("Failed to create {}", path.display()))?;
        Ok(Self(path.to_path_buf()))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Put `new` where `target` is, keeping `target` if the move fails (on
/// Windows, for instance, while a running Studio holds its files).
fn replace_dir(new: &Path, target: &Path) -> Result<()> {
    let backup = target.with_file_name(format!(
        "{}{}.old",
        STAGING_DIR_PREFIX,
        target
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    ));
    if backup.exists() {
        std::fs::remove_dir_all(&backup)
            .with_context(|| format!("Failed to clear {}", backup.display()))?;
    }
    let had_target = target.exists();
    if had_target {
        std::fs::rename(target, &backup).with_context(|| {
            format!(
                "Failed to move the current Studio out of {} (is it still running?)",
                target.display()
            )
        })?;
    }
    if let Err(err) = std::fs::rename(new, target) {
        if had_target {
            let _ = std::fs::rename(&backup, target);
        }
        return Err(err)
            .with_context(|| format!("Failed to install Studio in {}", target.display()));
    }
    if had_target {
        let _ = std::fs::remove_dir_all(&backup);
    }
    Ok(())
}

pub(super) fn read_installed_version(app_root: &Path) -> Option<String> {
    read_app_package_version(app_root)
}

fn read_app_package_version(app_root: &Path) -> Option<String> {
    let manifest = std::fs::read_to_string(app_root.join("package.json")).ok()?;
    let package: StudioPackageManifest = serde_json::from_str(&manifest).ok()?;
    let version = package.version.trim().to_string();
    if version.is_empty() {
        None
    } else {
        Some(version)
    }
}

pub(super) fn uninstall_installation(install_root: &Path) -> Result<()> {
    tui::print_section("Studio Uninstall");

    if !install_root.exists() {
        tui::print_summary_ok(
            "Studio already absent",
            &format!("{}", install_root.display()),
        );
        return Ok(());
    }

    std::fs::remove_dir_all(install_root)
        .with_context(|| format!("Failed to remove {}", install_root.display()))?;
    tui::print_summary_ok("Studio uninstalled", &format!("{}", install_root.display()));
    Ok(())
}

fn extract_release_archive(archive_path: &Path, app_dir: &Path) -> Result<()> {
    extract_release_archive_within(
        archive_path,
        app_dir,
        MAX_ARCHIVE_ENTRIES,
        MAX_UNPACKED_BYTES,
    )
}

fn extract_release_archive_within(
    archive_path: &Path,
    app_dir: &Path,
    max_entries: usize,
    max_unpacked_bytes: u64,
) -> Result<()> {
    std::fs::create_dir_all(app_dir)
        .with_context(|| format!("Failed to create {}", app_dir.display()))?;

    let file = File::open(archive_path)
        .with_context(|| format!("Failed to open {}", archive_path.display()))?;
    let mut archive = ZipArchive::new(file)
        .with_context(|| format!("Failed to read {}", archive_path.display()))?;
    if archive.len() > max_entries {
        anyhow::bail!(
            "{} holds {} entries, more than the {} a Studio release may",
            archive_path.display(),
            archive.len(),
            max_entries
        );
    }
    let mut remaining = max_unpacked_bytes;

    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .with_context(|| format!("Failed to read ZIP entry {index}"))?;

        let relative = entry
            .enclosed_name()
            .map(|path| path.to_path_buf())
            .ok_or_else(|| anyhow::anyhow!("ZIP archive contains an invalid path"))?;
        let output_path = app_dir.join(relative);

        if entry.is_dir() {
            std::fs::create_dir_all(&output_path)
                .with_context(|| format!("Failed to create {}", output_path.display()))?;
            continue;
        }

        if let Some(parent) = output_path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("Failed to create {}", parent.display()))?;
        }

        let mut output = File::create(&output_path)
            .with_context(|| format!("Failed to create {}", output_path.display()))?;
        // The declared size can lie, so the bound applies to what is written.
        let copied = io::copy(&mut io::Read::take(&mut entry, remaining + 1), &mut output)
            .with_context(|| format!("Failed to extract {}", output_path.display()))?;
        if copied > remaining {
            anyhow::bail!(
                "{} unpacks to more than {} bytes",
                archive_path.display(),
                max_unpacked_bytes
            );
        }
        remaining -= copied;
    }

    tui::print_ok(&format!("Extracted to {}", app_dir.display()));
    Ok(())
}

pub(super) fn resolve_app_root(root: &Path) -> Option<PathBuf> {
    if root.join("package.json").is_file() {
        return Some(root.to_path_buf());
    }

    let release_package = root.join("release-package");
    if release_package.join("package.json").is_file() {
        return Some(release_package);
    }

    let mut discovered = Vec::new();
    collect_app_roots(root, &mut discovered);
    discovered.sort_by_key(|path| path.components().count());
    discovered.into_iter().next()
}

fn collect_app_roots(root: &Path, discovered: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.join("package.json").is_file() {
                discovered.push(path);
            } else {
                collect_app_roots(&path, discovered);
            }
        }
    }
}

pub(super) fn runtime_dependencies_installed(app_root: &Path) -> bool {
    app_root.join("node_modules").exists()
}

pub(super) fn install_runtime_dependencies(app_root: &Path) -> Result<()> {
    tui::print_section("Studio Runtime");

    let mut command = Command::new(npm_executable());
    command.current_dir(app_root);

    // Studio's dependencies ship prebuilt, so no package needs to run code
    // while it is installed.
    if app_root.join("package-lock.json").is_file() {
        command.args(["ci", "--omit=dev", "--ignore-scripts"]);
    } else {
        command.args(["install", "--omit=dev", "--ignore-scripts"]);
    }

    run_logged_command(
        &mut command,
        "Installing Nautilus Studio runtime dependencies",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::{SimpleFileOptions, ZipWriter};

    fn write_archive(path: &Path, entries: &[(&str, Option<&[u8]>)]) {
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        let mut writer = ZipWriter::new(File::create(path).expect("archive file"));
        for (name, contents) in entries {
            match contents {
                Some(bytes) => {
                    writer.start_file(*name, options).expect("start file");
                    writer.write_all(bytes).expect("write entry");
                }
                None => writer.add_directory(*name, options).expect("add directory"),
            }
        }
        writer.finish().expect("finish archive");
    }

    #[test]
    fn release_archive_extracts_deflated_entries_and_directories() {
        let temp_dir = tempfile::TempDir::new().expect("temp dir");
        let archive_path = temp_dir.path().join("release.zip");
        write_archive(
            &archive_path,
            &[
                ("release-package/", None),
                (
                    "release-package/package.json",
                    Some(br#"{"version":"0.2.0"}"#),
                ),
                ("release-package/dist/empty/", None),
                ("release-package/dist/server.js", Some(b"console.log(1);")),
            ],
        );

        let app_dir = temp_dir.path().join("app");
        extract_release_archive(&archive_path, &app_dir).expect("extract");

        let app_root = resolve_app_root(&app_dir).expect("app root");
        assert_eq!(app_root, app_dir.join("release-package"));
        assert_eq!(read_installed_version(&app_root).as_deref(), Some("0.2.0"));
        assert_eq!(
            std::fs::read(app_root.join("dist").join("server.js")).expect("server.js"),
            b"console.log(1);"
        );
        assert!(app_root.join("dist").join("empty").is_dir());
    }

    #[test]
    fn release_archive_rejects_entries_escaping_the_target() {
        let temp_dir = tempfile::TempDir::new().expect("temp dir");
        let archive_path = temp_dir.path().join("release.zip");
        write_archive(&archive_path, &[("../escaped.txt", Some(b"nope"))]);

        let app_dir = temp_dir.path().join("app");
        let error = extract_release_archive(&archive_path, &app_dir).expect_err("must reject");

        assert!(error.to_string().contains("invalid path"), "{error:#}");
        assert!(!temp_dir.path().join("escaped.txt").exists());
    }

    #[test]
    fn release_archive_past_its_limits_is_refused() {
        let temp_dir = tempfile::TempDir::new().expect("temp dir");
        let archive_path = temp_dir.path().join("release.zip");
        write_archive(
            &archive_path,
            &[
                ("a.txt", Some(b"0123456789")),
                ("b.txt", Some(b"0123456789")),
            ],
        );

        let too_many =
            extract_release_archive_within(&archive_path, &temp_dir.path().join("x"), 1, 1024)
                .expect_err("entry limit");
        assert!(too_many.to_string().contains("2 entries"), "{too_many:#}");

        let too_large =
            extract_release_archive_within(&archive_path, &temp_dir.path().join("y"), 10, 15)
                .expect_err("size limit");
        assert!(
            too_large.to_string().contains("more than 15 bytes"),
            "{too_large:#}"
        );

        extract_release_archive_within(&archive_path, &temp_dir.path().join("z"), 2, 20)
            .expect("within limits");
    }

    #[test]
    fn replacing_an_installation_swaps_it_only_when_the_new_one_moves_in() {
        let temp_dir = tempfile::TempDir::new().expect("temp dir");
        let target = temp_dir.path().join("app");
        std::fs::create_dir_all(&target).expect("target");
        std::fs::write(target.join("version"), "old").expect("old file");

        let missing = temp_dir.path().join("never-staged");
        replace_dir(&missing, &target).expect_err("nothing to move in");
        assert_eq!(
            std::fs::read_to_string(target.join("version")).unwrap(),
            "old"
        );

        let staged = temp_dir.path().join("staged");
        std::fs::create_dir_all(&staged).expect("staged");
        std::fs::write(staged.join("version"), "new").expect("new file");
        replace_dir(&staged, &target).expect("swap");
        assert_eq!(
            std::fs::read_to_string(target.join("version")).unwrap(),
            "new"
        );
        assert!(!staged.exists());
        let leftovers: Vec<_> = std::fs::read_dir(temp_dir.path())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        assert_eq!(leftovers, vec![std::ffi::OsString::from("app")]);
    }

    #[test]
    fn a_staging_directory_is_removed_when_dropped() {
        let temp_dir = tempfile::TempDir::new().expect("temp dir");
        let path = temp_dir.path().join(".studio-update-1");
        {
            let staging = Staging::create(&path).expect("staging");
            std::fs::write(staging.path().join("partial.zip"), "x").expect("write");
        }
        assert!(!path.exists());
    }

    #[test]
    fn resolve_app_root_prefers_release_package_directory() {
        let temp_dir = tempfile::TempDir::new().expect("temp dir");
        let app_root = temp_dir.path().join("release-package");
        std::fs::create_dir_all(&app_root).expect("create dirs");
        std::fs::write(app_root.join("package.json"), "{}").expect("package.json");

        let resolved = resolve_app_root(temp_dir.path()).expect("app root");
        assert_eq!(resolved, app_root);
    }

    #[test]
    fn resolve_app_root_falls_back_to_recursive_search() {
        let temp_dir = tempfile::TempDir::new().expect("temp dir");
        let nested = temp_dir.path().join("artifact").join("bundle");
        std::fs::create_dir_all(&nested).expect("create dirs");
        std::fs::write(nested.join("package.json"), "{}").expect("package.json");

        let resolved = resolve_app_root(temp_dir.path()).expect("app root");
        assert_eq!(resolved, nested);
    }

    #[test]
    fn recursive_app_root_collection_finds_nested_package_json() {
        let temp_dir = tempfile::TempDir::new().expect("temp dir");
        let nested = temp_dir.path().join("a").join("b");
        std::fs::create_dir_all(&nested).expect("create dirs");
        std::fs::write(nested.join("package.json"), "{}").expect("package.json");

        let mut discovered = Vec::new();
        collect_app_roots(temp_dir.path(), &mut discovered);

        assert_eq!(discovered, vec![nested]);
    }

    #[test]
    fn installed_version_is_read_from_package_manifest() {
        let temp_dir = tempfile::TempDir::new().expect("temp dir");
        let app_root = temp_dir.path().join("app");

        std::fs::create_dir_all(&app_root).expect("create dirs");
        std::fs::write(
            app_root.join("package.json"),
            r#"{"name":"nautilus-studio","version":"0.1.0"}"#,
        )
        .expect("package.json");

        let version = read_installed_version(&app_root).expect("version");

        assert_eq!(version, "0.1.0");
    }
}
