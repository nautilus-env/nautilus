//! Triggers: a declared `@@trigger` owns the table's trigger of its name, and
//! with `manage_triggers` a managed table holds exactly the declared triggers.
//! On the table of an `@@external` model the inspector reads only the
//! triggers that run a function of a managed schema or that the model
//! declares, so `manage_triggers` drops no trigger of the table's owner.

use nautilus_schema::ir::{SchemaIr, TriggerIr};

use super::DiffAccumulator;
use crate::change::Change;
use crate::ddl::DatabaseProvider;
use crate::live::{LiveSchema, model_table};
use crate::normalize::predicates::tidy_policy_expr;
use crate::triggers::{LiveTrigger, TriggerMode};
use nautilus_core::TableName;

impl DiffAccumulator {
    /// Create the declared triggers a table lacks, change the ones that
    /// differ and, with `manage_triggers`, drop the undeclared ones, on the
    /// managed tables and those of `@@external` models. The join tables of
    /// implicit many-to-many relations are left alone.
    pub(super) fn diff_triggers(&mut self, live: &LiveSchema, target: &SchemaIr) {
        if self.provider != DatabaseProvider::Postgres {
            return;
        }
        let manage = target
            .datasource
            .as_ref()
            .is_some_and(|datasource| datasource.manage_triggers);
        let managed = crate::ddl::managed_models(target)
            .into_iter()
            .filter(|model| !model.is_join_table)
            .map(|model| (model, model_table(model)));
        let external = target
            .models
            .values()
            .filter(|model| model.is_external && !model.is_view)
            .map(|model| (model, live.table_key(self.provider, model)));
        for (model, table) in managed.chain(external) {
            let existing = live.table_triggers(&table);

            for declared in &model.triggers {
                match existing
                    .iter()
                    .find(|trigger| trigger.trigger.name == declared.name)
                {
                    None => self.changes.push(Change::TriggerAdded {
                        table: table.clone(),
                        trigger: declared.clone(),
                    }),
                    Some(current) => {
                        let recreate = !same_definition(live, &table, current, declared);
                        if recreate || current.mode != TriggerMode::declared(declared.enabled) {
                            self.changes.push(Change::TriggerChanged {
                                table: table.clone(),
                                from: current.clone(),
                                to: declared.clone(),
                                recreate,
                            });
                        }
                    }
                }
            }
            if !manage {
                continue;
            }
            for current in existing {
                if !model
                    .triggers
                    .iter()
                    .any(|declared| declared.name == current.trigger.name)
                {
                    self.changes.push(Change::TriggerDropped {
                        table: table.clone(),
                        trigger: current.clone(),
                    });
                }
            }
        }
    }
}

/// Compares what `CREATE TRIGGER` writes: everything but the mode, with the
/// condition as PostgreSQL rewrote the declared one, ignoring whitespace and
/// outer parentheses for one it could not rewrite, and the function's schema
/// only when `execute:` names one, since the `search_path` resolves a bare
/// name. A trigger a schema cannot declare as it is always differs.
fn same_definition(
    live: &LiveSchema,
    table: &TableName,
    current: &LiveTrigger,
    declared: &TriggerIr,
) -> bool {
    let same_condition = match (&current.trigger.condition, &declared.condition) {
        (None, None) => true,
        (Some(current), Some(declared)) => {
            let stored = live.stored_trigger_condition(table, declared);
            current == stored || tidy_policy_expr(current) == tidy_policy_expr(stored)
        }
        _ => false,
    };
    let live = &current.trigger;
    let sorted = |columns: &[String]| {
        let mut columns = columns.to_vec();
        columns.sort();
        columns
    };
    current.unsupported.is_none()
        && same_condition
        && live.timing == declared.timing
        && live.events == declared.events
        && sorted(&live.columns) == sorted(&declared.columns)
        && live.level == declared.level
        && live.function.name == declared.function.name
        && declared
            .function
            .schema
            .as_ref()
            .is_none_or(|schema| *schema == current.function_schema)
        && live.args == declared.args
}
