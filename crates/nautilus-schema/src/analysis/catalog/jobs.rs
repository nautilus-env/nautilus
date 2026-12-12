//! `job` blocks: their `#[...]` attributes and the schedules completion
//! offers.

use super::{AttributeDoc, ValueDoc};

/// Every `#[...]` attribute of a job, in the order `format` writes them.
pub(in crate::analysis) const JOB_ATTRIBUTES: &[AttributeDoc] = &[
    AttributeDoc {
        name: "schedule",
        label: "schedule(\"\")",
        snippet: Some("schedule(\"${1:0 3 * * *}\")"),
        detail: "When the job runs (required)",
        documentation: &[
            "**#[schedule(\"0 3 \\* \\* \\*\")]**  \n",
            "When pg_cron runs the job: five fields, `minute hour day-of-month month day-of-week`, ",
            "each `*`, a number, a range `a-b`, a step `*/n` or `a-b/n`, or a list of them; months ",
            "and days of the week also take their names (`jan`, `mon`), and `$` in the day of the ",
            "month is its last day. `\"30 seconds\"` runs it every 1 to 59 seconds, and `@daily`, ",
            "`@hourly`, `@weekly`, `@monthly`, `@yearly` and `@reboot` stand for the usual ",
            "schedules. Times are in GMT unless the server sets `cron.timezone`. Required.",
        ],
    },
    AttributeDoc {
        name: "active",
        label: "active(false)",
        snippet: Some("active(${1|false,true|})"),
        detail: "Pause the job without removing it",
        documentation: &[
            "**#[active(false)]**  \n",
            "Pauses the job: pg_cron keeps it but does not run it. Without the attribute the job ",
            "runs, and `db push` resumes a job paused by hand.",
        ],
    },
];

/// The schedules offered inside `#[schedule(...)]`.
pub(in crate::analysis) const SCHEDULE_EXAMPLES: &[ValueDoc] = &[
    ValueDoc {
        value: "0 3 * * *",
        detail: "Every day at 03:00",
        documentation: "",
    },
    ValueDoc {
        value: "*/5 * * * *",
        detail: "Every 5 minutes",
        documentation: "",
    },
    ValueDoc {
        value: "0 * * * *",
        detail: "Every hour, on the hour",
        documentation: "",
    },
    ValueDoc {
        value: "0 0 * * mon",
        detail: "Every Monday at midnight",
        documentation: "",
    },
    ValueDoc {
        value: "0 0 1 * *",
        detail: "On the first day of every month",
        documentation: "",
    },
    ValueDoc {
        value: "0 0 $ * *",
        detail: "On the last day of every month",
        documentation: "",
    },
    ValueDoc {
        value: "30 seconds",
        detail: "Every 30 seconds (1 to 59)",
        documentation: "",
    },
    ValueDoc {
        value: "@daily",
        detail: "Every day at midnight",
        documentation: "",
    },
];

/// What the `job` keyword declares.
pub(in crate::analysis) const JOB_KEYWORD_DOC: &str = "**job**  \nA pg_cron job: `#[schedule(\"0 3 * * *\")] job name { \"SQL command\" }`. The name is an identifier, or a string for a name that is not one (`job \"delete-old-logs\"`). It needs `pg_cron` among the datasource's extensions. The job runs in the database `db push` connects to, as the role it connects with. `db push` schedules and updates the declared jobs and leaves the others, unless the datasource sets `manage_jobs = true`.";

/// The `#[...]` attribute of a job named `name`.
pub(in crate::analysis) fn job_attribute(name: &str) -> Option<&'static AttributeDoc> {
    JOB_ATTRIBUTES.iter().find(|doc| doc.name == name)
}
