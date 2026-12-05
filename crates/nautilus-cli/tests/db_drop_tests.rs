use std::{fs, path::Path, process::Command};

fn nautilus(dir: &Path, args: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_nautilus"))
        .current_dir(dir)
        .env_remove("DATABASE_URL")
        .arg("--no-update-check")
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn drop_makes_migrations_pending_even_when_only_history_remains() {
    let project = tempfile::tempdir().unwrap();
    let dir = project.path();
    fs::write(
        dir.join("schema.nautilus"),
        r#"
datasource db { provider = "sqlite" url = "sqlite:dev.db" }
model Note { id Int @id }
"#,
    )
    .unwrap();
    fs::write(dir.join("clear.sql"), "DROP TABLE Note;").unwrap();

    nautilus(dir, &["migrate", "generate", "init"]);
    nautilus(dir, &["migrate", "apply"]);
    nautilus(dir, &["db", "drop", "--force"]);
    assert!(nautilus(dir, &["migrate", "status"]).contains("0 applied, 1 pending"));
    assert!(nautilus(dir, &["migrate", "apply"]).contains("1 applied, 0 skipped"));

    nautilus(
        dir,
        &["db", "seed", "clear.sql", "--database-url", "sqlite:dev.db"],
    );
    nautilus(dir, &["db", "drop", "--force"]);
    assert!(nautilus(dir, &["migrate", "status"]).contains("0 applied, 1 pending"));
    nautilus(dir, &["migrate", "apply"]);
    nautilus(dir, &["db", "status", "--exit-code"]);
}
