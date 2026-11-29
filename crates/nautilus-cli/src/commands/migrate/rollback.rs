use anyhow::Context;

use crate::context::MigrateContext;
use crate::tui;

/// Execute `nautilus migrate rollback`.
pub async fn run(
    steps: usize,
    schema: Option<String>,
    database_url: Option<String>,
    migrations_dir: Option<String>,
) -> anyhow::Result<()> {
    tui::print_header("migrate rollback");

    let sp = tui::spinner("Loading schema and connecting…");
    let ctx = MigrateContext::build(schema, database_url, migrations_dir).await?;
    tui::spinner_ok(sp, "Connected");

    let all_names = ctx
        .store
        .list_migration_names()
        .context("Failed to list migration files")?;

    if all_names.is_empty() {
        tui::print_summary_ok("No migration files", "Nothing to roll back");
        return Ok(());
    }

    let migrations: Vec<_> = all_names
        .iter()
        .map(|name| ctx.store.load_migration(name))
        .collect::<Result<_, _>>()
        .context("Failed to load migration files")?;

    let mut session = ctx.lock().await?;
    let mut applied = Vec::new();
    for migration in migrations.iter().rev() {
        if session
            .is_applied(&migration.name)
            .await
            .context("Failed to query migration status")?
        {
            applied.push(migration);
        }
    }

    if applied.is_empty() {
        tui::print_summary_ok(
            "Nothing to roll back",
            "No migrations are currently applied",
        );
        return Ok(());
    }

    let mut rolled_back = 0usize;

    for migration in applied.into_iter().take(steps) {
        session
            .rollback_migration(migration)
            .await
            .with_context(|| format!("Failed to roll back migration {}", migration.name))?;
        println!("  ✔  Rolled back  {}", migration.name);
        rolled_back += 1;
    }

    println!();
    tui::print_summary_ok(&format!("{rolled_back} rolled back"), "Rollback complete");

    Ok(())
}
