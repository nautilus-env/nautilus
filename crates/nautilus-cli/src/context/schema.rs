//! Finding and reading the schema a command works on.
//!
//! The path comes from the flag or from the current directory, the `.env`
//! beside it is found here for `main` to export before any URL is read, and the
//! file — or the directory of files — is parsed and validated into the IR every
//! command starts from.

use anyhow::Context;
use nautilus_schema::{SchemaSet, discover_schema_roots, ir::SchemaIr};
use std::path::{Path, PathBuf};

use crate::context::environment::CommandEnv;
use crate::tui;

/// Locate the `.nautilus` schema file.
///
/// Priority: explicit `--schema` argument -> `.nautilus` schema root in the
/// directory the command was invoked from. Returns an error if neither is
/// available.
pub fn resolve_schema_path(
    schema_arg: Option<String>,
    env: &CommandEnv,
) -> anyhow::Result<PathBuf> {
    maybe_resolve_schema_path(schema_arg.as_deref(), env)?.context(
        "Schema file not found. Pass --schema <path> or create a .nautilus \
         file in the current directory.",
    )
}

/// Resolve the schema path when it is optional for the caller.
pub(crate) fn maybe_resolve_schema_path(
    schema_arg: Option<&str>,
    env: &CommandEnv,
) -> anyhow::Result<Option<PathBuf>> {
    if let Some(path) = schema_arg {
        return Ok(Some(PathBuf::from(path)));
    }

    let nautilus_files = discover_schema_roots(env.current_dir())
        .context("Failed to inspect current directory for .nautilus schema files")?;
    let schema_path = nautilus_files.first().cloned();

    if let Some(path) = &schema_path
        && nautilus_files.len() > 1
    {
        tui::eprint_warning(&format!(
            "multiple .nautilus schema roots found, using: {}",
            path.display()
        ));
    }

    Ok(schema_path)
}

/// Lex, parse, and validate a schema, returning the [`SchemaIr`].
///
/// `path` may name a single `.nautilus` file or a directory holding several, in
/// which case they are assembled into one schema.
pub fn parse_and_validate_schema(path: &std::path::Path) -> anyhow::Result<SchemaIr> {
    load_schema(path).map(|loaded| loaded.ir)
}

/// A validated schema with the validator's warnings, rendered as
/// `path:line:column: message`.
pub(crate) struct LoadedSchema {
    pub ir: SchemaIr,
    pub warnings: Vec<String>,
}

impl LoadedSchema {
    pub fn print_warnings(&self) {
        for warning in &self.warnings {
            tui::eprint_warning(warning);
        }
    }
}

/// [`parse_and_validate_schema`], keeping the warnings for a command that
/// works on this schema to show.
pub(crate) fn load_schema(path: &std::path::Path) -> anyhow::Result<LoadedSchema> {
    let set = SchemaSet::load_path(path)
        .with_context(|| format!("Cannot read schema: {}", path.display()))?;

    let validated = set
        .validate()
        .map_err(|e| anyhow::anyhow!("{}", set.format_error(&e)))?;
    let warnings = validated
        .warnings
        .iter()
        .map(|warning| set.format_error(warning))
        .collect();
    Ok(LoadedSchema {
        ir: validated.ir,
        warnings,
    })
}

/// The `.env` entries a command given `schema_arg` adds to `env`.
///
/// Search order (first file found wins):
///   1. Directory containing the schema file (or the schema directory itself),
///      then its ancestors, from the closest outwards.
///   2. The directory the command was invoked from.
///
/// Without `schema_arg` the search starts in the invocation directory.
/// Variables `env` already has are left out
/// (shell exports take priority), and of a key the file repeats the first value
/// is kept.
pub(crate) fn dotenv_entries(schema_arg: Option<&str>, env: &CommandEnv) -> Vec<(String, String)> {
    let current_dir = env.current_dir();
    let schema_path = match schema_arg {
        Some(path) => current_dir.join(path),
        None => current_dir.to_path_buf(),
    };
    let Some(path) = find_dotenv(&schema_path, current_dir) else {
        return Vec::new();
    };
    let Ok(contents) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };

    let mut entries: Vec<(String, String)> = Vec::new();
    for (key, value) in parse_dotenv(&contents) {
        if env.var(key).is_none() && !entries.iter().any(|(seen, _)| seen == key) {
            entries.push((key.to_string(), value.to_string()));
        }
    }
    entries
}

