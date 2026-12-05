use std::time::Instant;

use anyhow::Context;

use crate::context::database::{Connection, detect_provider, obfuscate_url, resolve_url};
use crate::context::environment::CommandEnv;
use crate::context::schema::{maybe_resolve_schema_path, parse_and_validate_schema};
use crate::tui;

/// Execute `nautilus db seed <file>` — run a SQL seed script against the database.
///
/// The file is executed as a raw SQL script inside a single transaction, so
/// statement boundaries are determined by the database parser rather than by
/// client-side string splitting. That makes a seed of pure DML all-or-nothing;
/// DDL in a MySQL seed still commits implicitly and survives a later failure.
pub async fn run(
    file: String,
    schema_arg: Option<String>,
    db_url_arg: Option<String>,
) -> anyhow::Result<()> {
    tui::print_header("db seed");

    let database_url = resolve_seed_url(
        schema_arg.as_deref(),
        db_url_arg.as_deref(),
        &CommandEnv::from_process(),
    )?;

    let sp = tui::spinner("Connecting to database…");
    let provider = detect_provider(&database_url)?;
    let conn = Connection::connect(&database_url, provider)
        .await
        .with_context(|| format!("Failed to connect to {}", obfuscate_url(&database_url)))?;
    tui::spinner_ok(sp, &format!("Connected  {}", obfuscate_url(&database_url)));

    let sp = tui::spinner(&format!("Reading {}…", file));
    let contents = std::fs::read_to_string(&file)
        .with_context(|| format!("Cannot read seed file: {}", file))?;

    if contents.trim().is_empty() {
        tui::spinner_ok(sp, "Seed file read — no SQL found");
        tui::print_summary_ok(
            "Nothing to seed",
            "The seed file contained no SQL statements",
        );
        return Ok(());
    }

    tui::spinner_ok(sp, "Seed file read");

    let sp = tui::spinner("Seeding database…");
    let start = Instant::now();

    conn.execute_script_in_transaction(&contents)
        .await
        .context("Seed failed — transaction was rolled back")?;

    let elapsed = start.elapsed();
    tui::spinner_ok(sp, "Seed transaction committed");

    tui::print_summary_ok(
        "Seeded",
        &format!(
            "SQL script applied  {:.0}ms",
            elapsed.as_secs_f64() * 1000.0
        ),
    );

    Ok(())
}

fn resolve_seed_url(
    schema_arg: Option<&str>,
    db_url_arg: Option<&str>,
    env: &CommandEnv,
) -> anyhow::Result<String> {
    if let Some(url) = db_url_arg {
        return resolve_url(url, env);
    }
    if let Some(path) = maybe_resolve_schema_path(schema_arg, env)?
        && let Some(datasource) = parse_and_validate_schema(&path)?.datasource
    {
        if let Some(url) = datasource.direct_url.as_deref()
            && let Ok(url) = resolve_url(url, env)
        {
            return Ok(url);
        }
        if !datasource.url.is_empty() {
            return resolve_url(&datasource.url, env);
        }
    }

    let url = env.var("DATABASE_URL").context(
        "No database URL found. Use --database-url, configure a schema datasource, or set DATABASE_URL.",
    )?;
    resolve_url(&url, env)
}

#[cfg(test)]
mod tests {
    use super::{resolve_seed_url, run};
    use crate::context::environment::CommandEnv;
    use crate::test_support::sqlite_url;
    use sqlx::Row;
    use tempfile::TempDir;

    #[test]
    fn seed_uses_the_schema_datasource_and_its_dotenv() {
        let project = TempDir::new().unwrap();
        let schema = project.path().join("schema.nautilus");
        let env = CommandEnv::fixed(project.path()).with_var("DATABASE_URL", "sqlite:ambient.db");
        assert_eq!(
            resolve_seed_url(None, None, &env).unwrap(),
            "sqlite:ambient.db"
        );
        std::fs::write(
            &schema,
            r#"datasource db { provider = "sqlite" url = env("APP_DB") }"#,
        )
        .unwrap();
        std::fs::write(project.path().join(".env"), "APP_DB=sqlite:project.db\n").unwrap();
        let env = env.with_dotenv(None);
        assert_eq!(
            resolve_seed_url(None, None, &env).unwrap(),
            "sqlite:project.db"
        );
        assert_eq!(
            resolve_seed_url(None, Some("sqlite:explicit.db"), &env).unwrap(),
            "sqlite:explicit.db"
        );
    }

    #[tokio::test]
    async fn run_executes_seed_script_without_client_side_semicolon_splitting() {
        let temp_dir = TempDir::new().expect("temp dir");
        let db_path = temp_dir.path().join("seed.db");
        let seed_path = temp_dir.path().join("seed.sql");
        let database_url = sqlite_url(&db_path);

        let seed = r#"CREATE TABLE notes (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  body TEXT NOT NULL
);

CREATE TABLE audit (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  body TEXT NOT NULL
);

CREATE TRIGGER notes_after_insert
AFTER INSERT ON notes
BEGIN
  INSERT INTO audit(body) VALUES('trigger; fired');
END;

INSERT INTO notes(body) VALUES('hello; world');
"#;
        std::fs::write(&seed_path, seed).expect("failed to write seed script");

        run(
            seed_path.to_string_lossy().to_string(),
            None,
            Some(database_url.clone()),
        )
        .await
        .expect("seed script should execute");

        let pool = sqlx::SqlitePool::connect(&database_url)
            .await
            .expect("failed to connect to sqlite db");

        let note = sqlx::query("SELECT body FROM notes")
            .fetch_one(&pool)
            .await
            .expect("note row should exist");
        let audit = sqlx::query("SELECT body FROM audit")
            .fetch_one(&pool)
            .await
            .expect("audit row should exist");

        assert_eq!(note.get::<String, _>("body"), "hello; world");
        assert_eq!(audit.get::<String, _>("body"), "trigger; fired");
    }
}
