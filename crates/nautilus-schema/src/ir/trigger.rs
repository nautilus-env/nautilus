//! PostgreSQL triggers, from `@@trigger`.

pub use crate::ast::{TriggerEvent, TriggerLevel, TriggerTiming};

/// The function a trigger runs.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TriggerFunctionIr {
    /// Its schema; `None` when the name leaves it to the `search_path`.
    pub schema: Option<String>,
    /// The function name.
    pub name: String,
}

impl TriggerFunctionIr {
    /// Reads the name `execute:` gives as a string: `"name"` or
    /// `"schema.name"`.
    pub fn parse(text: &str) -> Self {
        match text.split_once('.') {
            Some((schema, name)) => TriggerFunctionIr {
                schema: Some(schema.to_string()),
                name: name.to_string(),
            },
            None => TriggerFunctionIr {
                schema: None,
                name: text.to_string(),
            },
        }
    }
}

impl std::fmt::Display for TriggerFunctionIr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(schema) = &self.schema {
            write!(f, "{schema}.")?;
        }
        f.write_str(&self.name)
    }
}

/// A trigger on a table.
///
/// The same type describes a declared trigger and one read from the database;
/// only the condition differs in form, since PostgreSQL rewrites it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TriggerIr {
    /// Trigger name, unique within the table.
    pub name: String,
    /// `BEFORE` or `AFTER`.
    pub timing: TriggerTiming,
    /// The events, in [`TriggerEvent::ALL`] order and without duplicates.
    pub events: Vec<TriggerEvent>,
    /// The columns of `UPDATE OF`, database names in the written order;
    /// empty for any update.
    pub columns: Vec<String>,
    /// `FOR EACH ROW` or `FOR EACH STATEMENT`.
    pub level: TriggerLevel,
    /// The `WHEN` condition, as SQL text.
    pub condition: Option<String>,
    /// The function it runs.
    pub function: TriggerFunctionIr,
    /// The arguments the function receives in `TG_ARGV`.
    pub args: Vec<String>,
    /// Whether it fires; `false` for a trigger turned off with `DISABLE
    /// TRIGGER`.
    pub enabled: bool,
}

impl TriggerIr {
    /// Sorted, without duplicates.
    pub fn canonical_events(events: impl IntoIterator<Item = TriggerEvent>) -> Vec<TriggerEvent> {
        let mut events: Vec<TriggerEvent> = events.into_iter().collect();
        events.sort();
        events.dedup();
        events
    }
}
