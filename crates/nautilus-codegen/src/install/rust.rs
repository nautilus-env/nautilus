//! Making a generated Rust crate part of the caller's Cargo workspace.

use anyhow::{anyhow, Context, Result};
use std::fs;
use std::path::{Path, PathBuf};
use toml_edit::DocumentMut;

/// Add the generated crate to the workspace `Cargo.toml` `[members]` array
/// (analogous to installing the Python package for the Python provider).
///
/// Walks up from `schema_path` until it finds a `Cargo.toml` that declares
/// `[workspace]`. The member entry is expressed as a path relative to that
/// workspace root so the result stays portable.
pub(crate) fn integrate_package(output_path: &str, schema_path: &Path) -> Result<()> {
    let workspace_toml_path = find_workspace_cargo_toml(schema_path).ok_or_else(|| {
        anyhow!(
            "No workspace Cargo.toml found in '{}' or any parent directory.\n\
            Make sure you run 'nautilus generate' from within a Cargo workspace.",
            schema_path.display()
        )
    })?;

    let content =
        fs::read_to_string(&workspace_toml_path).context("Failed to read workspace Cargo.toml")?;

    let workspace_dir = workspace_toml_path.parent().unwrap();

    let output_absolute = if Path::new(output_path).is_absolute() {
        PathBuf::from(output_path)
    } else {
        std::env::current_dir()
            .context("Failed to get current directory")?
            .join(output_path)
    };
    // Strip the Windows \\?\ UNC prefix when present.
    let cleaned_output = {
        let s = output_absolute.to_string_lossy();
        if let Some(stripped) = s.strip_prefix(r"\\?\") {
            PathBuf::from(stripped)
        } else {
            output_absolute.clone()
        }
    };

    let member_path: String = if let Ok(rel) = cleaned_output.strip_prefix(workspace_dir) {
        rel.to_string_lossy().replace('\\', "/")
    } else {
        // An output outside the workspace: keep it absolute rather than panic.
        cleaned_output.to_string_lossy().replace('\\', "/")
    };

    if let Some(updated) = add_workspace_member(&content, &member_path)? {
        write_atomically(&workspace_toml_path, &updated)?;
    }

    Ok(())
}

/// The manifest with `member` added to `[workspace] members`, or `None` when
/// it is already listed.
///
/// Edited as TOML, so formatting and comments survive and `default-members`
/// or a member whose path merely contains `member` is never mistaken for it.
fn add_workspace_member(manifest: &str, member: &str) -> Result<Option<String>> {
    let mut doc: DocumentMut = manifest
        .parse()
        .context("Failed to parse workspace Cargo.toml")?;
    let workspace = doc
        .get_mut("workspace")
        .and_then(|item| item.as_table_like_mut())
        .ok_or_else(|| anyhow!("workspace Cargo.toml has no [workspace] table"))?;
    let members = workspace
        .entry("members")
        .or_insert(toml_edit::value(toml_edit::Array::new()))
        .as_array_mut()
        .ok_or_else(|| anyhow!("[workspace] members in Cargo.toml is not an array"))?;

    if members.iter().any(|entry| entry.as_str() == Some(member)) {
        return Ok(None);
    }

    let decor = members.iter().last().map(|entry| entry.decor().clone());
    members.push(member);
    if let (Some(decor), Some(added)) = (decor, members.iter_mut().last()) {
        *added.decor_mut() = decor;
    }
    Ok(Some(doc.to_string()))
}

fn write_atomically(path: &Path, content: &str) -> Result<()> {
    let staging = path.with_extension("toml.nautilus-tmp");
    fs::write(&staging, content).context("Failed to write workspace Cargo.toml")?;
    fs::rename(&staging, path).context("Failed to replace workspace Cargo.toml")
}

pub(crate) fn is_workspace_manifest(content: &str) -> bool {
    content
        .parse::<DocumentMut>()
        .is_ok_and(|doc| doc.contains_key("workspace"))
}

/// Walk up from `start` until we find a `Cargo.toml` that declares `[workspace]`.
pub(crate) fn find_workspace_cargo_toml(start: &Path) -> Option<PathBuf> {
    let mut current = if start.is_file() {
        start.parent()?
    } else {
        start
    };
    loop {
        let candidate = current.join("Cargo.toml");
        if candidate.exists() {
            if let Ok(content) = fs::read_to_string(&candidate) {
                if is_workspace_manifest(&content) {
                    return Some(candidate);
                }
            }
        }
        current = current.parent()?;
    }
}

#[cfg(test)]
mod tests {
    use super::{add_workspace_member, is_workspace_manifest};

    #[test]
    fn a_member_is_appended_in_the_style_of_the_list() {
        let manifest = "[workspace]\nmembers = [\n    \"crates/app\",\n    \"crates/core\",\n]\n";
        let updated = add_workspace_member(manifest, "db").unwrap().unwrap();
        assert_eq!(
            updated,
            "[workspace]\nmembers = [\n    \"crates/app\",\n    \"crates/core\",\n    \"db\",\n]\n"
        );

        let single = "[workspace]\nmembers = [\"app\"]\n";
        assert_eq!(
            add_workspace_member(single, "db").unwrap().unwrap(),
            "[workspace]\nmembers = [\"app\",\"db\"]\n"
        );
    }

    #[test]
    fn only_an_exact_member_counts_as_present() {
        let manifest = "[workspace]\ndefault-members = [\"app\"]\nmembers = [\"app\", \"crates/db-tools\"]\n\n[workspace.dependencies]\nsqlx-db = \"1\"\n";
        let updated = add_workspace_member(manifest, "db").unwrap().unwrap();
        assert!(updated.contains("default-members = [\"app\"]"), "{updated}");
        assert!(
            updated.contains("members = [\"app\", \"crates/db-tools\", \"db\"]"),
            "{updated}"
        );

        assert_eq!(add_workspace_member(&updated, "db").unwrap(), None);
    }

    #[test]
    fn a_workspace_without_members_gets_the_list() {
        let updated = add_workspace_member("[workspace]\nresolver = \"2\"\n", "db")
            .unwrap()
            .unwrap();
        assert!(updated.contains("members = [\"db\"]"), "{updated}");
    }

    #[test]
    fn only_a_real_workspace_table_marks_the_root() {
        assert!(is_workspace_manifest("[workspace]\n"));
        assert!(is_workspace_manifest(
            "[workspace.dependencies]\nserde = \"1\"\n"
        ));
        assert!(!is_workspace_manifest(
            "# not a [workspace]\n[package]\nname = \"x\"\n"
        ));
    }
}
