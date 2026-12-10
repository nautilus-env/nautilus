use std::time::Instant;

use anyhow::{Context, bail};
use nautilus_migrate::{
    Change, ChangeRisk, DdlGenerator, DiffApplier, EnumLabelRename, RenameDestination,
    check_mysql_key_widths, check_pg_cron_jobs, validate_enum_label_renames,
};

use crate::context::DbContext;
use crate::context::enum_labels::diff_renaming_enum_labels;
use crate::context::report::apply_changes;
use crate::{commands::generate::run_generate, tui};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PostGenerateContext {
    AlreadyInSync,
    AppliedChanges,
}

/// Execute `nautilus db push` — compute the diff between the local schema and
/// the live database, then apply every change (with confirmation for
/// destructive operations).
pub async fn run(
    schema_arg: Option<String>,
    db_url_arg: Option<String>,
    accept_data_loss: bool,
    rename_enum_labels: &[EnumLabelRename],
    no_generate: bool,
) -> anyhow::Result<()> {
    tui::print_header("db push");

    let schema_arg_for_generate = schema_arg.clone();
    let ctx = DbContext::build_for_push(schema_arg, db_url_arg).await?;
    validate_enum_label_renames(rename_enum_labels, &ctx.schema_ir)?;

    let sp = tui::spinner("Waiting for migration lock…");
    let mut session = ctx
        .conn
        .lock()
        .await
        .context("Failed to acquire migration lock")?;
    tui::spinner_ok(sp, "Migration lock acquired");

    let sp = tui::spinner("Inspecting live schema…");
    let live = ctx
        .inspector()
        .inspect()
        .await
        .context("Failed to inspect live schema")?;
    tui::spinner_ok(
        sp,
        &format!(
            "Live schema read  ({} table{})",
            live.tables.len(),
            if live.tables.len() == 1 { "" } else { "s" },
        ),
    );

    check_mysql_key_widths(&live, &ctx.schema_ir, false)?;
    check_pg_cron_jobs(&live, &ctx.schema_ir)?;
    session
        .check_required_composite_fields(&live, &ctx.schema_ir)
        .await?;

    let (live, raw_changes) = diff_renaming_enum_labels(
        &mut session,
        &live,
        &ctx.schema_ir,
        ctx.provider,
        rename_enum_labels,
        RenameDestination::InspectedDatabase,
    )
    .await?;

    if raw_changes.is_empty() {
        drop(session);
        tui::print_summary_ok(
            "No changes detected",
            "Database is already in sync with the schema",
        );
        return maybe_run_post_generate(
            PostGenerateContext::AlreadyInSync,
            schema_arg_for_generate,
            no_generate,
            ctx.schema_ir.generator.is_some(),
        )
        .await;
    }

    let classified: Vec<(Change, ChangeRisk)> = raw_changes
        .into_iter()
        .map(|c| {
            let r = c.risk();
            (c, r)
        })
        .collect();

    tui::print_diff_summary(&classified);

    let has_destructive = classified
        .iter()
        .any(|(_, r)| *r == ChangeRisk::Destructive);

    if has_destructive {
        if accept_data_loss {
            tui::print_warning("--accept-data-loss passed — skipping confirmation");
        } else {
            tui::print_warning_box(
                "Destructive changes detected. Some operations will cause data loss.",
            );
            if !tui::confirm_destructive() {
                println!();
                tui::print_summary_err("Aborted", "No changes were applied");
                bail!("Aborted by user");
            }
        }
    }

    tui::print_section("Applying changes");

    let start = Instant::now();
    let generator = DdlGenerator::new(ctx.provider);
    let applier = DiffApplier::new(ctx.provider, &generator, &ctx.schema_ir, &live);

    let result = apply_changes(&classified, &applier, &live, ctx.provider, async |plan| {
        session.apply_plan(plan).await
    })
    .await?;
    drop(session);

    let elapsed = start.elapsed();
    let (ok, failed) = (result.applied, result.failed);

    if failed == 0 {
        tui::print_summary_ok(
            "Done",
            &format!("{ok} applied  {:.0}ms", elapsed.as_secs_f64() * 1000.0),
        );
        maybe_run_post_generate(
            PostGenerateContext::AppliedChanges,
            schema_arg_for_generate,
            no_generate,
            ctx.schema_ir.generator.is_some(),
        )
        .await
    } else {
        tui::print_summary_err(
            if result.partial {
                "Stopped with the schema part-way"
            } else {
                "Completed with errors"
            },
            &format!(
                "{ok} applied, {failed} not applied  {:.0}ms",
                elapsed.as_secs_f64() * 1000.0,
            ),
        );
        if result.partial {
            bail!("{failed} change(s) not applied; {ok} already committed and not rolled back");
        }
        bail!("{failed} change(s) not applied");
    }
}

