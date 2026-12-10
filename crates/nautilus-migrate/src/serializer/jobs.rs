//! Rendering of `job` blocks for the role's pg_cron jobs.

use super::escape_schema_string;
use super::models::is_schema_identifier;
use crate::functions::normalize_body;
use crate::jobs::LiveJob;
use crate::live::LiveSchema;

/// A block for every named job that runs in the inspected database and that a
/// schema can declare, and a comment naming each one it cannot, with the
/// reason. Jobs of other databases belong to those databases' schemas.
pub(super) fn render_job_blocks(live: &LiveSchema) -> Vec<String> {
    let mut skipped = Vec::new();
    let mut blocks = Vec::new();
    for job in live.jobs.iter().filter(|job| job.database.is_none()) {
        match render_job_block(job) {
            Ok(block) => blocks.push(block),
            Err(reason) => skipped.push(format!(
                "// pg_cron job {} ({:?}) is not written: {reason}",
                job.id, job.schedule
            )),
        }
    }
    if !skipped.is_empty() {
        blocks.insert(0, skipped.join("\n"));
    }
    blocks
}

fn render_job_block(job: &LiveJob) -> Result<String, String> {
    let Some(name) = job.name.as_deref() else {
        return Err("it has no name".to_string());
    };
    if name.is_empty() {
        return Err("its name is empty".to_string());
    }
    if name.len() > 63 {
        return Err("its name is longer than 63 bytes".to_string());
    }
    if let Err(reason) = nautilus_schema::check_pg_cron_schedule(&job.schedule) {
        return Err(format!("its schedule is not one a schema takes: {reason}"));
    }
    let command = normalize_body(&job.command);
    if command.is_empty() {
        return Err("its command is empty".to_string());
    }

    let mut lines = vec![format!(
        "#[schedule(\"{}\")]",
        escape_schema_string(&job.schedule)
    )];
    if !job.active {
        lines.push("#[active(false)]".to_string());
    }
    let name = if is_schema_identifier(name) {
        name.to_string()
    } else {
        format!("\"{}\"", escape_schema_string(name))
    };
    lines.push(format!("job {name} {{"));
    lines.push(format!(
        "  {}",
        nautilus_schema::schema_string_literal(&command, "  ")
    ));
    lines.push("}".to_string());
    Ok(lines.join("\n"))
}