/// The first `.env` beside the schema, in an ancestor directory, or in the
/// directory where the command was invoked.
fn find_dotenv(schema_path: &Path, current_dir: &Path) -> Option<PathBuf> {
    let schema_dir = if schema_path.is_dir() {
        schema_path
    } else {
        schema_path.parent().unwrap_or(current_dir)
    };

    schema_dir
        .ancestors()
        .chain(std::iter::once(current_dir))
        .map(|dir| dir.join(".env"))
        .find(|candidate| candidate.is_file())
}

/// The `KEY=VALUE` pairs a `.env` file declares.
///
/// Supports `KEY=VALUE` and `KEY="VALUE"` / `KEY='VALUE'`; `#` comments; blank
/// lines. No variable-expansion is performed.
fn parse_dotenv(contents: &str) -> Vec<(&str, &str)> {
    contents
        .trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.trim(), unquote(value.trim())))
        .filter(|(key, _)| !key.is_empty())
        .collect()
}

/// Strip one matching pair of surrounding quotes, if there is one.
fn unquote(value: &str) -> &str {
    let bytes = value.as_bytes();
    if bytes.len() >= 2 {
        let (first, last) = (bytes[0], bytes[bytes.len() - 1]);
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
            return &value[1..value.len() - 1];
        }
    }
    value
}

#[cfg(test)]
mod tests {
    use super::{dotenv_entries, load_schema, parse_dotenv, resolve_schema_path};
    use crate::context::environment::CommandEnv;
    use tempfile::TempDir;

    #[test]
    fn load_schema_keeps_the_validator_warnings_with_their_position() {
        let temp_dir = TempDir::new().expect("temp dir");
        let path = temp_dir.path().join("schema.nautilus");
        std::fs::write(
            &path,
            "model Post {\n  id        Int      @id\n  updatedAt DateTime @updatedAt @default(now())\n}\n",
        )
        .expect("failed to write schema");

        let loaded = load_schema(&path).expect("a schema with warnings is valid");

        assert_eq!(loaded.ir.models.len(), 1);
        assert_eq!(loaded.warnings.len(), 1, "{:?}", loaded.warnings);
        assert!(
            loaded.warnings[0].contains("schema.nautilus:3:")
                && loaded.warnings[0].contains("has both @updatedAt and @default"),
            "{}",
            loaded.warnings[0]
        );
    }

    #[test]
    fn resolve_schema_path_auto_detects_first_nautilus_file() {
        let temp_dir = TempDir::new().expect("temp dir");
        let env = CommandEnv::fixed(temp_dir.path());

        std::fs::write(
            temp_dir.path().join("custom.nautilus"),
            "model User { id Int @id }\n",
        )
        .expect("failed to write custom schema");
        std::fs::write(
            temp_dir.path().join("alpha.nautilus"),
            "model Post { id Int @id }\n",
        )
        .expect("failed to write alpha schema");

        let resolved = resolve_schema_path(None, &env).expect("schema should auto-resolve");
        assert_eq!(
            resolved.file_name().and_then(|name| name.to_str()),
            Some("alpha.nautilus")
        );
    }

    #[test]
    fn resolve_schema_path_errors_when_no_nautilus_files_exist() {
        let temp_dir = TempDir::new().expect("temp dir");
        let env = CommandEnv::fixed(temp_dir.path());

        let err = resolve_schema_path(None, &env).expect_err("missing schema should fail");
        assert!(
            err.to_string()
                .contains("Schema file not found. Pass --schema <path> or create a .nautilus file")
        );
    }

    #[test]
    fn parse_dotenv_reads_quoted_values_and_skips_comments() {
        let entries = parse_dotenv(
            "# comment\n\nPLAIN=one\nDOUBLE=\"two\"\nSINGLE='three'\n  SPACED = four \nEMPTY=\n=novalue\nNO_EQUALS\n",
        );

        assert_eq!(
            entries,
            vec![
                ("PLAIN", "one"),
                ("DOUBLE", "two"),
                ("SINGLE", "three"),
                ("SPACED", "four"),
                ("EMPTY", ""),
            ]
        );
    }