async fn maybe_run_post_generate(
    context: PostGenerateContext,
    schema_arg: Option<String>,
    no_generate: bool,
    has_generator: bool,
) -> anyhow::Result<()> {
    if no_generate {
        tui::print_section("Generating client code");
        tui::print_warning("--no-generate passed — skipping client generation");
        return Ok(());
    }
    if !has_generator {
        return Ok(());
    }

    finalize_post_generate(context, run_post_generate(schema_arg).await)
}

async fn run_post_generate(schema_arg: Option<String>) -> anyhow::Result<()> {
    tui::print_section("Generating client code");
    tokio::task::spawn_blocking(move || run_generate(schema_arg, false, false, false, false))
        .await
        .unwrap_or_else(|e| Err(anyhow::anyhow!("Generate task error: {}", e)))
}

fn finalize_post_generate(
    context: PostGenerateContext,
    result: anyhow::Result<()>,
) -> anyhow::Result<()> {
    result.with_context(|| match context {
        PostGenerateContext::AlreadyInSync => {
            "Database is already in sync, but client generation failed"
        }
        PostGenerateContext::AppliedChanges => {
            "Database changes were applied successfully, but client generation failed"
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{PostGenerateContext, finalize_post_generate, maybe_run_post_generate};
    use crate::test_support::{CurrentDirGuard, lock_working_dir_async, sqlite_url};
    use nautilus_migrate::{DatabaseProvider, Migration, MigrationExecutor, MigrationFileStore};
    use sqlx::query_scalar;
    use std::time::Duration;
    use tempfile::TempDir;

    #[test]
    fn finalize_post_generate_keeps_success() {
        assert!(finalize_post_generate(PostGenerateContext::AppliedChanges, Ok(())).is_ok());
    }

    #[test]
    fn finalize_post_generate_wraps_error_after_noop_sync() {
        let err = finalize_post_generate(
            PostGenerateContext::AlreadyInSync,
            Err(anyhow::anyhow!("install step failed")),
        )
        .expect_err("expected wrapped error");

        assert_eq!(
            err.to_string(),
            "Database is already in sync, but client generation failed"
        );
        assert_eq!(err.root_cause().to_string(), "install step failed",);
    }

    #[test]
    fn finalize_post_generate_wraps_error_after_applied_sync() {
        let err = finalize_post_generate(
            PostGenerateContext::AppliedChanges,
            Err(anyhow::anyhow!("python package install failed")),
        )
        .expect_err("expected wrapped error");

        assert_eq!(
            err.to_string(),
            "Database changes were applied successfully, but client generation failed"
        );
        assert_eq!(
            err.root_cause().to_string(),
            "python package install failed",
        );
    }

    #[tokio::test]
    async fn maybe_run_post_generate_skips_generation_when_disabled() {
        let _cwd_lock = lock_working_dir_async().await;
        let temp_dir = TempDir::new().expect("temp dir");
        let _dir_guard = CurrentDirGuard::set(temp_dir.path());
        let db_path = temp_dir.path().join("push.db");
        let schema_path = temp_dir.path().join("schema.nautilus");
        let output_path = temp_dir.path().join("generated");
        let database_url = sqlite_url(&db_path);

        std::fs::write(&output_path, "occupied").expect("failed to create occupied output path");
        std::fs::write(
            &schema_path,
            format!(
                r#"datasource db {{
  provider = "sqlite"
  url      = "{database_url}"
}}

model User {{
  id Int @id @default(autoincrement())
}}

generator client {{
  provider = "nautilus-client-rs"
  output   = "./generated"
  interface = "async"
}}
"#
            ),
        )
        .expect("failed to write schema");

        super::run(
            Some(schema_path.to_string_lossy().to_string()),
            Some(database_url.clone()),
            false,
            &[],
            true,
        )
        .await
        .expect("db push should succeed when generation is skipped");

        let pool = sqlx::SqlitePool::connect(&database_url)
            .await
            .expect("failed to connect to sqlite db");
        let table_exists: i64 = query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
        )
        .fetch_one(&pool)
        .await
        .expect("failed to inspect sqlite tables");

        assert_eq!(table_exists, 1);
    }

    #[tokio::test]
    async fn apply_and_push_read_database_state_after_the_migration_lock() -> anyhow::Result<()> {
        let _cwd_lock = lock_working_dir_async().await;
        let temp_dir = TempDir::new()?;
        let _dir_guard = CurrentDirGuard::set(temp_dir.path());
        let database_url = format!(
            "{}?mode=rwc",
            sqlite_url(&temp_dir.path().join("shared.db"))
        );
        let schema = temp_dir.path().join("schema.nautilus");
        std::fs::write(
            &schema,
            format!(
                r#"datasource db {{ provider = "sqlite" url = "{database_url}" }}
model User {{ id Int @id }}
"#,
            ),
        )?;

        let store = MigrationFileStore::new(temp_dir.path().join("migrations"));
        let migration = Migration::new(
            "001_user".into(),
            vec![r#"CREATE TABLE "User" (id INTEGER PRIMARY KEY)"#.to_owned()],
            vec![],
        );
        store.write_migration(&migration.name, &migration.up_sql, &migration.down_sql)?;

        sqlx::any::install_default_drivers();
        let pool = sqlx::AnyPool::connect(&database_url).await?;
        let executor = MigrationExecutor::new(pool, DatabaseProvider::Sqlite);
        let mut session = executor.lock().await?;
        session.init().await?;

        let schema_path = schema.to_string_lossy().into_owned();
        let database_url = database_url.replacen("sqlite:", "sqlite://", 1);
        let push = super::run(
            Some(schema_path.clone()),
            Some(database_url.clone()),
            false,
            &[],
            true,
        );
        let apply =
            crate::commands::migrate::apply::run(Some(schema_path), Some(database_url), None);
        let commands = async { tokio::try_join!(push, apply) };
        tokio::pin!(commands);
        assert!(
            tokio::time::timeout(Duration::from_millis(300), &mut commands)
                .await
                .is_err()
        );

        session.apply_migration(&migration).await?;
        drop(session);
        tokio::time::timeout(Duration::from_secs(5), commands).await??;
        Ok(())
    }

    #[tokio::test]
    async fn push_keeps_rows_of_a_remapped_enum_variant_only_with_its_new_label()
    -> anyhow::Result<()> {
        let _cwd_lock = lock_working_dir_async().await;
        let temp_dir = TempDir::new()?;
        let _dir_guard = CurrentDirGuard::set(temp_dir.path());
        let database_url = sqlite_url(&temp_dir.path().join("relabel.db"));
        let schema = temp_dir.path().join("schema.nautilus");
        let write_schema = |label: &str| {
            std::fs::write(
                &schema,
                format!(
                    r#"datasource db {{ provider = "sqlite" url = "{database_url}" }}
enum Status {{
  ACTIVE @map("{label}")
  DONE
}}
model T {{
  id   Int           @id
  s    Status        @default(ACTIVE)
  tags Status[] @store(json)
}}
"#
                ),
            )
        };
        let schema_arg = || Some(schema.to_string_lossy().into_owned());
        let rows = async || -> anyhow::Result<Vec<(i64, String, Option<String>)>> {
            let pool = sqlx::SqlitePool::connect(&database_url).await?;
            let rows = sqlx::query_as(r#"SELECT id, s, tags FROM "T" ORDER BY id"#)
                .fetch_all(&pool)
                .await?;
            pool.close().await;
            Ok(rows)
        };

        write_schema("active")?;
        super::run(schema_arg(), None, false, &[], true).await?;
        let pool = sqlx::SqlitePool::connect(&database_url).await?;
        sqlx::query(r#"INSERT INTO "T" (id, s, tags) VALUES (1, 'active', '["active","DONE"]'), (2, 'DONE', NULL)"#)
            .execute(&pool)
            .await?;
        pool.close().await;
        let before = rows().await?;

        write_schema("is_active")?;
        let error = super::run(schema_arg(), None, false, &[], true)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains(r#"T.s (Status): "active""#), "{error}");
        assert!(error.contains(r#"T.tags (Status): "active""#), "{error}");
        assert!(
            error.contains("--rename-enum-label Status.active=NEW;"),
            "{error}"
        );
        assert_eq!(rows().await?, before);

        let renames = ["Status.active=is_active"
            .parse()
            .map_err(anyhow::Error::msg)?];
        for _ in 0..2 {
            super::run(schema_arg(), None, false, &renames, true).await?;
            assert_eq!(
                rows().await?,
                [
                    (
                        1,
                        "is_active".to_owned(),
                        Some(r#"["is_active","DONE"]"#.to_owned())
                    ),
                    (2, "DONE".to_owned(), None),
                ]
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn push_without_a_generator_leaves_the_workspace_alone() -> anyhow::Result<()> {
        let _cwd_lock = lock_working_dir_async().await;
        let temp_dir = TempDir::new()?;
        let _dir_guard = CurrentDirGuard::set(temp_dir.path());
        let database_url = sqlite_url(&temp_dir.path().join("push.db"));
        let schema = temp_dir.path().join("schema.nautilus");
        let manifest = temp_dir.path().join("Cargo.toml");
        let manifest_content = "[workspace]\nmembers = []\n";
        std::fs::write(&manifest, manifest_content)?;
        std::fs::write(
            &schema,
            format!(
                "datasource db {{ provider = \"sqlite\" url = \"{database_url}\" }}\n\
                 model User {{ id Int @id }}"
            ),
        )?;
        for _ in 0..2 {
            super::run(
                Some(schema.to_string_lossy().into_owned()),
                None,
                false,
                &[],
                false,
            )
            .await?;
            assert!(!temp_dir.path().join("generated").exists());
            assert_eq!(std::fs::read_to_string(&manifest)?, manifest_content);
        }
        Ok(())
    }

    #[tokio::test]
    async fn maybe_run_post_generate_reports_generation_errors_when_enabled() {
        let _cwd_lock = lock_working_dir_async().await;
        let temp_dir = TempDir::new().expect("temp dir");
        let _dir_guard = CurrentDirGuard::set(temp_dir.path());
        let schema_path = temp_dir.path().join("schema.nautilus");
        let output_path = temp_dir.path().join("generated");

        std::fs::write(&output_path, "occupied").expect("failed to create occupied output path");
        std::fs::write(
            &schema_path,
            r#"datasource db {
  provider = "sqlite"
  url      = "sqlite:ignored.db"
}

model User {
  id Int @id @default(autoincrement())
}

generator client {
  provider  = "nautilus-client-rs"
  output    = "./generated"
  interface = "async"
}
"#,
        )
        .expect("failed to write schema");

        let err = maybe_run_post_generate(
            PostGenerateContext::AppliedChanges,
            Some(schema_path.to_string_lossy().to_string()),
            false,
            true,
        )
        .await
        .expect_err("generation should fail when output path is occupied by a file");

        assert_eq!(
            err.to_string(),
            "Database changes were applied successfully, but client generation failed"
        );
        let error_chain = format!("{err:#}");
        assert!(
            error_chain.contains("exists and is not a directory"),
            "unexpected error chain: {error_chain}"
        );
    }
}
