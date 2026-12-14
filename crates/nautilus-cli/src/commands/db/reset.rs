use std::time::Instant;

use anyhow::{Context, bail};
use nautilus_migrate::{
    DdlGenerator, DiffApplier, SchemaDiff, check_mysql_key_widths, check_pg_cron_jobs,
};

use crate::context::DbContext;
use crate::context::report::apply_changes;
use crate::tui;

/// Execute `nautilus db reset` — drop tables then re-push the schema.
///
/// With `--only-data` the tables are kept and only their rows are deleted
/// (TRUNCATE / DELETE). Requires `--force` (or interactive confirmation)
/// because all data will be lost.
pub async fn run(
    schema_arg: Option<String>,
    db_url_arg: Option<String>,
    force: bool,
    allow_remote: bool,
    only_data: bool,
) -> anyhow::Result<()> {
    tui::print_header("db reset");

    let ctx = DbContext::build_for_destructive(schema_arg, db_url_arg, allow_remote).await?;

    if only_data {
        return run_truncate(ctx, force).await;
    }

    if !force {
        tui::print_warning_box(
            "This will DROP ALL TABLES except @@external and @@ignore models, then re-apply the schema. ALL DATA IN THE DROPPED TABLES WILL BE LOST.",
        );
        if !tui::confirm_destructive() {
            println!();
            tui::print_summary_err("Aborted", "No changes were applied");
            bail!("Aborted by user");
        }
    } else {
        tui::print_warning("--force passed — skipping confirmation");
    }

    let generator = DdlGenerator::new(ctx.provider);

    tui::print_section("Dropping tables");
    let start = Instant::now();

    // Inspect the live DB so we drop every table that actually exists,
    // including those that have already been removed from the schema file.
    let live_before = ctx.inspector().inspect_for_reset(&ctx.schema_ir).await?;

    check_mysql_key_widths(&live_before, &ctx.schema_ir, true)?;
    check_pg_cron_jobs(&live_before, &ctx.schema_ir)?;
    let drop_stmts = generator.generate_drop_live_tables(&live_before);

    let table_count = live_before.tables.len();
    let sp = tui::spinner("Dropping tables…");
    ctx.conn
        .execute_in_transaction(&drop_stmts)
        .await
        .context("Failed to drop tables")?;
    tui::spinner_ok(
        sp,
        &format!(
            "{} table{} dropped",
            table_count,
            if table_count == 1 { "" } else { "s" },
        ),
    );

    tui::print_section("Applying schema");

    let live = ctx
        .inspector()
        .inspect()
        .await
        .context("Failed to inspect live schema after drop")?;

    let raw_changes = SchemaDiff::compute(&live, &ctx.schema_ir, ctx.provider);

    let classified: Vec<_> = raw_changes
        .into_iter()
        .map(|c| {
            let r = c.risk();
            (c, r)
        })
        .collect();

    let applier = DiffApplier::new(ctx.provider, &generator, &ctx.schema_ir, &live);

    let result = apply_changes(&classified, &applier, &live, ctx.provider, async |plan| {
        ctx.conn.apply_plan(plan).await
    })
    .await?;

    let elapsed = start.elapsed();
    let (ok, failed) = (result.applied, result.failed);

    if failed == 0 {
        tui::print_summary_ok(
            "Reset complete",
            &format!("{ok} applied  {:.0}ms", elapsed.as_secs_f64() * 1000.0),
        );
    } else {
        tui::print_summary_err(
            if result.partial {
                "Reset stopped with the schema part-way"
            } else {
                "Reset completed with errors"
            },
            &format!(
                "{ok} applied, {failed} not applied  {:.0}ms",
                elapsed.as_secs_f64() * 1000.0,
            ),
        );
        if result.partial {
            bail!(
                "{failed} change(s) not applied during re-push; {ok} already committed and not rolled back"
            );
        }
        bail!("{failed} change(s) not applied during re-push");
    }

    Ok(())
}

