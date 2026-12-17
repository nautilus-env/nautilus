//! PostgreSQL triggers: the triggers of the inspected tables, and the
//! declared `when:` conditions as PostgreSQL rewrites them.

use std::collections::HashMap;

use sqlx::PgPool;

use super::postgres::{pg_query, read_column};
use crate::error::{MigrationError, Result};
use crate::live::LiveSchema;
use crate::triggers::{
    LiveTrigger, TriggerMode, condition_from_definition, create_trigger_sql, decode_trigger_args,
    decode_trigger_type,
};
use nautilus_core::TableName;
use nautilus_schema::ir::{TriggerFunctionIr, TriggerIr};

/// The triggers of one schema's tables, or of one table when `$2` names it,
/// other than the internal ones of foreign keys and the clones a partitioned
/// table gives its partitions.
const TRIGGERS_SQL: &str = "SELECT c.relname AS table_name, \
            t.tgname::text AS name, \
            t.tgtype::int2 AS kind, \
            t.tgenabled::text AS mode, \
            ARRAY(SELECT a.attname::text \
                  FROM unnest(t.tgattr::int2[]) WITH ORDINALITY AS k(attnum, ord) \
                  JOIN pg_attribute a ON a.attrelid = t.tgrelid AND a.attnum = k.attnum \
                  ORDER BY k.ord) AS columns, \
            fn.nspname::text AS function_schema, \
            p.proname::text AS function_name, \
            t.tgnargs::int4 AS arg_count, \
            t.tgargs AS args, \
            t.tgconstraint <> 0 AS constraint_trigger, \
            (t.tgoldtable IS NOT NULL OR t.tgnewtable IS NOT NULL) AS transition_tables, \
            pg_get_triggerdef(t.oid) AS definition \
     FROM pg_trigger t \
     JOIN pg_class c ON c.oid = t.tgrelid \
     JOIN pg_namespace n ON n.oid = c.relnamespace \
     JOIN pg_proc p ON p.oid = t.tgfoid \
     JOIN pg_namespace fn ON fn.oid = p.pronamespace \
     WHERE n.nspname = $1 \
       AND ($2::text IS NULL OR c.relname = $2) \
       AND NOT t.tgisinternal \
       AND c.relkind IN ('r', 'p') \
       AND NOT c.relispartition \
       AND c.relname !~ '^_nautilus_' \
     ORDER BY c.relname, t.tgname";

/// The probe trigger [`probe_conditions`] creates on a temporary copy of a
/// table, read back by name.
const PROBE_TRIGGER_SQL: &str = "SELECT pg_get_triggerdef(t.oid) \
     FROM pg_trigger t \
     JOIN pg_class c ON c.oid = t.tgrelid \
     WHERE c.relnamespace = pg_my_temp_schema() \
       AND c.relname = 'nautilus_probe' \
       AND t.tgname = 'nautilus_probe'";

/// Whether the connection's role may create triggers on a table; no row when
/// the table does not exist.
const TRIGGER_PRIVILEGE_SQL: &str = "SELECT has_table_privilege(c.oid, 'TRIGGER') AS allowed \
     FROM pg_class c \
     JOIN pg_namespace n ON n.oid = c.relnamespace \
     WHERE n.nspname = $1 AND c.relname = $2 AND c.relkind IN ('r', 'p')";

