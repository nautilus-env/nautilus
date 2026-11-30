use std::{fs, process::Command};

#[test]
fn standalone_generation_accepts_a_relative_schema_path() {
    let project = tempfile::tempdir().unwrap();
    let workspace = "[workspace]\nmembers = []\nresolver = \"3\"\n";
    fs::write(project.path().join("Cargo.toml"), workspace).unwrap();
    fs::write(
        project.path().join("schema.nautilus"),
        r#"
datasource db { provider = "sqlite" url = "sqlite::memory:" }
generator client { provider = "nautilus-client-rs" output = "./generated" }
model Widget { id Int @id }
"#,
    )
    .unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_nautilus"))
        .current_dir(project.path())
        .args([
            "generate",
            "--schema",
            "schema.nautilus",
            "--standalone",
            "--no-update-check",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let generated = fs::read_to_string(project.path().join("generated/Cargo.toml")).unwrap();
    assert!(generated.lines().any(|line| line == "[workspace]"));
    assert_eq!(
        fs::read_to_string(project.path().join("Cargo.toml")).unwrap(),
        workspace
    );
}
