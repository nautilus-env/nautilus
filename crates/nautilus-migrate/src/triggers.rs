//! PostgreSQL triggers: what the database holds, and the statements that
//! create, drop, turn on and turn off a trigger.

use nautilus_core::TableName;
use nautilus_schema::ir::{TriggerEvent, TriggerFunctionIr, TriggerIr, TriggerLevel};

use crate::change::Change;
use crate::ddl::DatabaseProvider;
use crate::live::LiveSchema;
use crate::normalize::sql_text::quoted_sql_prefix_len;
use crate::plan::ChangeSqlPlan;

/// When a live trigger fires (`pg_trigger.tgenabled`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TriggerMode {
    /// `O`: fires, the state `ENABLE TRIGGER` sets.
    Enabled,
    /// `D`: turned off with `DISABLE TRIGGER`.
    Disabled,
    /// `R`: fires only in replica sessions (`ENABLE REPLICA TRIGGER`).
    Replica,
    /// `A`: fires in every session (`ENABLE ALWAYS TRIGGER`).
    Always,
}

impl TriggerMode {
    /// Reads `pg_trigger.tgenabled`.
    pub fn from_code(code: &str) -> Self {
        match code {
            "D" => TriggerMode::Disabled,
            "R" => TriggerMode::Replica,
            "A" => TriggerMode::Always,
            _ => TriggerMode::Enabled,
        }
    }

    /// The mode a schema declares with `enabled:`.
    pub fn declared(enabled: bool) -> Self {
        if enabled {
            TriggerMode::Enabled
        } else {
            TriggerMode::Disabled
        }
    }

    /// The words after `ALTER TABLE … ` that set this mode.
    fn alter_keywords(self) -> &'static str {
        match self {
            TriggerMode::Enabled => "ENABLE TRIGGER",
            TriggerMode::Disabled => "DISABLE TRIGGER",
            TriggerMode::Replica => "ENABLE REPLICA TRIGGER",
            TriggerMode::Always => "ENABLE ALWAYS TRIGGER",
        }
    }
}

/// A trigger in the live database, other than the internal ones of foreign
/// keys.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LiveTrigger {
    /// The trigger as a schema would declare it. The condition is the text
    /// inside `WHEN (…)` as `pg_get_triggerdef` prints it, and the function's
    /// schema is `None` for the inspected schema when the datasource lists no
    /// schemas.
    pub trigger: TriggerIr,
    /// When it fires.
    pub mode: TriggerMode,
    /// The schema of the function it runs, which `trigger` leaves out for
    /// the inspected schema.
    pub function_schema: String,
    /// The statement that creates it again (`pg_get_triggerdef`).
    pub definition: String,
    /// Why a schema cannot declare its definition, when it cannot.
    pub unsupported: Option<String>,
}

impl LiveTrigger {
    /// Why a schema cannot declare the trigger as it is: its definition, or
    /// a mode `enabled:` cannot express.
    pub fn undeclarable_reason(&self) -> Option<String> {
        self.unsupported.clone().or_else(|| match self.mode {
            TriggerMode::Replica => Some("it fires only in replica sessions".to_string()),
            TriggerMode::Always => {
                Some("it fires in replica sessions too (ENABLE ALWAYS)".to_string())
            }
            TriggerMode::Enabled | TriggerMode::Disabled => None,
        })
    }
}

/// Reads the `tgtype` bits: row level, timing and events. `None` for an
/// `INSTEAD OF` trigger, which only a view has.
pub(crate) fn decode_trigger_type(
    bits: i16,
) -> Option<(
    nautilus_schema::ir::TriggerTiming,
    Vec<TriggerEvent>,
    TriggerLevel,
)> {
    use nautilus_schema::ir::TriggerTiming;
    if bits & 64 != 0 {
        return None;
    }
    let timing = if bits & 2 != 0 {
        TriggerTiming::Before
    } else {
        TriggerTiming::After
    };
    let events: Vec<TriggerEvent> = [
        (4, TriggerEvent::Insert),
        (16, TriggerEvent::Update),
        (8, TriggerEvent::Delete),
        (32, TriggerEvent::Truncate),
    ]
    .into_iter()
    .filter(|(bit, _)| bits & bit != 0)
    .map(|(_, event)| event)
    .collect();
    let level = if bits & 1 != 0 {
        TriggerLevel::Row
    } else {
        TriggerLevel::Statement
    };
    Some((timing, TriggerIr::canonical_events(events), level))
}

/// The arguments stored in `tgargs`: each one ends with a NUL byte.
pub(crate) fn decode_trigger_args(bytes: &[u8], count: usize) -> Vec<String> {
    bytes
        .split(|byte| *byte == 0)
        .take(count)
        .map(|arg| String::from_utf8_lossy(arg).into_owned())
        .collect()
}

