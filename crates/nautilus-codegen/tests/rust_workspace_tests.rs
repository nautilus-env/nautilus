//! Where `nautilus generate` leaves a generated Rust crate relative to the
//! Cargo workspace around it.

use nautilus_codegen::{GenerateOptions, InstallMode, generate_command};
use std::path::{Path, PathBuf};
use std::{fs, process::Command};

mod common;

const MODELS: &str = r#"
datasource db {
  provider = "sqlite"
  url      = "sqlite::memory:"
}

model User {
  id    Int    @id @default(autoincrement())
  email String @unique
}
"#;

fn write_schema(dir: &Path, output: &Path) -> PathBuf {
    let schema = dir.join("schema.nautilus");
    fs::write(
        &schema,
        format!(
            "{MODELS}\ngenerator client {{\n  provider = \"nautilus-client-rs\"\n  interface = \"async\"\n  output = \"{}\"\n}}\n",
            output.to_string_lossy().replace('\\', "/")
        ),
    )
    .unwrap();
    schema
}

fn generate(schema: &Path, install: InstallMode, standalone: bool) -> anyhow::Result<()> {
    generate_command(
        schema,
        GenerateOptions {
            install,
            standalone,
            ..Default::default()
        },
    )
}

/// A workspace outside this repository whose one member, `app`, depends on the
/// client generated into `db`.
fn user_workspace() -> tempfile::TempDir {
    let workspace = tempfile::TempDir::new().unwrap();
    fs::write(
        workspace.path().join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\"]\nresolver = \"3\"\n",
    )
    .unwrap();
    fs::create_dir_all(workspace.path().join("app/src")).unwrap();
    fs::write(
        workspace.path().join("app/Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
         [dependencies]\ndb = { package = \"nautilus-client\", path = \"../db\" }\n",
    )
    .unwrap();
    fs::write(
        workspace.path().join("app/src/main.rs"),
        "use db::nautilus_core::FindManyArgs;\n\nfn main() {\n    let _connect = db::Client::sqlite(\"sqlite::memory:\");\n    let _user: Option<db::User> = None;\n    let _args = FindManyArgs::default();\n}\n",
    )
    .unwrap();
    workspace
}

fn members(workspace: &Path) -> Vec<String> {
    let manifest: toml_edit::DocumentMut = fs::read_to_string(workspace.join("Cargo.toml"))
        .unwrap()
        .parse()
        .unwrap();
    manifest["workspace"]["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|member| member.as_str().unwrap().to_string())
        .collect()
}

fn declares_workspace(crate_dir: &Path) -> bool {
    fs::read_to_string(crate_dir.join("Cargo.toml"))
        .unwrap()
        .parse::<toml_edit::DocumentMut>()
        .unwrap()
        .contains_key("workspace")
}

#[test]
fn a_generated_crate_joins_the_workspace_around_it_and_builds_there() {
    let workspace = user_workspace();
    let output = workspace.path().join("app").join("..").join("db");
    let schema = write_schema(workspace.path(), &output);

    generate(&schema, InstallMode::Auto, false).unwrap();
    assert_eq!(members(workspace.path()), ["app", "db"]);
    assert!(!declares_workspace(&workspace.path().join("db")));

    generate(&schema, InstallMode::Auto, false).unwrap();
    assert_eq!(members(workspace.path()), ["app", "db"]);

    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let manifest_path = workspace.path().join("Cargo.toml");
    let manifest = fs::read_to_string(&manifest_path).unwrap();
    fs::write(
        &manifest_path,
        manifest + &common::local_nautilus_patch(root),
    )
    .unwrap();
    fs::copy(root.join("Cargo.lock"), workspace.path().join("Cargo.lock")).unwrap();

    let build = Command::new("cargo")
        .args(["check", "--quiet", "--offline", "--manifest-path"])
        .arg(&manifest_path)
        .args(["-p", "app"])
        .env("CARGO_TARGET_DIR", root.join("target/path-equivalence"))
        .output()
        .expect("failed to run cargo check");
    assert!(
        build.status.success(),
        "the workspace with the generated crate does not build:\n{}",
        String::from_utf8_lossy(&build.stderr),
    );
}

#[test]
fn a_crate_no_workspace_contains_stands_alone_unless_joining_one_was_asked_for() {
    let dir = tempfile::TempDir::new().unwrap();
    let output = dir.path().join("db");
    let schema = write_schema(dir.path(), &output);

    generate(&schema, InstallMode::Auto, false).unwrap();
    assert!(output.join("Cargo.toml").exists());

    let error = generate(&schema, InstallMode::Always, false).unwrap_err();
    assert!(
        error.to_string().contains("No Cargo workspace contains"),
        "{error}"
    );
}

#[test]
fn a_standalone_crate_stays_out_of_the_workspace_around_it() {
    let workspace = user_workspace();
    let output = workspace.path().join("db");
    let schema = write_schema(workspace.path(), &output);

    generate(&schema, InstallMode::Auto, true).unwrap();
    assert_eq!(members(workspace.path()), ["app"]);
    assert!(declares_workspace(&output));

    generate(&schema, InstallMode::Never, false).unwrap();
    assert_eq!(members(workspace.path()), ["app"]);
    assert!(!declares_workspace(&output));
}
