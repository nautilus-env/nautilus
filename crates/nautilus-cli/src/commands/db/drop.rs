use anyhow::{Context, bail};
use nautilus_migrate::{ApplyPlan, DdlGenerator};

use crate::context::DbContext;
use crate::tui;

/// Execute `nautilus db drop` without recreating the dropped tables.
pub async fn run(
    schema_arg: Option<String>,
    db_url_arg: Option<String>,
    force: bool,
    allow_remote: bool,
) -> anyhow::Result<()> {
    tui::print_header("db drop");

    let ctx = DbContext::build_for_drop(schema_arg, db_url_arg, allow_remote).await?;

    if !force {
        tui::print_warning_box(
            "This will DROP ALL TABLES except @@external and @@ignore models. ALL DATA IN THE DROPPED TABLES WILL BE LOST.",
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

    let mut session = ctx
        .conn
        .lock()
        .await
        .context("Failed to acquire migration lock")?;
    let live = ctx.inspector().inspect_for_reset(&ctx.schema_ir).await?;

    let drop_stmts = generator.generate_database_drop(&live);
    let plan = ApplyPlan::from_sql(ctx.provider, &drop_stmts);
    let table_count = live.tables.len();

    let sp = tui::spinner("Dropping tables…");
    if let Some(failure) = session.apply_plan(&plan).await.failure {
        bail!("Failed to drop tables: {}", failure.message);
    }
    tui::spinner_ok(sp, "Migration history cleared");

    let noun = if table_count == 1 { "table" } else { "tables" };
    tui::print_summary_ok(
        "Drop complete",
        &format!("{table_count} application {noun} removed"),
    );

    Ok(())
}
