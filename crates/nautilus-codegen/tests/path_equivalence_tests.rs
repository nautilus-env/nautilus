use nautilus_codegen::{GenerateOptions, InstallMode, generate_command};
use std::{fs, path::Path, process::Command};

mod common;

const SCHEMA: &str = include_str!("fixtures/path_equivalence/schema.nautilus");

#[test]
fn generated_rust_client_and_engine_paths_agree() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let fixture = tempfile::tempdir_in(root).unwrap();
    let schema = tempfile::NamedTempFile::new_in(root).unwrap();
    fs::write(
        schema.path(),
        format!(
            "{SCHEMA}\ngenerator client {{\n  provider = \"nautilus-client-rs\"\n  interface = \"async\"\n  output = {:?}\n}}\n",
            fixture.path().to_str().unwrap(),
        ),
    )
    .unwrap();
    generate_command(
        schema.path(),
        GenerateOptions {
            standalone: true,
            install: InstallMode::Never,
            ..Default::default()
        },
    )
    .unwrap();
    let manifest_path = fixture.path().join("Cargo.toml");
    let mut manifest = fs::read_to_string(&manifest_path).unwrap();
    manifest.push_str(
        "\n[dev-dependencies]\n\
         nautilus-migrate = { path = \"../crates/nautilus-migrate\", package = \"nautilus-orm-migrate\" }\n\
         tempfile = \"3\"\n\
         tracing = \"0.1\"\n\
         tracing-subscriber = { version = \"0.3\", default-features = false, features = [\"fmt\", \"std\"] }\n",
    );
    manifest.push_str(&common::local_nautilus_patch(root));
    fs::write(&manifest_path, manifest).unwrap();
    fs::copy(root.join("Cargo.lock"), fixture.path().join("Cargo.lock")).unwrap();
    let tests = fixture.path().join("tests");
    fs::create_dir(&tests).unwrap();
    fs::write(tests.join("schema.nautilus"), SCHEMA).unwrap();
    for (path, source) in [
        (
            "equivalence.rs",
            include_str!("fixtures/path_equivalence/equivalence.rs"),
        ),
        (
            "engine/mod.rs",
            include_str!("fixtures/path_equivalence/engine.rs"),
        ),
        (
            "client/mod.rs",
            include_str!("fixtures/path_equivalence/client.rs"),
        ),
        (
            "common/mod.rs",
            include_str!("../../nautilus-engine/tests/common/mod.rs"),
        ),
    ] {
        let path = tests.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, source).unwrap();
    }
    let span_test = "client::every_statement_runs_in_a_statement_span_in_every_mode";
    for (name, filters) in [
        ("equivalence", &[][..]),
        ("statement spans", &["--ignored", "--exact", span_test][..]),
    ] {
        let output = Command::new("cargo")
            .args(["test", "--quiet", "--offline", "--manifest-path"])
            .arg(&manifest_path)
            .args(["--test", "equivalence", "--", "--nocapture"])
            .args(filters)
            .env("CARGO_TARGET_DIR", root.join("target/path-equivalence"))
            .output()
            .expect("failed to execute the generated Rust consumer");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "generated consumer {name} failed:\n{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr),
        );
        if !filters.is_empty() {
            assert!(
                stdout.contains("running 1 test"),
                "{span_test} did not run:\n{stdout}"
            );
        }
    }
}
