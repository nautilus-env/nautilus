//! pg_cron jobs: the jobs of the role the inspector connects with.

use sqlx::PgPool;
use sqlx::Row as _;

use super::postgres::{pg_query, read_column};
use crate::error::{MigrationError, Result};
use crate::jobs::LiveJob;
use crate::live::LiveSchema;

/// Whether the role may read `cron.job`.
const CAN_READ_JOBS_SQL: &str = "SELECT has_schema_privilege('cron', 'USAGE') \
     AND has_table_privilege('cron.job', 'SELECT')";

/// The role's jobs, the named ones by name and the others last; the
/// database only for a job that runs in another one.
const JOBS_SQL: &str = "SELECT jobid, jobname, schedule, command, active, \
            CASE WHEN database = current_database() THEN NULL ELSE database END AS database \
     FROM cron.job \
     WHERE username = current_user \
     ORDER BY jobname NULLS LAST, jobid";

/// Read the role's pg_cron jobs into [`LiveSchema::jobs`], when pg_cron is
/// installed and the role may read them.
pub(super) async fn load_jobs(pool: &PgPool, live: &mut LiveSchema) -> Result<()> {
    if !live.extensions.contains_key("pg_cron") {
        return Ok(());
    }
    let readable: bool = pg_query(CAN_READ_JOBS_SQL)
        .fetch_one(pool)
        .await
        .and_then(|row| row.try_get(0))
        .map_err(|e| {
            MigrationError::Database(format!("failed to check access to cron.job: {e}"))
        })?;
    if !readable {
        return Ok(());
    }
    let rows = pg_query(JOBS_SQL)
        .fetch_all(pool)
        .await
        .map_err(|e| MigrationError::Database(format!("failed to list pg_cron jobs: {e}")))?;
    for row in &rows {
        let context = || "pg_cron job".to_string();
        live.jobs.push(LiveJob {
            id: read_column(row, "jobid", context)?,
            name: read_column(row, "jobname", context)?,
            schedule: read_column(row, "schedule", context)?,
            command: read_column(row, "command", context)?,
            active: read_column(row, "active", context)?,
            database: read_column(row, "database", context)?,
        });
    }
    Ok(())
}
