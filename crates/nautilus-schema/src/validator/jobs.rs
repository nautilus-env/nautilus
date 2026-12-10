//! `job` blocks: pg_cron jobs, and the schedule syntax pg_cron reads.

use std::collections::{HashMap, HashSet};

use super::SchemaValidator;
use crate::ast::*;
use crate::error::SchemaError;
use crate::ir::{DatabaseProvider, JobIr};
use crate::span::Span;

/// The `@` macros pg_cron reads in place of the five fields.
pub(crate) const SCHEDULE_MACROS: [&str; 9] = [
    "yearly", "annually", "monthly", "weekly", "daily", "midnight", "hourly", "reboot", "restart",
];

const MONTHS: [&str; 12] = [
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];
const DAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

/// One of the five fields of a cron schedule.
struct CronField {
    what: &'static str,
    low: u32,
    high: u32,
    names: &'static [&'static str],
    /// Whether `$`, the last day of the month, may stand for the field.
    last_day: bool,
}

const FIELDS: [CronField; 5] = [
    CronField {
        what: "minute",
        low: 0,
        high: 59,
        names: &[],
        last_day: false,
    },
    CronField {
        what: "hour",
        low: 0,
        high: 23,
        names: &[],
        last_day: false,
    },
    CronField {
        what: "day of the month",
        low: 1,
        high: 31,
        names: &[],
        last_day: true,
    },
    CronField {
        what: "month",
        low: 1,
        high: 12,
        names: &MONTHS,
        last_day: false,
    },
    CronField {
        what: "day of the week",
        low: 0,
        high: 7,
        names: &DAYS,
        last_day: false,
    },
];