/// Read the triggers of one schema's tables, or of `table` alone, into
/// [`LiveSchema::triggers`].
pub(super) async fn load_triggers(
    pool: &PgPool,
    schema_name: &str,
    qualifier: &Option<String>,
    table: Option<&str>,
    live: &mut LiveSchema,
) -> Result<()> {
    let rows = pg_query(TRIGGERS_SQL)
        .bind(schema_name)
        .bind(table)
        .fetch_all(pool)
        .await
        .map_err(|e| {
            MigrationError::Database(format!(
                "failed to list triggers in PostgreSQL schema \"{schema_name}\": {e}"
            ))
        })?;

    for row in &rows {
        let context = || format!("trigger metadata in PostgreSQL schema \"{schema_name}\"");
        let table_name: String = read_column(row, "table_name", context)?;
        let name: String = read_column(row, "name", context)?;
        let kind: i16 = read_column(row, "kind", context)?;
        let mode: String = read_column(row, "mode", context)?;
        let columns: Vec<String> = read_column(row, "columns", context)?;
        let function_schema: String = read_column(row, "function_schema", context)?;
        let function_name: String = read_column(row, "function_name", context)?;
        let arg_count: i32 = read_column(row, "arg_count", context)?;
        let args: Vec<u8> = read_column(row, "args", context)?;
        let constraint_trigger: bool = read_column(row, "constraint_trigger", context)?;
        let transition_tables: bool = read_column(row, "transition_tables", context)?;
        let definition: String = read_column(row, "definition", context)?;

        let Some((timing, events, level)) = decode_trigger_type(kind) else {
            continue;
        };
        let mode = TriggerMode::from_code(&mode);
        let unsupported = if constraint_trigger {
            Some("it is a constraint trigger".to_string())
        } else if transition_tables {
            Some("it declares transition tables (REFERENCING)".to_string())
        } else {
            None
        };
        let schema = (qualifier.is_some() || function_schema != schema_name)
            .then(|| function_schema.clone());
        let table = TableName::with_schema(qualifier.clone(), table_name.as_str());
        live.triggers.entry(table).or_default().push(LiveTrigger {
            trigger: TriggerIr {
                name,
                timing,
                events,
                columns,
                level,
                condition: condition_from_definition(&definition),
                function: TriggerFunctionIr {
                    schema,
                    name: function_name,
                },
                args: decode_trigger_args(&args, usize::try_from(arg_count).unwrap_or(0)),
                enabled: mode != TriggerMode::Disabled,
            },
            mode,
            function_schema,
            definition,
            unsupported,
        });
    }
    Ok(())
}

/// Read the triggers of the `external` tables, each with the trigger names
/// the target declares on it, and whether the connection's role holds
/// `TRIGGER` on each into [`LiveSchema::external_tables`].
///
/// A table outside the `scanned` schemas is read here; one inside them was
/// read with its schema. Either way only the triggers that run a function of
/// a scanned schema, or that the target declares, are kept: the others belong
/// to whoever owns the table, such as Supabase's on `auth.users`.
pub(super) async fn load_external_triggers(
    pool: &PgPool,
    external: &[(TableName, Vec<String>)],
    scanned: &[(String, Option<String>)],
    current_schema: &str,
    live: &mut LiveSchema,
) -> Result<()> {
    let single_schema = scanned.iter().all(|(_, qualifier)| qualifier.is_none());
    let is_scanned = |schema: &str| scanned.iter().any(|(name, _)| name == schema);
    for (table, declared) in external {
        let schema = table.schema().unwrap_or(current_schema);
        if !is_scanned(schema) {
            load_triggers(pool, schema, &table.schema, Some(&table.name), live).await?;
        }
        if let Some(triggers) = live.triggers.get_mut(table) {
            triggers.retain(|current| {
                is_scanned(&current.function_schema) || declared.contains(&current.trigger.name)
            });
            for current in triggers.iter_mut() {
                if single_schema && current.function_schema == current_schema {
                    current.trigger.function.schema = None;
                }
            }
        }
        let allowed = pg_query(TRIGGER_PRIVILEGE_SQL)
            .bind(schema)
            .bind(&table.name)
            .fetch_optional(pool)
            .await
            .map_err(|e| {
                MigrationError::Database(format!(
                    "failed to read the privileges on table {table}: {e}"
                ))
            })?;
        let allowed = match allowed {
            Some(row) => read_column(&row, "allowed", || format!("privileges on table {table}"))?,
            None => false,
        };
        live.external_tables.insert(table.clone(), allowed);
    }
    Ok(())
}

