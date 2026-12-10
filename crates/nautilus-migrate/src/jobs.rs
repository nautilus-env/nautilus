//! pg_cron jobs: what the database holds, and the statements that schedule,
//! change and unschedule a job.

use nautilus_schema::ir::{JobIr, SchemaIr};

use crate::error::{MigrationError, Result};
use crate::live::LiveSchema;

/// A pg_cron job of the role the inspector connected with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveJob {
    /// `cron.job.jobid`.
    pub id: i64,
    /// The name; `None` for a job scheduled without one, which Nautilus never
    /// touches.
    pub name: Option<String>,
    /// The schedule, as pg_cron stores it.
    pub schedule: String,
    /// The SQL command, as pg_cron stores it.
    pub command: String,
    /// Whether the job runs.
    pub active: bool,
    /// The database the job runs in, when it is not the inspected one. Such a
    /// job is never changed, and a declared job of its name stops `db push`
    /// ([`check_pg_cron_jobs`]).
    pub database: Option<String>,
}

impl LiveJob {
    /// The name of a job that runs in the inspected database.
    pub(crate) fn local_name(&self) -> Option<&str> {
        self.name.as_deref().filter(|_| self.database.is_none())
    }
}

/// Fails when a declared job has the name of one of the role's jobs that
/// runs in another database: pg_cron keeps one job per name and role, so
/// scheduling it here would change that one.
pub fn check_pg_cron_jobs(live: &LiveSchema, schema: &SchemaIr) -> Result<()> {
    for declared in &schema.jobs {
        if let Some(other) = live.jobs.iter().find(|job| {
            job.database.is_some() && job.name.as_deref() == Some(declared.name.as_str())
        }) {
            return Err(MigrationError::ValidationError(format!(
                "pg_cron job {:?} of this role runs in database {:?}: pg_cron keeps one job per \
                 name and role, and Nautilus schedules jobs in the database it connects to. \
                 Rename the job, or unschedule the other one",
                declared.name,
                other.database.as_deref().unwrap_or_default()
            )));
        }
    }
    Ok(())
}

fn string_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// The command as a dollar-quoted string, so it reads as it was written.
fn command_literal(command: &str) -> String {
    let tag = crate::functions::dollar_tag(command);
    format!("{tag}{command}{tag}")
}

/// `cron.schedule`, which creates the job or gives the one of that name the
/// schedule and the command, wrapped in `cron.alter_job` when `active` must
/// be set: `cron.schedule` keeps it.
fn schedule_sql(name: &str, schedule: &str, command: &str, active: Option<bool>) -> String {
    let schedule = format!(
        "cron.schedule({}, {}, {})",
        string_literal(name),
        string_literal(schedule),
        command_literal(command)
    );
    match active {
        Some(active) => format!("SELECT cron.alter_job({schedule}, active := {active})"),
        None => format!("SELECT {schedule}"),
    }
}

/// Schedules a declared job, paused when it says so.
pub(crate) fn create_job_sql(job: &JobIr) -> String {
    schedule_sql(
        &job.name,
        &job.schedule,
        &job.command,
        (!job.active).then_some(false),
    )
}

/// Takes a live job to the declared one of its name.
pub(crate) fn change_job_sql(from: &LiveJob, to: &JobIr) -> String {
    schedule_sql(
        &to.name,
        &to.schedule,
        &to.command,
        (from.active != to.active).then_some(to.active),
    )
}

/// Puts a dropped or changed live job back as it was; `current` is whether
/// the job runs now, `None` for a job that no longer exists.
pub(crate) fn restore_job_sql(job: &LiveJob, current: Option<bool>) -> String {
    let active = match current {
        Some(current) => (current != job.active).then_some(job.active),
        None => (!job.active).then_some(false),
    };
    schedule_sql(
        job.name.as_deref().unwrap_or_default(),
        &job.schedule,
        &job.command,
        active,
    )
}

/// `cron.unschedule` by name.
pub(crate) fn unschedule_sql(name: &str) -> String {
    format!("SELECT cron.unschedule({})", string_literal(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(active: bool) -> JobIr {
        JobIr {
            name: "nightly".to_string(),
            schedule: "0 3 * * *".to_string(),
            command: "DELETE FROM sessions WHERE note = 'old'".to_string(),
            active,
            span: nautilus_schema::Span::new(0, 0),
        }
    }

    #[test]
    fn a_job_is_scheduled_and_paused_in_one_statement() {
        assert_eq!(
            create_job_sql(&job(true)),
            "SELECT cron.schedule('nightly', '0 3 * * *', $nautilus$DELETE FROM sessions WHERE note = 'old'$nautilus$)"
        );
        assert_eq!(
            create_job_sql(&job(false)),
            "SELECT cron.alter_job(cron.schedule('nightly', '0 3 * * *', $nautilus$DELETE FROM sessions WHERE note = 'old'$nautilus$), active := false)"
        );
        assert_eq!(unschedule_sql("it's"), "SELECT cron.unschedule('it''s')");
    }
}