/// Delete rows from the same tables as a full reset without touching the schema.
async fn run_truncate(ctx: DbContext, force: bool) -> anyhow::Result<()> {
    if !force {
        tui::print_warning_box(
            "This will DELETE ALL ROWS from every table except @@external and @@ignore models. The schema will be kept intact.",
        );
        if !tui::confirm_destructive() {
            println!();
            tui::print_summary_err("Aborted", "No changes were applied");
            bail!("Aborted by user");
        }
    } else {
        tui::print_warning("--force passed — skipping confirmation");
    }

    let generator = DdlGenerator::new(ctx.provider);

    tui::print_section("Truncating tables");
    let start = Instant::now();

    let live = ctx.inspector().inspect_for_reset(&ctx.schema_ir).await?;

    let stmts = generator.generate_truncate_live_tables(&live);

    let table_count = live.tables.len();

    if table_count == 0 {
        tui::print_summary_ok("Nothing to truncate", "No tables found in the database");
        return Ok(());
    }

    let sp = tui::spinner("Deleting all rows…");
    ctx.conn
        .execute_in_transaction(&stmts)
        .await
        .context("Failed to truncate tables")?;
    tui::spinner_ok(
        sp,
        &format!(
            "{} table{} truncated",
            table_count,
            if table_count == 1 { "" } else { "s" },
        ),
    );

    let elapsed = start.elapsed();
    tui::print_summary_ok(
        "Reset complete",
        &format!("data cleared  {:.0}ms", elapsed.as_secs_f64() * 1000.0),
    );

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::run;
    use crate::test_support::sqlite_url;
    use sqlx::query_scalar;
    use sqlx::sqlite::SqliteConnectOptions;
    use std::str::FromStr;
    use tempfile::TempDir;

    #[tokio::test]
    async fn reset_only_data_truncates_live_tables_not_just_schema_models() {
        reset_and_verify(true).await;
    }

    #[tokio::test]
    async fn reset_only_data_works_without_sqlite_sequence() {
        reset_and_verify(false).await;
    }

    #[tokio::test]
    async fn reset_and_drop_preserve_unmanaged_tables() -> anyhow::Result<()> {
        let dir = TempDir::new()?;
        let url = sqlite_url(&dir.path().join("protected.db"));
        let path = dir.path().join("schema.nautilus");
        std::fs::write(
            &path,
            format!(
                r#"datasource db {{
  provider = "sqlite"
  url      = "{url}"
}}
model Legacy {{
  id Int @id
  @@map("LEGACY")
  @@external
}}
model Archive {{
  id Int @id
  @@map("archive")
  @@ignore
}}
model Profile {{
  id Int @id
  owner Legacy @relation(fields: [id], references: [id])
  @@map("profiles")
}}
"#
            ),
        )?;
        let schema = Some(path.to_string_lossy().into_owned());
        let pool = sqlx::SqlitePool::connect_with(
            SqliteConnectOptions::from_str(&url)?.create_if_missing(true),
        )
        .await?;
        sqlx::raw_sql(
            "CREATE TABLE legacy (id INTEGER PRIMARY KEY);
             CREATE TABLE archive (id INTEGER PRIMARY KEY);
             CREATE TABLE profiles (id INTEGER PRIMARY KEY REFERENCES legacy(id));
             INSERT INTO legacy VALUES (1);
             INSERT INTO archive VALUES (2);",
        )
        .execute(&pool)
        .await?;
        for only_data in [true, false] {
            sqlx::query("INSERT INTO profiles VALUES (1)")
                .execute(&pool)
                .await?;
            run(schema.clone(), Some(url.clone()), true, false, only_data).await?;
            let count: i64 = query_scalar("SELECT COUNT(*) FROM profiles")
                .fetch_one(&pool)
                .await?;
            assert_eq!(count, 0);
        }
        super::super::drop::run(schema.clone(), Some(url.clone()), true, false).await?;
        let ids: (i64, i64) = sqlx::query_as("SELECT legacy.id, archive.id FROM legacy, archive")
            .fetch_one(&pool)
            .await?;
        assert_eq!(ids, (1, 2));
        let count: i64 = query_scalar("SELECT COUNT(*) FROM sqlite_schema WHERE name = 'profiles'")
            .fetch_one(&pool)
            .await?;
        assert_eq!(count, 0);

        sqlx::raw_sql(
            "CREATE TABLE profiles (id INTEGER PRIMARY KEY);
             INSERT INTO profiles VALUES (1);
             ALTER TABLE archive ADD COLUMN parent INTEGER REFERENCES profiles(id) ON DELETE CASCADE;
             UPDATE archive SET parent = 1;"
        ).execute(&pool).await?;
        let error = run(schema, Some(url), true, false, true).await.unwrap_err();
        assert!(error.to_string().contains("archive"), "{error}");
        let parent: i64 = query_scalar("SELECT parent FROM archive")
            .fetch_one(&pool)
            .await?;
        assert_eq!(parent, 1);
        Ok(())
    }

    async fn reset_and_verify(has_sequence: bool) {
        let temp_dir = TempDir::new().expect("temp dir");
        let db_path = temp_dir.path().join("reset.db");
        let schema_path = temp_dir.path().join("schema.nautilus");
        let database_url = sqlite_url(&db_path);

        let schema = format!(
            r#"datasource db {{
  provider = "sqlite"
  url      = "{database_url}"
}}

model User {{
  id Int @id
}}
"#
        );
        std::fs::write(&schema_path, schema).expect("failed to write schema");

        let pool = sqlx::SqlitePool::connect_with(
            SqliteConnectOptions::from_str(&database_url)
                .expect("valid sqlite url")
                .create_if_missing(true),
        )
        .await
        .expect("failed to connect to sqlite db");

        let sequence = if has_sequence { " AUTOINCREMENT" } else { "" };
        let seed = format!(
            r#"CREATE TABLE "user" (
  id INTEGER PRIMARY KEY{sequence},
  name TEXT DEFAULT 'AUTOINCREMENT'
);
CREATE TABLE "legacy" (
  id INTEGER PRIMARY KEY{sequence},
  note TEXT
);
INSERT INTO "user"(name) VALUES ('alice');
INSERT INTO "legacy"(note) VALUES ('leftover');
"#,
        );
        sqlx::raw_sql(sqlx::AssertSqlSafe(seed))
            .execute(&pool)
            .await
            .expect("failed to seed live tables");

        run(
            Some(schema_path.to_string_lossy().to_string()),
            Some(database_url.clone()),
            true,
            false,
            true,
        )
        .await
        .expect("reset --only-data should succeed");

        let user_count: i64 = query_scalar(r#"SELECT COUNT(*) FROM "user""#)
            .fetch_one(&pool)
            .await
            .expect("failed to count user rows");
        let legacy_count: i64 = query_scalar(r#"SELECT COUNT(*) FROM "legacy""#)
            .fetch_one(&pool)
            .await
            .expect("failed to count legacy rows");

        assert_eq!(user_count, 0);
        assert_eq!(legacy_count, 0);
        if has_sequence {
            let next_id: i64 =
                query_scalar(r#"INSERT INTO "user" (id, name) VALUES (NULL, 'new') RETURNING id"#)
                    .fetch_one(&pool)
                    .await
                    .expect("failed to insert after reset");
            assert_eq!(next_id, 1);
        }
    }
}