/// The declared `when:` conditions of `targets` as PostgreSQL stores them,
/// into [`LiveSchema::trigger_conditions`], for the triggers whose live
/// condition differs from the declared text.
///
/// Each condition becomes the `WHEN` of a trigger on a temporary copy of the
/// table, with the declared timing, events and level, which run a temporary
/// function; `pg_get_triggerdef` prints it back and the transaction is rolled
/// back. A condition PostgreSQL rejects there, or every condition when the
/// connection may not create temporary objects, is left out.
pub(super) async fn probe_conditions(
    pool: &PgPool,
    current_schema: &str,
    targets: &[(TableName, Vec<TriggerIr>)],
    live: &mut LiveSchema,
) {
    let mut pending: Vec<(&TableName, Vec<&TriggerIr>)> = Vec::new();
    for (table, triggers) in targets {
        if !live.tables.contains_key(table) && !live.external_tables.contains_key(table) {
            continue;
        }
        let existing = live.table_triggers(table);
        let declared: Vec<&TriggerIr> = triggers
            .iter()
            .filter(|trigger| {
                existing.iter().any(|current| {
                    current.trigger.name == trigger.name
                        && current.trigger.condition.is_some()
                        && current.trigger.condition != trigger.condition
                })
            })
            .collect();
        if !declared.is_empty() {
            pending.push((table, declared));
        }
    }
    if pending.is_empty() {
        return;
    }

    let Ok(mut tx) = pool.begin().await else {
        return;
    };
    if pg_query(
        "CREATE FUNCTION pg_temp.nautilus_probe_trigger() RETURNS trigger \
         LANGUAGE plpgsql AS 'BEGIN RETURN NULL; END'",
    )
    .execute(&mut *tx)
    .await
    .is_err()
    {
        return;
    }
    let probe = TableName::qualified("pg_temp", "nautilus_probe");
    let probe_function = TriggerFunctionIr {
        schema: Some("pg_temp".to_string()),
        name: "nautilus_probe_trigger".to_string(),
    };

    for (table, triggers) in pending {
        if pg_query("SAVEPOINT nautilus_probe_table")
            .execute(&mut *tx)
            .await
            .is_err()
        {
            break;
        }
        let source = nautilus_core::ident::quote_table_name(
            &TableName::qualified(
                table.schema().unwrap_or(current_schema),
                table.name.as_str(),
            ),
            '"',
        );
        // The source table name is quoted; the copy holds no rows.
        let create_copy = format!("CREATE TEMP TABLE nautilus_probe (LIKE {source})");
        if sqlx::query(sqlx::AssertSqlSafe(create_copy))
            .persistent(false)
            .execute(&mut *tx)
            .await
            .is_ok()
        {
            let mut rewritten: HashMap<String, String> = HashMap::new();
            for trigger in triggers {
                let Some(condition) = &trigger.condition else {
                    continue;
                };
                if pg_query("SAVEPOINT nautilus_probe")
                    .execute(&mut *tx)
                    .await
                    .is_err()
                {
                    break;
                }
                let copy = TriggerIr {
                    name: "nautilus_probe".to_string(),
                    function: probe_function.clone(),
                    args: Vec::new(),
                    enabled: true,
                    ..trigger.clone()
                };
                // The probe runs only the condition the schema itself
                // declares, on the empty copy, with every name quoted.
                let create = create_trigger_sql(&probe, &copy).remove(0);
                if sqlx::query(sqlx::AssertSqlSafe(create))
                    .persistent(false)
                    .execute(&mut *tx)
                    .await
                    .is_ok()
                    && let Ok(Some(definition)) = sqlx::query_scalar::<_, String>(PROBE_TRIGGER_SQL)
                        .persistent(false)
                        .fetch_optional(&mut *tx)
                        .await
                    && let Some(stored) = condition_from_definition(&definition)
                {
                    rewritten.insert(condition.clone(), stored);
                }
                if pg_query("ROLLBACK TO SAVEPOINT nautilus_probe")
                    .execute(&mut *tx)
                    .await
                    .is_err()
                {
                    break;
                }
            }
            if !rewritten.is_empty() {
                live.trigger_conditions.insert(table.clone(), rewritten);
            }
        }
        if pg_query("ROLLBACK TO SAVEPOINT nautilus_probe_table")
            .execute(&mut *tx)
            .await
            .is_err()
        {
            break;
        }
    }
    let _ = tx.rollback().await;
}
