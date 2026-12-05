use anyhow::{Context, ensure};

use crate::context::MigrateContext;
use crate::tui;

pub(super) enum Resolution {
    Applied(String),
    RolledBack(String),
}

pub(super) async fn run(
    resolution: Resolution,
    schema: Option<String>,
    database_url: Option<String>,
    migrations_dir: Option<String>,
) -> anyhow::Result<()> {
    tui::print_header("migrate resolve");

    let sp = tui::spinner("Loading schema and connecting…");
    let ctx = MigrateContext::build(schema, database_url, migrations_dir, false).await?;
    tui::spinner_ok(sp, "Connected");

    let names = ctx
        .store
        .list_migration_names()
        .context("Failed to list migration files")?;

    match resolution {
        Resolution::Applied(name) => {
            ensure!(
                names.contains(&name),
                "Migration files for '{name}' not found"
            );
            let mut session = ctx.lock().await?;
            let migration = session
                .load_migration(&ctx.store, &name)
                .await
                .with_context(|| format!("Failed to load migration {name}"))?;
            session
                .resolve_applied(&migration)
                .await
                .with_context(|| format!("Failed to mark migration {name} as applied"))?;
            tui::print_summary_ok(
                &format!("{name} marked applied"),
                "Migration history updated",
            );
        }
        Resolution::RolledBack(name) => {
            let removed = ctx
                .lock()
                .await?
                .resolve_rolled_back(&name)
                .await
                .with_context(|| format!("Failed to mark migration {name} as rolled back"))?;
            ensure!(
                removed || names.contains(&name),
                "Migration '{name}' not found"
            );
            tui::print_summary_ok(
                &format!("{name} marked rolled back"),
                "Run `nautilus migrate apply` to apply pending migrations",
            );
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::migrate::{apply, generate, rollback, status};

    #[tokio::test]
    async fn baseline_and_resolve_gate_apply_and_rollback_on_drift() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let schema_path = dir.path().join("schema.nautilus");
        let db_path = dir.path().join("database.db");
        let db_url = format!("{}?mode=rwc", crate::test_support::sqlite_url(&db_path));
        let schema = || Some(schema_path.to_string_lossy().into_owned());
        let url = || Some(db_url.replacen("sqlite:", "sqlite://", 1));
        std::fs::write(
            &schema_path,
            r#"datasource db { provider = "sqlite" url = env("NAUTILUS_BASELINE_OFFLINE_URL") }
model User { id Int @id }
"#,
        )?;
        generate::run(None, true, schema(), None, None, &[]).await?;
        assert!(!db_path.exists());

        let migrations = dir.path().join("migrations");
        let store = nautilus_migrate::MigrationFileStore::new(&migrations);
        let names = store.list_migration_names()?;
        assert_eq!(names.len(), 1);
        let baseline = &names[0];
        assert!(baseline.ends_with("_baseline"));
        let error = generate::run(None, true, schema(), None, None, &[])
            .await
            .unwrap_err();
        assert!(error.to_string().contains("first migration"));

        let pool = sqlx::SqlitePool::connect(&db_url).await?;
        sqlx::raw_sql("CREATE TABLE User (id INTEGER PRIMARY KEY); INSERT INTO User VALUES (42)")
            .execute(&pool)
            .await?;
        run(Resolution::Applied(baseline.clone()), schema(), url(), None).await?;
        apply::run(schema(), url(), None).await?;

        let baseline_dir = migrations.join(baseline);
        std::fs::write(baseline_dir.join("down.sql"), "DROP TABLE User;\n")?;
        store.write_migration(
            "99999999999999_pending",
            &["CREATE TABLE pending (id INTEGER PRIMARY KEY)".into()],
            &["DROP TABLE pending".into()],
        )?;
        let error = apply::run(schema(), url(), None).await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains(&format!("changed: [{baseline}]"))
        );
        let error = rollback::run(1, schema(), url(), None).await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains(&format!("changed: [{baseline}]"))
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM sqlite_master WHERE name = 'pending'"
            )
            .fetch_one(&pool)
            .await?,
            0
        );
        run(Resolution::Applied(baseline.clone()), schema(), url(), None).await?;
        apply::run(schema(), url(), None).await?;
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT id FROM User")
                .fetch_one(&pool)
                .await?,
            42
        );

        std::fs::rename(&migrations, dir.path().join("saved_migrations"))?;
        let error = apply::run(schema(), url(), None).await.unwrap_err();
        assert!(error.to_string().contains(&format!("missing: [{baseline}")));
        status::run(schema(), url(), None).await?;
        let error = run(Resolution::Applied(baseline.clone()), schema(), url(), None)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("not found"));
        run(
            Resolution::RolledBack(baseline.clone()),
            schema(),
            url(),
            None,
        )
        .await?;
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT name FROM _nautilus_migrations")
                .fetch_one(&pool)
                .await?,
            "99999999999999_pending"
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT id FROM User")
                .fetch_one(&pool)
                .await?,
            42
        );
        Ok(())
    }
}
