//! `job` blocks: pg_cron jobs, with the options written as `#[...]` attributes
//! above them and a body that is the SQL command the job runs.

use std::fmt;

use crate::lexer::quote_schema_string;
use crate::span::Span;

use super::RoleName;

/// A `#[...]` attribute of a job.
#[derive(Debug, Clone, PartialEq)]
pub enum JobAttribute {
    /// `#[schedule("0 3 * * *")]`.
    Schedule {
        /// The schedule, as written.
        value: String,
        /// Span of the string.
        value_span: Span,
        /// Span of the attribute.
        span: Span,
    },
    /// `#[active(false)]`.
    Active {
        /// Whether the job runs.
        value: bool,
        /// Span of the attribute.
        span: Span,
    },
}

impl JobAttribute {
    /// Every attribute name, in the order `format` writes them.
    pub const NAMES: [&'static str; 2] = ["schedule", "active"];

    /// The name written inside `#[...]`.
    pub fn name(&self) -> &'static str {
        match self {
            JobAttribute::Schedule { .. } => "schedule",
            JobAttribute::Active { .. } => "active",
        }
    }

    /// Span of the attribute, `#[` to `]`.
    pub fn span(&self) -> Span {
        match self {
            JobAttribute::Schedule { span, .. } | JobAttribute::Active { span, .. } => *span,
        }
    }

    /// Position in the order `format` writes the attributes.
    pub fn order(&self) -> usize {
        Self::NAMES
            .iter()
            .position(|name| *name == self.name())
            .unwrap_or(Self::NAMES.len())
    }
}

impl fmt::Display for JobAttribute {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            JobAttribute::Schedule { value, .. } => {
                write!(f, "#[schedule({})]", quote_schema_string(value, '"'))
            }
            JobAttribute::Active { value, .. } => write!(f, "#[active({value})]"),
        }
    }
}

/// A `job` block: a pg_cron job.
#[derive(Debug, Clone, PartialEq)]
pub struct JobDecl {
    /// The `#[...]` attributes, in source order.
    pub attributes: Vec<JobAttribute>,
    /// The job name, as written: an identifier, or a string for a name that
    /// is not one.
    pub name: RoleName,
    /// The SQL command the job runs.
    pub command: String,
    /// Span of the command string.
    pub command_span: Span,
    /// Span of the keyword through the closing brace.
    pub header_span: Span,
    /// Span of the whole declaration, attributes included.
    pub span: Span,
}

impl JobDecl {
    /// The `#[schedule(...)]` value and the span of its string.
    pub fn schedule(&self) -> Option<(&str, Span)> {
        self.attributes.iter().find_map(|attr| match attr {
            JobAttribute::Schedule {
                value, value_span, ..
            } => Some((value.as_str(), *value_span)),
            JobAttribute::Active { .. } => None,
        })
    }

    /// Whether the job runs: `#[active(false)]` pauses it.
    pub fn active(&self) -> bool {
        self.attributes
            .iter()
            .find_map(|attr| match attr {
                JobAttribute::Active { value, .. } => Some(*value),
                JobAttribute::Schedule { .. } => None,
            })
            .unwrap_or(true)
    }
}