/// The condition inside `WHEN (…)` of a `pg_get_triggerdef` statement.
pub(crate) fn condition_from_definition(definition: &str) -> Option<String> {
    let start = ["FOR EACH ROW WHEN (", "FOR EACH STATEMENT WHEN ("]
        .iter()
        .find_map(|marker| definition.find(marker).map(|at| at + marker.len()))?;
    let rest = &definition[start..];
    let mut depth = 0usize;
    let mut index = 0;
    while index < rest.len() {
        match rest.as_bytes()[index] {
            b'\'' | b'"' => {
                index += quoted_sql_prefix_len(&rest[index..], false);
                continue;
            }
            b'(' => depth += 1,
            b')' if depth == 0 => return Some(rest[..index].to_string()),
            b')' => depth -= 1,
            _ => {}
        }
        index += 1;
    }
    None
}

fn quote(name: &str) -> String {
    DatabaseProvider::Postgres.quote_identifier(name)
}

fn quote_table(table: &TableName) -> String {
    nautilus_core::ident::quote_table_name(table, '"')
}

/// The function as `EXECUTE FUNCTION` names it.
fn function_sql(function: &TriggerFunctionIr) -> String {
    nautilus_core::ident::quote_table_name(
        &TableName::with_schema(function.schema.clone(), function.name.as_str()),
        '"',
    )
}

fn string_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// `CREATE TRIGGER`, followed by `DISABLE TRIGGER` for a trigger declared
/// turned off.
pub(crate) fn create_trigger_sql(table: &TableName, trigger: &TriggerIr) -> Vec<String> {
    let events: Vec<String> = trigger
        .events
        .iter()
        .map(|event| {
            if *event == TriggerEvent::Update && !trigger.columns.is_empty() {
                let columns: Vec<String> = trigger.columns.iter().map(|c| quote(c)).collect();
                format!("UPDATE OF {}", columns.join(", "))
            } else {
                event.sql_keyword().to_string()
            }
        })
        .collect();
    let mut sql = format!(
        "CREATE TRIGGER {} {} {} ON {} FOR EACH {}",
        quote(&trigger.name),
        trigger.timing.sql_keyword(),
        events.join(" OR "),
        quote_table(table),
        trigger.level.sql_keyword()
    );
    if let Some(condition) = &trigger.condition {
        sql.push_str(&format!(" WHEN ({condition})"));
    }
    let args: Vec<String> = trigger.args.iter().map(|arg| string_literal(arg)).collect();
    sql.push_str(&format!(
        " EXECUTE FUNCTION {}({})",
        function_sql(&trigger.function),
        args.join(", ")
    ));
    let mut statements = vec![sql];
    if !trigger.enabled {
        statements.push(mode_sql(table, &trigger.name, TriggerMode::Disabled));
    }
    statements
}

pub(crate) fn drop_trigger_sql(table: &TableName, name: &str) -> String {
    format!("DROP TRIGGER {} ON {}", quote(name), quote_table(table))
}

/// `ALTER TABLE … ENABLE|DISABLE [REPLICA|ALWAYS] TRIGGER`.
pub(crate) fn mode_sql(table: &TableName, name: &str, mode: TriggerMode) -> String {
    format!(
        "ALTER TABLE {} {} {}",
        quote_table(table),
        mode.alter_keywords(),
        quote(name)
    )
}

/// The statements that take a live trigger to a declared one: its mode
/// alone, or a drop and a create.
pub(crate) fn change_trigger_sql(
    table: &TableName,
    from: &LiveTrigger,
    to: &TriggerIr,
    recreate: bool,
) -> Vec<String> {
    if !recreate {
        return vec![mode_sql(table, &to.name, TriggerMode::declared(to.enabled))];
    }
    let mut statements = vec![drop_trigger_sql(table, &from.trigger.name)];
    statements.extend(create_trigger_sql(table, to));
    statements
}

/// The statements with their leading `CREATE TRIGGER` turned into `CREATE OR
/// REPLACE TRIGGER`, which keeps the trigger's identity and needs no more
/// than the `TRIGGER` privilege on the table, where `DROP TRIGGER` needs to
/// own it.
pub(crate) fn or_replace(mut statements: Vec<String>) -> Vec<String> {
    if let Some(first) = statements.first_mut() {
        *first = first.replacen("CREATE TRIGGER ", "CREATE OR REPLACE TRIGGER ", 1);
    }
    statements
}

const DROP_FUNCTION: &str = "pg_temp.nautilus_drop_trigger";