    #[test]
    fn load_dotenv_prefers_the_schema_directory_over_the_working_directory() {
        let schema_dir = TempDir::new().expect("schema temp dir");
        let working_dir = TempDir::new().expect("working temp dir");
        let schema_path = schema_dir.path().join("schema.nautilus");
        std::fs::write(&schema_path, "model User { id Int @id }\n")
            .expect("failed to write schema");
        std::fs::write(schema_dir.path().join(".env"), "NAUTILUS_TEST_URL=beside\n")
            .expect("failed to write schema dotenv");
        std::fs::write(working_dir.path().join(".env"), "NAUTILUS_TEST_URL=cwd\n")
            .expect("failed to write cwd dotenv");

        let env = CommandEnv::fixed(working_dir.path()).with_dotenv(schema_path.to_str());

        assert_eq!(env.var("NAUTILUS_TEST_URL").as_deref(), Some("beside"));
    }

    #[test]
    fn load_dotenv_falls_back_to_the_working_directory() {
        let schema_dir = TempDir::new().expect("schema temp dir");
        let working_dir = TempDir::new().expect("working temp dir");
        let schema_path = schema_dir.path().join("schema.nautilus");
        std::fs::write(&schema_path, "model User { id Int @id }\n")
            .expect("failed to write schema");
        std::fs::write(working_dir.path().join(".env"), "NAUTILUS_TEST_URL=cwd\n")
            .expect("failed to write cwd dotenv");

        let env = CommandEnv::fixed(working_dir.path()).with_dotenv(schema_path.to_str());

        assert_eq!(env.var("NAUTILUS_TEST_URL").as_deref(), Some("cwd"));
    }

    #[test]
    fn load_dotenv_never_replaces_an_existing_value() {
        let working_dir = TempDir::new().expect("working temp dir");
        let schema_path = working_dir.path().join("schema.nautilus");
        std::fs::write(&schema_path, "model User { id Int @id }\n")
            .expect("failed to write schema");
        std::fs::write(
            working_dir.path().join(".env"),
            "NAUTILUS_TEST_URL=from-file\n",
        )
        .expect("failed to write dotenv");

        let env = CommandEnv::fixed(working_dir.path())
            .with_var("NAUTILUS_TEST_URL", "exported")
            .with_dotenv(schema_path.to_str());

        assert_eq!(env.var("NAUTILUS_TEST_URL").as_deref(), Some("exported"));
    }

    #[test]
    fn dotenv_entries_keep_the_first_value_of_a_repeated_key() {
        let working_dir = TempDir::new().expect("working temp dir");
        std::fs::write(
            working_dir.path().join(".env"),
            "NAUTILUS_TEST_URL=first
OTHER=kept
NAUTILUS_TEST_URL=second
",
        )
        .expect("failed to write dotenv");

        let entries = dotenv_entries(None, &CommandEnv::fixed(working_dir.path()));

        assert_eq!(
            entries,
            vec![
                ("NAUTILUS_TEST_URL".to_string(), "first".to_string()),
                ("OTHER".to_string(), "kept".to_string()),
            ]
        );
    }

    #[test]
    fn a_relative_schema_argument_finds_the_dotenv_beside_it_from_the_working_directory() {
        let working_dir = TempDir::new().expect("working temp dir");
        let schema_dir = working_dir.path().join("db");
        std::fs::create_dir(&schema_dir).expect("failed to create schema dir");
        std::fs::write(
            schema_dir.join("schema.nautilus"),
            "model User { id Int @id }
",
        )
        .expect("failed to write schema");
        std::fs::write(
            schema_dir.join(".env"),
            "NAUTILUS_TEST_URL=beside
",
        )
        .expect("failed to write schema dotenv");
        std::fs::write(
            working_dir.path().join(".env"),
            "NAUTILUS_TEST_URL=cwd
",
        )
        .expect("failed to write cwd dotenv");

        let env = CommandEnv::fixed(working_dir.path()).with_dotenv(Some("db/schema.nautilus"));

        assert_eq!(env.var("NAUTILUS_TEST_URL").as_deref(), Some("beside"));
    }
}
