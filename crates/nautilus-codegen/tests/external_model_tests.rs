//! An `@@external` model reaches no generated client, and neither does a
//! relation field pointing at it; the foreign-key column stays.

use nautilus_codegen::{GenerateOptions, InstallMode, generate_command};
use std::fs;
use std::path::Path;

const MODELS: &str = r#"
datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
}

model AuthUser {
  id Uuid @id
  @@map("users")
  @@schema("auth")
  @@external
}

model Profile {
  id       Uuid     @id
  nickname String
  owner    AuthUser @relation(fields: [id], references: [id], onDelete: Cascade)
}
"#;

const GENERATORS: &[(&str, &str)] = &[
    (
        "python",
        "provider = \"nautilus-client-py\"\n  interface = \"async\"",
    ),
    ("js", "provider = \"nautilus-client-js\""),
    (
        "rust",
        "provider = \"nautilus-client-rs\"\n  interface = \"async\"",
    ),
    (
        "java",
        "provider = \"nautilus-client-java\"\n  package = \"com.acme.db\"\n  group_id = \"com.acme\"\n  artifact_id = \"db-client\"\n  interface = \"sync\"",
    ),
];

fn generated_text(dir: &Path, out: &mut String) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            generated_text(&path, out);
        } else if let Ok(text) = fs::read_to_string(&path) {
            for line in text
                .lines()
                .filter(|line| !line.contains("SCHEMA_SOURCE: &str"))
            {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
}

#[test]
fn no_client_sees_the_external_model_or_the_relation_into_it() {
    for (language, generator) in GENERATORS {
        let fixture = tempfile::tempdir().unwrap();
        let output = fixture.path().join("client");
        let schema_path = fixture.path().join("schema.nautilus");
        fs::write(
            &schema_path,
            format!(
                "{MODELS}\ngenerator client {{\n  {generator}\n  output = {:?}\n}}\n",
                output.to_string_lossy().replace('\\', "/")
            ),
        )
        .unwrap();
        generate_command(
            &schema_path,
            GenerateOptions {
                install: InstallMode::Never,
                ..Default::default()
            },
        )
        .unwrap_or_else(|error| panic!("{language}: {error:#}"));

        let mut code = String::new();
        generated_text(&output, &mut code);
        assert!(code.contains("nickname"), "{language}: Profile is missing");
        for absent in ["AuthUser", "authUser", "auth_user"] {
            assert!(!code.contains(absent), "{language} mentions {absent}");
        }
        let relation_field = code.lines().any(|line| {
            let line = line.trim_start();
            line.starts_with("owner:")
                || line.starts_with("owner?:")
                || line.starts_with("pub owner:")
                || line.contains(" owner(")
        });
        assert!(!relation_field, "{language} exposes the relation field");
    }
}