/// Checks a `#[schedule(...)]` the way pg_cron 1.6 reads it: five cron
/// fields, `N seconds` (1 to 59) or an `@` macro. It also rejects what
/// pg_cron accepts without meaning it: text after the fifth field or after a
/// macro, and a range that runs backwards, which matches nothing. The error
/// says what is wrong.
///
/// ```
/// use nautilus_schema::check_pg_cron_schedule;
///
/// assert!(check_pg_cron_schedule("*/5 * * * *").is_ok());
/// assert!(check_pg_cron_schedule("30 seconds").is_ok());
/// assert!(check_pg_cron_schedule("61 * * * *").is_err());
/// ```
pub fn check_pg_cron_schedule(schedule: &str) -> Result<(), String> {
    let trimmed = schedule.trim_matches([' ', '\t']);
    if trimmed.is_empty() {
        return Err(
            "it is empty: write five fields (minute hour day-of-month month \
                    day-of-week), e.g. \"0 3 * * *\", or \"30 seconds\""
                .to_string(),
        );
    }
    if let Some(name) = trimmed.strip_prefix('@') {
        return match name.split_once([' ', '\t']) {
            Some((name, _)) if SCHEDULE_MACROS.contains(&name) => {
                Err(format!("nothing may follow @{name}"))
            }
            None if SCHEDULE_MACROS.contains(&name) => Ok(()),
            _ => Err(format!(
                "@{name} is not a macro pg_cron knows; it knows {}",
                SCHEDULE_MACROS
                    .iter()
                    .map(|name| format!("@{name}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        };
    }
    if trimmed.to_ascii_lowercase().contains("second") {
        return check_seconds(schedule);
    }

    let fields: Vec<&str> = trimmed
        .split([' ', '\t'])
        .filter(|field| !field.is_empty())
        .collect();
    if fields.len() != 5 {
        return Err(format!(
            "it has {} field{}; a schedule has five (minute hour day-of-month month \
             day-of-week), e.g. \"0 3 * * *\"",
            fields.len(),
            if fields.len() == 1 { "" } else { "s" }
        ));
    }
    for (text, field) in fields.iter().zip(&FIELDS) {
        check_field(text, field)?;
    }
    Ok(())
}

/// `N seconds` or `N second`, case aside, with `N` from 1 to 59. pg_cron
/// allows whitespace after `seconds` but not after `second`.
fn check_seconds(schedule: &str) -> Result<(), String> {
    let usage = || "an interval schedule is written \"N seconds\", with N from 1 to 59".to_string();
    let lower = schedule.to_ascii_lowercase();
    let rest = lower.trim_start();
    let rest = rest.strip_prefix('+').unwrap_or(rest);
    let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    if digits == 0 {
        return Err(usage());
    }
    let value: Option<u32> = rest[..digits].parse().ok();
    let unit = rest[digits..].trim_start();
    let well_formed = unit == "second"
        || unit
            .strip_prefix("seconds")
            .is_some_and(|tail| tail.trim().is_empty());
    if !well_formed {
        return Err(usage());
    }
    match value {
        Some(1..=59) => Ok(()),
        _ => Err(
            "an interval schedule takes 1 to 59 seconds; for a minute or more use the cron \
             fields, e.g. \"*/5 * * * *\""
                .to_string(),
        ),
    }
}

fn check_field(text: &str, field: &CronField) -> Result<(), String> {
    if text == "$" && field.last_day {
        return Ok(());
    }
    if text.contains('$') {
        return Err(
            "$ (the last day of the month) stands alone in the day-of-month field".to_string(),
        );
    }
    for element in text.split(',') {
        if element.is_empty() {
            return Err(format!(
                "the {} field {text:?} has an empty entry in its list",
                field.what
            ));
        }
        check_element(element, field)?;
    }
    Ok(())
}

fn check_element(element: &str, field: &CronField) -> Result<(), String> {
    let (base, step) = match element.split_once('/') {
        Some((base, step)) => (base, Some(step)),
        None => (element, None),
    };
    if let Some(step) = step {
        let parsed: Option<u32> = step
            .chars()
            .all(|c| c.is_ascii_digit())
            .then(|| step.parse().ok())
            .flatten();
        match parsed {
            Some(value) if value >= 1 && value <= field.high => {}
            _ => {
                return Err(format!(
                    "the step in {element:?} must be a number from 1 to {} for the {}",
                    field.high, field.what
                ));
            }
        }
    }
    if base == "*" {
        return Ok(());
    }
    match base.split_once('-') {
        Some((from, to)) => {
            let from = field_value(from, field)?;
            let to = field_value(to, field)?;
            if from > to {
                return Err(format!(
                    "the range {base:?} runs backwards, so it matches no {}: write the smaller \
                     value first",
                    field.what
                ));
            }
            Ok(())
        }
        None if step.is_some() => Err(format!(
            "a step needs * or a range before it: write \"*/{0}\" or \"{base}-{1}/{0}\", not \
             {element:?}",
            step.unwrap_or_default(),
            field.high
        )),
        None => field_value(base, field).map(|_| ()),
    }
}

fn field_value(text: &str, field: &CronField) -> Result<u32, String> {
    if !text.is_empty() && text.chars().all(|c| c.is_ascii_digit()) {
        return match text.parse::<u32>() {
            Ok(value) if (field.low..=field.high).contains(&value) => Ok(value),
            _ => Err(format!(
                "{text} is out of range for the {} ({}-{})",
                field.what, field.low, field.high
            )),
        };
    }
    let lower = text.to_ascii_lowercase();
    if let Some(index) = field.names.iter().position(|name| *name == lower) {
        return Ok(field.low + index as u32);
    }
    Err(if field.names.is_empty() {
        format!("{text:?} is not a number for the {}", field.what)
    } else {
        format!(
            "{text:?} is not a number or a name for the {} ({})",
            field.what,
            field.names.join(", ")
        )
    })
}

impl SchemaValidator<'_> {
    /// Validate the `job` blocks and `manage_jobs`: PostgreSQL with `pg_cron`
    /// among the datasource's extensions, a unique name PostgreSQL can store,
    /// a schedule pg_cron reads and a command.
    pub(super) fn validate_jobs(&mut self) {
        let jobs: Vec<JobDecl> = self.schema.jobs().cloned().collect();
        let datasource = self.schema.datasource();
        let manage_jobs = datasource.and_then(|ds| {
            ds.find_field("manage_jobs")
                .filter(|field| matches!(field.value, Expr::Literal(Literal::Boolean(true, _))))
        });
        if jobs.is_empty() && manage_jobs.is_none() {
            return;
        }
        let provider = datasource
            .and_then(|ds| ds.provider())
            .and_then(|p| p.parse::<DatabaseProvider>().ok());
        if let Some(provider) = provider
            && provider != DatabaseProvider::Postgres
        {
            for job in &jobs {
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "Job '{}' is not supported by provider '{}' (supported by: PostgreSQL \
                         with pg_cron)",
                        job.name.name,
                        provider.as_str()
                    ),
                    job.name.span,
                ));
            }
            return;
        }

        let has_pg_cron = datasource.is_some_and(|ds| {
            Self::datasource_extensions_value(ds)
                .iter()
                .any(|extension| extension.name == "pg_cron")
        });
        if datasource.is_some() && !has_pg_cron {
            if let Some(field) = manage_jobs {
                self.errors.push_back(SchemaError::Validation(
                    "Datasource 'manage_jobs' needs pg_cron among the datasource's extensions"
                        .to_string(),
                    field.span,
                ));
            }
            for job in &jobs {
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "Job '{}' needs pg_cron: add it to the datasource's extensions \
                         (extensions = [pg_cron])",
                        job.name.name
                    ),
                    job.name.span,
                ));
            }
        }

        let mut names: HashMap<&str, Span> = HashMap::new();
        for job in &jobs {
            self.validate_job(job);
            if job.name.name.is_empty() {
                continue;
            }
            if let Some(first) = names.get(job.name.name.as_str()) {
                self.errors.push_back(SchemaError::DuplicateDeclaration(
                    format!(
                        "Job '{}' is declared twice: pg_cron tells a role's jobs apart by name",
                        job.name.name
                    ),
                    job.name.span,
                    *first,
                ));
            } else {
                names.insert(job.name.name.as_str(), job.name.span);
            }
        }
    }

    fn validate_job(&mut self, job: &JobDecl) {
        let name = &job.name.name;
        if name.is_empty() {
            self.errors.push_back(SchemaError::Validation(
                "A job name must not be empty".to_string(),
                job.name.span,
            ));
        } else if name.len() > 63 {
            self.errors.push_back(SchemaError::Validation(
                format!("Job name {name:?} exceeds the 63-byte identifier limit"),
                job.name.span,
            ));
        }

        let mut seen: HashSet<&'static str> = HashSet::new();
        for attribute in &job.attributes {
            if !seen.insert(attribute.name()) {
                self.errors.push_back(SchemaError::Validation(
                    format!("#[{}] is written twice on job '{name}'", attribute.name()),
                    attribute.span(),
                ));
            }
        }

        match job.schedule() {
            None => self.errors.push_back(SchemaError::Validation(
                format!(
                    "Job '{name}' needs #[schedule(\"...\")] above it, e.g. \
                     #[schedule(\"0 3 * * *\")]"
                ),
                job.name.span,
            )),
            Some((schedule, span)) => {
                if let Err(reason) = check_pg_cron_schedule(schedule) {
                    self.errors.push_back(SchemaError::Validation(
                        format!("Invalid schedule {schedule:?} on job '{name}': {reason}"),
                        span,
                    ));
                }
            }
        }

        if job.command.trim().is_empty() {
            self.errors.push_back(SchemaError::Validation(
                format!("Job '{name}' has an empty command: write the SQL it runs"),
                job.command_span,
            ));
        }
    }

    /// The IR of a validated job.
    pub(super) fn build_job_ir(&self, job: &JobDecl) -> JobIr {
        JobIr {
            name: job.name.name.clone(),
            schedule: job
                .schedule()
                .map(|(schedule, _)| schedule.to_string())
                .unwrap_or_default(),
            command: job.command.clone(),
            active: job.active(),
            span: job.span,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::check_pg_cron_schedule;

    #[test]
    fn schedules_pg_cron_reads_pass() {
        for schedule in [
            "0 3 * * *",
            "*/5 * * * *",
            "59 23 31 12 7",
            "1-5/2 * * * *",
            "1,2-4,*/10 * * * *",
            "10-20/30 * * * *",
            "* * * Jan-Mar *",
            "* * * jan-dec/2 *",
            "* * * 1-jun *",
            "* * * * MON-fri",
            "* * * * 0-7/2",
            "* * $ * *",
            "* * $ * 1",
            "* */23 */31 */12 */7",
            "0003 * * * 00",
            "  0 3 * * *  ",
            "0\t3\t*\t*\t*",
            "@daily",
            " @hourly ",
            "@reboot",
            "1 second",
            "1 seconds",
            "59 seconds",
            "30 SECONDS",
            " 30 seconds ",
            "30seconds",
            "+30 seconds",
            "1  seconds",
        ] {
            assert_eq!(check_pg_cron_schedule(schedule), Ok(()), "{schedule:?}");
        }
    }

    #[test]
    fn schedules_pg_cron_rejects_fail() {
        for schedule in [
            "",
            "60 * * * *",
            "* 24 * * *",
            "* * 0 * *",
            "* * 32 * *",
            "* * * 0 *",
            "* * * 13 *",
            "* * * * 8",
            "5/10 * * * *",
            "*/0 * * * *",
            "*/60 * * * *",
            "* */24 * * *",
            "* * * * */8",
            "1-5/0 * * * *",
            ", * * * *",
            "1, * * * *",
            "* * * january *",
            "mon * * * *",
            "* * 1,$ * *",
            "* * * * $",
            "@DAILY",
            "@every",
            "0 3 * *",
            "60 seconds",
            "0 seconds",
            "30 sec",
            "30 second ",
            "5 secondss",
            "5 seconds x",
            "-1 * * * *",
            "1-* * * * *",
            "L * * * *",
            "? * * * *",
            "a * * * *",
            "*",
            "1 , 2 * * * *",
        ] {
            assert!(check_pg_cron_schedule(schedule).is_err(), "{schedule:?}");
        }
    }

    #[test]
    fn schedules_pg_cron_reads_without_meaning_them_fail() {
        for schedule in [
            "@daily extra",
            "0 3 * * * *",
            "0 3 * * * extra",
            "5-1 * * * *",
            "* * * * sat-sun",
            "* * * * 7-1",
            "*-5 * * * *",
            "*/5/2 * * * *",
            "1-5-7 * * * *",
        ] {
            assert!(check_pg_cron_schedule(schedule).is_err(), "{schedule:?}");
        }
    }

    #[test]
    fn schedule_errors_say_what_is_wrong() {
        assert_eq!(
            check_pg_cron_schedule("61 * * * *").unwrap_err(),
            "61 is out of range for the minute (0-59)"
        );
        assert_eq!(
            check_pg_cron_schedule("5-1 * * * *").unwrap_err(),
            "the range \"5-1\" runs backwards, so it matches no minute: write the smaller value \
             first"
        );
        assert_eq!(
            check_pg_cron_schedule("5/10 * * * *").unwrap_err(),
            "a step needs * or a range before it: write \"*/10\" or \"5-59/10\", not \"5/10\""
        );
        assert_eq!(
            check_pg_cron_schedule("0 3 * * * *").unwrap_err(),
            "it has 6 fields; a schedule has five (minute hour day-of-month month day-of-week), \
             e.g. \"0 3 * * *\""
        );
        assert_eq!(
            check_pg_cron_schedule("@daily now").unwrap_err(),
            "nothing may follow @daily"
        );
    }
}
