//! `@@trigger`: a PostgreSQL trigger on a model's table.

use std::fmt;

use crate::lexer::{quote_schema_string, schema_string_literal};
use crate::span::Span;

use super::Ident;

/// When a trigger fires relative to the event: the key `before:` or `after:`
/// in `@@trigger`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TriggerTiming {
    /// `BEFORE`.
    Before,
    /// `AFTER`.
    After,
}

impl TriggerTiming {
    /// The argument name the schema language uses.
    pub fn key(self) -> &'static str {
        match self {
            TriggerTiming::Before => "before",
            TriggerTiming::After => "after",
        }
    }

    /// The SQL keyword.
    pub fn sql_keyword(self) -> &'static str {
        match self {
            TriggerTiming::Before => "BEFORE",
            TriggerTiming::After => "AFTER",
        }
    }
}

/// An event a trigger fires on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TriggerEvent {
    /// `INSERT`.
    Insert,
    /// `UPDATE`, which alone takes `of:`.
    Update,
    /// `DELETE`.
    Delete,
    /// `TRUNCATE`, statement-level only.
    Truncate,
}

impl TriggerEvent {
    /// Every event, in the order completion offers them and the IR keeps them.
    pub const ALL: [TriggerEvent; 4] = [
        TriggerEvent::Insert,
        TriggerEvent::Update,
        TriggerEvent::Delete,
        TriggerEvent::Truncate,
    ];

    /// The spelling the schema language uses.
    pub fn as_str(self) -> &'static str {
        match self {
            TriggerEvent::Insert => "Insert",
            TriggerEvent::Update => "Update",
            TriggerEvent::Delete => "Delete",
            TriggerEvent::Truncate => "Truncate",
        }
    }

    /// The SQL keyword.
    pub fn sql_keyword(self) -> &'static str {
        match self {
            TriggerEvent::Insert => "INSERT",
            TriggerEvent::Update => "UPDATE",
            TriggerEvent::Delete => "DELETE",
            TriggerEvent::Truncate => "TRUNCATE",
        }
    }

    /// Parses the schema spelling.
    pub fn from_schema_name(name: &str) -> Option<Self> {
        TriggerEvent::ALL
            .into_iter()
            .find(|event| event.as_str() == name)
    }
}

impl fmt::Display for TriggerEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Whether a trigger fires once per row or once per statement: `each:` in
/// `@@trigger`, `Row` when left out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TriggerLevel {
    /// `FOR EACH ROW`.
    #[default]
    Row,
    /// `FOR EACH STATEMENT`.
    Statement,
}

impl TriggerLevel {
    /// The spelling the schema language uses.
    pub fn as_str(self) -> &'static str {
        match self {
            TriggerLevel::Row => "Row",
            TriggerLevel::Statement => "Statement",
        }
    }

    /// The SQL keyword.
    pub fn sql_keyword(self) -> &'static str {
        match self {
            TriggerLevel::Row => "ROW",
            TriggerLevel::Statement => "STATEMENT",
        }
    }

    /// Parses the schema spelling.
    pub fn from_schema_name(name: &str) -> Option<Self> {
        match name {
            "Row" => Some(TriggerLevel::Row),
            "Statement" => Some(TriggerLevel::Statement),
            _ => None,
        }
    }
}

impl fmt::Display for TriggerLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An event as written in the list of `before:` or `after:`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TriggerEventName {
    /// The event.
    pub event: TriggerEvent,
    /// Span of its name.
    pub span: Span,
}

/// The function a trigger runs: `execute:` in `@@trigger`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TriggerFunctionRef {
    /// A `function` block of the schema, by name.
    Declared(Ident),
    /// A function the schema does not declare, written as a string:
    /// `"name"` or `"schema.name"`.
    External {
        /// The name as written.
        name: String,
        /// Span of the string.
        span: Span,
    },
}

impl TriggerFunctionRef {
    /// Span of the name.
    pub fn span(&self) -> Span {
        match self {
            TriggerFunctionRef::Declared(ident) => ident.span,
            TriggerFunctionRef::External { span, .. } => *span,
        }
    }
}

impl fmt::Display for TriggerFunctionRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TriggerFunctionRef::Declared(ident) => f.write_str(&ident.value),
            TriggerFunctionRef::External { name, .. } => {
                f.write_str(&quote_schema_string(name, '"'))
            }
        }
    }
}

/// A string argument of `@@trigger`: an entry of `args:` or the `when:`
/// condition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerText {
    /// The text.
    pub value: String,
    /// Span of the string.
    pub span: Span,
}

/// `@@trigger("name", before: [Insert, Update], of: [field], each: Row, when:
/// "…", execute: function, args: ["…"], enabled: false)`, as written: an
/// optional argument left out stays `None`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriggerAttribute {
    /// The trigger name, unique within the table.
    pub name: String,
    /// Span of the name.
    pub name_span: Span,
    /// `before:` or `after:`.
    pub timing: TriggerTiming,
    /// The events of that list.
    pub events: Vec<TriggerEventName>,
    /// `of:` argument: the fields whose update fires the trigger.
    pub columns: Option<Vec<Ident>>,
    /// `each:` argument.
    pub level: Option<TriggerLevel>,
    /// `when:` argument: a SQL condition on `OLD` and `NEW`.
    pub condition: Option<TriggerText>,
    /// `execute:` argument.
    pub function: TriggerFunctionRef,
    /// `args:` argument: the strings the function receives in `TG_ARGV`.
    pub args: Option<Vec<TriggerText>>,
    /// `enabled:` argument.
    pub enabled: Option<bool>,
    /// Span of the whole attribute.
    pub span: Span,
}

impl TriggerAttribute {
    /// Whether the trigger fires on `event`.
    pub fn fires_on(&self, event: TriggerEvent) -> bool {
        self.events.iter().any(|name| name.event == event)
    }
}

impl fmt::Display for TriggerAttribute {
    /// Renders the attribute with its arguments in a fixed order, the order of
    /// `CREATE TRIGGER`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let events: Vec<&str> = self.events.iter().map(|name| name.event.as_str()).collect();
        write!(
            f,
            "@@trigger({}, {}: [{}]",
            quote_schema_string(&self.name, '"'),
            self.timing.key(),
            events.join(", ")
        )?;
        if let Some(columns) = &self.columns {
            let columns: Vec<&str> = columns.iter().map(|field| field.value.as_str()).collect();
            write!(f, ", of: [{}]", columns.join(", "))?;
        }
        if let Some(level) = self.level {
            write!(f, ", each: {level}")?;
        }
        if let Some(condition) = &self.condition {
            write!(
                f,
                ", when: {}",
                schema_string_literal(&condition.value, "    ")
            )?;
        }
        write!(f, ", execute: {}", self.function)?;
        if let Some(args) = &self.args {
            let args: Vec<String> = args
                .iter()
                .map(|arg| quote_schema_string(&arg.value, '"'))
                .collect();
            write!(f, ", args: [{}]", args.join(", "))?;
        }
        if let Some(enabled) = self.enabled {
            write!(f, ", enabled: {enabled}")?;
        }
        f.write_str(")")
    }
}
