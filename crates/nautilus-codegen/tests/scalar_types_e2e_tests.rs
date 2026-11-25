//! The generated Rust client with the date, time, interval, network and narrow
//! numeric scalars, run against PostgreSQL in direct and embedded modes; also
//! the list filters and `push` on a `SmallInt[]` and a `VarChar[]`, whose
//! elements bind as another type than the column's.

use nautilus_codegen::{GenerateOptions, InstallMode, generate_command};
use std::{fs, path::Path, process::Command};

mod common;

#[test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
fn generated_rust_postgres_new_scalars() {
    let database = std::env::var("NAUTILUS_TEST_POSTGRES_URL").expect("PostgreSQL test URL");
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let table = format!(
        "rust_scalars_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let fixture = tempfile::tempdir_in(root).unwrap();
    let schema = fixture.path().join("schema.nautilus");
    let output_path = fixture.path().to_string_lossy().replace('\\', "/");
    fs::write(
        &schema,
        format!(
            r#"
datasource db {{ provider = "postgresql" url = env("NAUTILUS_TEST_POSTGRES_URL") }}
generator client {{ provider = "nautilus-client-rs" interface = "async" output = "{output_path}" }}
model Host {{
  id      Int        @id
  day     Date
  clock   Time?
  at      DateTimeTz
  address Inet
  network Cidr?
  uptime  Interval
  windows Interval[]
  ratios  Float4[]
  seats   SmallInt
  ratio   Float4
  ranks   SmallInt[]
  codes   VarChar(4)[]
  @@map("{table}")
}}
"#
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
    let manifest_path = fixture.path().join("Cargo.toml");
    let manifest = fs::read_to_string(&manifest_path).unwrap();
    fs::write(
        &manifest_path,
        manifest + &common::local_nautilus_patch(root),
    )
    .unwrap();
    fs::copy(root.join("Cargo.lock"), fixture.path().join("Cargo.lock")).unwrap();
    let tests = fixture.path().join("tests");
    fs::create_dir(&tests).unwrap();
    fs::write(
        tests.join("scalar_types.rs"),
        include_str!("fixtures/scalar_types/rust.rs").replace("__TABLE__", &table),
    )
    .unwrap();
    let output = Command::new("cargo")
        .args(["test", "--quiet", "--offline", "--manifest-path"])
        .arg(&manifest_path)
        .args(["--test", "scalar_types", "--", "--nocapture"])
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
