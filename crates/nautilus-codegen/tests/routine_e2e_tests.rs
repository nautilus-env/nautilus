use nautilus_codegen::{GenerateOptions, InstallMode, generate_command};
use std::{fs, path::Path, process::Command};

mod common;

#[test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
fn generated_rust_postgres_routines() {
    let database = std::env::var("NAUTILUS_TEST_POSTGRES_URL").expect("PostgreSQL test URL");
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let fixture = tempfile::tempdir_in(root).unwrap();
    let schema = fixture.path().join("schema.nautilus");
    let client = fixture.path().join("client");
    fs::write(
        &schema,
        format!(
            "{}\ngenerator client {{ provider = \"nautilus-client-rs\" interface = \"async\" output = \"client\" }}\n",
            include_str!("fixtures/routines/schema.nautilus")
        ),
    )
    .unwrap();
    generate_command(
        &schema,
        GenerateOptions {
            standalone: true,
            install: InstallMode::Never,
            ..Default::default()
        },
    )
    .unwrap();
    let manifest_path = client.join("Cargo.toml");
    let manifest = fs::read_to_string(&manifest_path).unwrap();
    fs::write(
        &manifest_path,
        manifest + &common::local_nautilus_patch(root),
    )
    .unwrap();
    fs::copy(root.join("Cargo.lock"), client.join("Cargo.lock")).unwrap();
    let tests = client.join("tests");
    fs::create_dir(&tests).unwrap();
    fs::write(
        tests.join("routines.rs"),
        include_str!("fixtures/routines/rust.rs"),
    )
    .unwrap();
    let output = Command::new("cargo")
        .args(["test", "--quiet", "--offline", "--manifest-path"])
        .arg(&manifest_path)
        .args(["--test", "routines", "--", "--nocapture"])
        .env("NAUTILUS_TEST_POSTGRES_URL", &database)
        .env("CARGO_TARGET_DIR", root.join("target/path-equivalence"))
        .output()
        .expect("failed to execute the generated Rust consumer");
    assert!(
        output.status.success(),
        "generated consumer failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}
