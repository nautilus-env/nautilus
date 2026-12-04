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

fn generate_in(dir: &std::path::Path, schema: &str) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_nautilus"))
        .current_dir(dir)
        .args([
            "generate",
            "--schema",
            schema,
            "--no-install",
            "--no-update-check",
        ])
        .output()
        .unwrap()
}

const JS_SCHEMA: &str = r#"
datasource db { provider = "sqlite" url = "sqlite::memory:" }
generator client { provider = "nautilus-client-js" output = "OUTPUT" }
model Note { id Int @id }
"#;

#[test]
fn generation_refuses_an_output_directory_holding_files_it_did_not_write() {
    let project = tempfile::tempdir().unwrap();
    fs::write(
        project.path().join("schema.nautilus"),
        JS_SCHEMA.replace("OUTPUT", "src"),
    )
    .unwrap();
    fs::create_dir(project.path().join("src")).unwrap();
    fs::write(project.path().join("src/app.js"), "keep me").unwrap();

    let output = generate_in(project.path(), "schema.nautilus");

    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("did not write"), "{stderr}");
    assert_eq!(
        fs::read_to_string(project.path().join("src/app.js")).unwrap(),
        "keep me"
    );
    assert!(!project.path().join("src/index.js").exists());
}

#[test]
fn a_relative_output_is_read_from_the_schema_directory() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    fs::create_dir_all(project.join("db")).unwrap();
    fs::write(
        project.join("db/schema.nautilus"),
        JS_SCHEMA.replace("OUTPUT", "../client"),
    )
    .unwrap();

    for _ in 0..2 {
        let output = generate_in(&project, "db/schema.nautilus");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    assert!(project.join("client/index.js").is_file());
    assert!(project.join("client/.nautilus-generated").is_file());
    assert!(!root.path().join("client").exists());
}
