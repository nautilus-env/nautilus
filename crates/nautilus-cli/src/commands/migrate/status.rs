use anyhow::Context;
use console::style;

use crate::context::MigrateContext;
use crate::tui;

/// Execute `nautilus migrate status`.
pub async fn run(
    schema: Option<String>,
    database_url: Option<String>,
    migrations_dir: Option<String>,
) -> anyhow::Result<()> {
    tui::print_header("migrate status");

    let sp = tui::spinner("Loading schema and connecting…");
    let ctx = MigrateContext::build(schema, database_url, migrations_dir, false).await?;
    tui::spinner_ok(sp, "Connected");

    let mut session = ctx.lock().await?;
    let migrations = session
        .load_migrations(&ctx.store)
        .await
        .context("Failed to load migration files")?;
    let drift = session
        .migration_drift(&migrations)
        .await
        .context("Failed to compare applied migrations with their files")?;

    if migrations.is_empty() && drift.is_empty() {
        tui::print_summary_ok(
            "No migration files found",
            &format!(
                "Run `nautilus migrate generate` to create one in {}",
                ctx.store.dir().display()
            ),
        );
        return Ok(());
    }

    println!();
    println!(
        "  {:<50}  {}",
        style("Migration").bold(),
        style("Status").bold()
    );
    println!("  {}", "─".repeat(60));

    let mut pending_count = 0usize;
    let mut applied_count = drift.missing.len();

    for migration in &migrations {
        let name = &migration.name;
        let is_applied = session
            .is_applied(name)
            .await
            .context("Failed to query migration status")?;
        if is_applied && drift.modified.contains(name) {
            println!(
                "  {:<50}  {}",
                name,
                style("Applied, file changed since").red()
            );
            applied_count += 1;
        } else if is_applied {
            println!("  {:<50}  {}", name, style("Applied").green(),);
            applied_count += 1;
        } else {
            println!("  {:<50}  {}", name, style("Pending").yellow(),);
            pending_count += 1;
        }
    }

    for name in &drift.missing {
        println!("  {:<50}  {}", name, style("Applied, file missing").red());
    }

    println!();
    tui::print_summary_ok(
        &format!("{applied_count} applied, {pending_count} pending"),
        if !drift.is_empty() {
            "Migration drift detected. Restore the original files or reconcile the migration history."
        } else if pending_count == 0 {
            "Database is up to date"
        } else {
            "Run `nautilus migrate apply` to apply pending migrations"
        },
    );

    Ok(())
}
