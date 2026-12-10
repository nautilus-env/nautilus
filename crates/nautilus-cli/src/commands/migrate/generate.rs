use anyhow::{Context, ensure};
use nautilus_migrate::{
    Change, EnumLabelRename, LiveSchema, Migration, MigrationFileStore, MigrationSession,
    RenameDestination, SchemaDiff, check_mysql_key_widths, check_pg_cron_jobs,
    validate_enum_label_renames,
};

use crate::context::MigrateContext;
use crate::context::database::{detect_provider, resolve_db_url};
use crate::context::enum_labels::diff_renaming_enum_labels;
use crate::context::environment::CommandEnv;
use crate::tui;

/// Execute `nautilus migrate generate`.
pub async fn run(
    label: Option<String>,
    baseline: bool,
    schema: Option<String>,
    database_url: Option<String>,
    migrations_dir: Option<String>,
    rename_enum_labels: &[EnumLabelRename],
) -> anyhow::Result<()> {
    tui::print_header("migrate generate");

    let (schema, store, provider, live, changes) = if baseline {
        let env = CommandEnv::from_process();
        let (schema, store) = MigrateContext::load_files(schema, migrations_dir, &env)?;
        ensure_first_migration(&store)?;
        let provider = match (database_url, &schema.datasource) {
            (None, Some(ds)) => ds
                .provider
                .parse::<nautilus_schema::ir::DatabaseProvider>()?
                .into(),
            (url, _) => detect_provider(&resolve_db_url(url, &schema, &env)?)?,
        };
        let live = LiveSchema::default();
        let changes = SchemaDiff::compute(&live, &schema, provider);
        (schema, store, provider, live, changes)
    } else {
        let sp = tui::spinner("Loading schema and connecting…");
        let ctx = MigrateContext::build(schema, database_url, migrations_dir, true).await?;
        tui::spinner_ok(sp, "Connected");
        validate_enum_label_renames(rename_enum_labels, &ctx.schema_ir)?;

        let mut session = ctx.lock().await?;
        ensure_nothing_pending(&mut session, &ctx.store).await?;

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

        let (live, changes) = diff_renaming_enum_labels(
            &mut session,
            &live,
            &ctx.schema_ir,
            ctx.provider,
            rename_enum_labels,
            RenameDestination::MigrationFile,
        )
        .await?;
        drop(session);
        (ctx.schema_ir, ctx.store, ctx.provider, live, changes)
    };

    if changes.is_empty() {
        tui::print_summary_ok(
            "No changes detected",
            if baseline {
                "The schema declares no objects to create"
            } else {
                "Database is already in sync with the schema — nothing to generate"
            },
        );
        return Ok(());
    }

    for change in &changes {
        if let Change::AddedColumn { table, field } = change
            && field.is_required
            && field.default_value.is_none()
            && field.computed.is_none()
        {
            tui::print_warning(&format!(
                "Column {}.{} is NOT NULL without a default; applying this migration may fail if the table contains rows",
                table, field.db_name,
            ));
        }
    }

    let now = time::OffsetDateTime::now_utc();
    let timestamp = format!(
        "{:04}{:02}{:02}{:02}{:02}{:02}",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second()
    );
    let label_part = sanitize_migration_label(label.as_deref().or(baseline.then_some("baseline")));
    let migration_name = format!("{timestamp}_{label_part}");

    let sp = tui::spinner("Generating migration…");
    let migration = Migration::from_diff(migration_name, &changes, &schema, &live, provider)
        .context("Failed to generate migration")?;
    tui::spinner_ok(
        sp,
        &format!(
            "Migration prepared  ({} up, {} down)",
            migration.up_sql.len(),
            migration.down_sql.len()
        ),
    );

    let migration_name = &migration.name;
    if baseline {
        write_baseline(&store, &migration).context("Failed to write baseline files")?;
    } else {
        store
            .write_migration(migration_name, &migration.up_sql, &migration.down_sql)
            .context("Failed to write migration files")?;
    }

    let dir = store.dir().display();
    println!();
    println!("  Wrote:");
    println!("    {dir}/{migration_name}/up.sql");
    println!("    {dir}/{migration_name}/down.sql");
    println!();
    let next_step = if baseline {
        format!(
            "On an existing database that matches the baseline, run `nautilus migrate resolve --applied {migration_name}`"
        )
    } else {
        "Run `nautilus migrate apply` to apply it".to_string()
    };
    tui::print_summary_ok("Migration generated", &next_step);

    Ok(())
}

/// Refuse to diff while migration files wait to be applied: the database
/// lacks their changes, so a new migration would repeat them.
async fn ensure_nothing_pending(
    session: &mut MigrationSession<'_>,
    store: &MigrationFileStore,
) -> anyhow::Result<()> {
    let mut pending = Vec::new();
    for name in store
        .list_migration_names()
        .context("Failed to list migration files")?
    {
        if !session
            .is_applied(&name)
            .await
            .context("Failed to query migration status")?
        {
            pending.push(name);
        }
    }
    ensure!(
        pending.is_empty(),
        "Pending migrations: [{}]. A new migration is computed against the database, which does not have their changes yet. Run `nautilus migrate apply` first, then generate again.",
        pending.join(", "),
    );
    Ok(())
}

