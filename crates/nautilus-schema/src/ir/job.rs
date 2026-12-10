//! pg_cron jobs, from `job` blocks.

use crate::span::Span;

/// A `job` block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobIr {
    /// The job name (`cron.job.jobname`).
    pub name: String,
    /// The schedule, as written: cron syntax, `N seconds` or an `@` macro.
    pub schedule: String,
    /// The SQL command the job runs.
    pub command: String,
    /// Whether the job runs; `#[active(false)]` pauses it.
    pub active: bool,
    /// Span of the declaration.
    pub span: Span,
}