/// Drops a trigger of a table the role does not own, such as Supabase's
/// `auth.users`: the trigger is replaced by one that runs a temporary
/// function, and dropping that function with `CASCADE` takes the trigger
/// along, which needs no privilege on the table.
pub(crate) fn drop_external_trigger_sql(table: &TableName, trigger: &TriggerIr) -> Vec<String> {
    let placeholder = TriggerIr {
        columns: Vec::new(),
        condition: None,
        function: TriggerFunctionIr::parse(DROP_FUNCTION),
        args: Vec::new(),
        enabled: true,
        ..trigger.clone()
    };
    let mut statements = vec![format!(
        "CREATE FUNCTION {DROP_FUNCTION}() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NULL; END'"
    )];
    statements.extend(or_replace(create_trigger_sql(table, &placeholder)));
    statements.push(format!("DROP FUNCTION {DROP_FUNCTION}() CASCADE"));
    statements
}

/// The statements that put a dropped or changed live trigger back as it was.
pub(crate) fn restore_trigger_sql(table: &TableName, trigger: &LiveTrigger) -> Vec<String> {
    let mut statements = vec![trigger.definition.trim_end().to_string()];
    if trigger.mode != TriggerMode::Enabled {
        statements.push(mode_sql(table, &trigger.trigger.name, trigger.mode));
    }
    statements
}

/// PostgreSQL rejects a retype while a trigger names the column in `UPDATE OF`.
/// Temporarily replace unchanged ordinary triggers in the same transaction,
/// preserving their identity and comments. The down migration does the same.
pub(crate) fn plan_column_retype(
    plan: &mut ChangeSqlPlan,
    live: &LiveSchema,
    changes: &[Change],
    table: &TableName,
    column: &str,
) {
    let triggers: Vec<_> = live
        .table_triggers(table)
        .iter()
        .filter(|trigger| {
            trigger.unsupported.is_none()
                && trigger.trigger.columns.iter().any(|name| name == column)
                && !changes.iter().any(|change| match change {
                    Change::TriggerChanged {
                        table: affected,
                        from,
                        ..
                    }
                    | Change::TriggerDropped {
                        table: affected,
                        trigger: from,
                    } => affected == table && from.trigger.name == trigger.trigger.name,
                    _ => false,
                })
        })
        .collect();
    if triggers.is_empty() {
        return;
    }

    let mut before = vec![format!(
        "LOCK TABLE {} IN ACCESS EXCLUSIVE MODE",
        quote_table(table)
    )];
    let mut after = Vec::new();
    for trigger in triggers {
        let mut temporary = trigger.trigger.clone();
        temporary.columns.clear();
        temporary.condition = None;
        temporary.function.schema = Some(trigger.function_schema.clone());
        temporary.enabled = false;
        before.extend(or_replace(create_trigger_sql(table, &temporary)));
        after.extend(or_replace(restore_trigger_sql(table, trigger)));
    }

    if plan.reversal.is_automatic() {
        plan.reversal = before
            .iter()
            .chain(plan.reversal.statements())
            .chain(&after)
            .cloned()
            .collect::<Vec<_>>()
            .into();
    }
    before.append(&mut plan.statements);
    before.extend(after);
    plan.statements = before;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_condition_is_read_from_the_definition() {
        assert_eq!(
            condition_from_definition(
                "CREATE TRIGGER t BEFORE UPDATE ON public.posts FOR EACH ROW WHEN ((old.status IS DISTINCT FROM new.status)) EXECUTE FUNCTION f()"
            )
            .as_deref(),
            Some("(old.status IS DISTINCT FROM new.status)")
        );
        assert_eq!(
            condition_from_definition(
                "CREATE TRIGGER t AFTER UPDATE ON p FOR EACH ROW WHEN ((new.title <> ')'::text)) EXECUTE FUNCTION f(')')"
            )
            .as_deref(),
            Some("(new.title <> ')'::text)")
        );
        assert_eq!(
            condition_from_definition(
                "CREATE TRIGGER t AFTER UPDATE ON p FOR EACH ROW EXECUTE FUNCTION f('WHEN (')"
            ),
            None
        );
    }

    #[test]
    fn the_type_bits_and_the_arguments_decode() {
        use nautilus_schema::ir::TriggerTiming;
        assert_eq!(
            decode_trigger_type(2 | 1 | 4 | 16),
            Some((
                TriggerTiming::Before,
                vec![TriggerEvent::Insert, TriggerEvent::Update],
                TriggerLevel::Row
            ))
        );
        assert_eq!(
            decode_trigger_type(32),
            Some((
                TriggerTiming::After,
                vec![TriggerEvent::Truncate],
                TriggerLevel::Statement
            ))
        );
        assert_eq!(decode_trigger_type(64 | 1 | 4), None);
        assert_eq!(
            decode_trigger_args(b"updated_at\0x\0", 2),
            ["updated_at", "x"]
        );
        assert!(decode_trigger_args(b"", 0).is_empty());
    }
}