fn ensure_first_migration(store: &MigrationFileStore) -> anyhow::Result<()> {
    ensure!(
        store.list_migration_names()?.is_empty(),
        "A baseline must be the first migration in {}",
        store.dir().display()
    );
    Ok(())
}

fn write_baseline(store: &MigrationFileStore, migration: &Migration) -> anyhow::Result<()> {
    store.ensure_dir()?;
    let destination = store.dir().canonicalize()?;
    let staging = tempfile::tempdir_in(destination.parent().unwrap_or(&destination))?;
    let staging_store = MigrationFileStore::new(staging.path());
    let name = &migration.name;
    staging_store.write_migration(name, &migration.up_sql, &migration.down_sql)?;
    ensure_first_migration(store)?;
    std::fs::rename(staging.path().join(name), destination.join(name))?;
    Ok(())
}

fn sanitize_migration_label(label: Option<&str>) -> String {
    let raw = label.unwrap_or("auto");
    let mut sanitized = String::new();
    let mut last_was_separator = false;

    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            sanitized.push(ch.to_ascii_lowercase());
            last_was_separator = false;
        } else if !last_was_separator {
            sanitized.push('_');
            last_was_separator = true;
        }
    }

    let trimmed = sanitized.trim_matches('_');
    if trimmed.is_empty() {
        "auto".to_string()
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::{run, sanitize_migration_label};
    use crate::commands::migrate::apply;

    #[test]
    fn sanitize_migration_label_normalizes_for_portable_directory_names() {
        assert_eq!(sanitize_migration_label(Some("Add Users")), "add_users");
        assert_eq!(
            sanitize_migration_label(Some(r"..\weird/name:*? migration")),
            "weird_name_migration"
        );
        assert_eq!(sanitize_migration_label(Some("___")), "auto");
        assert_eq!(sanitize_migration_label(None), "auto");
    }

    #[tokio::test]
    async fn generate_renames_a_label_in_every_column_of_its_enum() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let schema_path = dir.path().join("schema.nautilus");
        let db_url = format!(
            "{}?mode=rwc",
            crate::test_support::sqlite_url(&dir.path().join("database.db"))
        );
        let schema = || Some(schema_path.to_string_lossy().into_owned());
        let url = || Some(db_url.replacen("sqlite:", "sqlite://", 1));
        let write_schema = |label: &str| {
            std::fs::write(
                &schema_path,
                format!(
                    r#"datasource db {{ provider = "sqlite" url = env("NAUTILUS_R161_URL") }}
enum Status {{
  ACTIVE @map("{label}")
  DONE
}}
model T {{
  id   Int      @id
  s    Status   @default(ACTIVE)
  tags Status[] @store(json)
}}
"#
                ),
            )
        };
        let store = nautilus_migrate::MigrationFileStore::new(dir.path().join("migrations"));

        write_schema("active")?;
        run(Some("first".into()), false, schema(), url(), None, &[]).await?;
        apply::run(schema(), url(), None).await?;

        write_schema("is_active")?;
        let renames = ["Status.active=is_active"
            .parse()
            .map_err(anyhow::Error::msg)?];
        run(
            Some("relabel".into()),
            false,
            schema(),
            url(),
            None,
            &renames,
        )
        .await?;
        let name = store.list_migration_names()?.remove(1);
        let up = store.load_migration(&name)?.up_sql.join(
            "
",
        );
        assert!(
            up.contains(r#"UPDATE "T" SET "s" = CASE "s" WHEN 'active' THEN 'is_active' END"#),
            "{up}"
        );
        assert!(up.contains(r#"UPDATE "T" SET "tags" = "#), "{up}");
        apply::run(schema(), url(), None).await?;
        Ok(())
    }

    #[tokio::test]
    async fn generate_refuses_while_a_migration_is_pending() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let schema_path = dir.path().join("schema.nautilus");
        let db_path = dir.path().join("database.db");
        let db_url = format!("{}?mode=rwc", crate::test_support::sqlite_url(&db_path));
        let schema = || Some(schema_path.to_string_lossy().into_owned());
        let url = || Some(db_url.replacen("sqlite:", "sqlite://", 1));
        let write_schema = |fields: &str| {
            std::fs::write(
                &schema_path,
                format!(
                    r#"datasource db {{ provider = "sqlite" url = env("NAUTILUS_R149_URL") }}
model Note {{ id Int @id {fields} }}
"#
                ),
            )
        };
        let store = nautilus_migrate::MigrationFileStore::new(dir.path().join("migrations"));

        write_schema("")?;
        run(Some("first".into()), false, schema(), url(), None, &[]).await?;
        let first = store.list_migration_names()?.remove(0);

        write_schema("tag String?")?;
        let error = run(Some("second".into()), false, schema(), url(), None, &[])
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains(&format!("Pending migrations: [{first}]")),
            "{error}"
        );
        assert_eq!(store.list_migration_names()?, [first]);

        apply::run(schema(), url(), None).await?;
        run(Some("second".into()), false, schema(), url(), None, &[]).await?;
        apply::run(schema(), url(), None).await?;

        let pool = sqlx::SqlitePool::connect(&db_url).await?;
        sqlx::query("INSERT INTO Note (id, tag) VALUES (1, 'kept')")
            .execute(&pool)
            .await?;
        Ok(())
    }
}
