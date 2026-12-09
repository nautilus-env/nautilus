//! Row-level security policies: a model with `@@rls` owns every policy of its
//! table, so the declared `@@policy` set is compared with the live one by name.

use nautilus_schema::ir::{PolicyIr, SchemaIr};

use super::DiffAccumulator;
use crate::change::Change;
use crate::ddl::DatabaseProvider;
use crate::live::{LiveSchema, model_table};
use crate::normalize::predicates::tidy_policy_expr;
use nautilus_core::TableName;

impl DiffAccumulator {
    /// Emit the policy changes of every managed model that declares `@@rls`,
    /// new tables included. A model without `@@rls` leaves its table's
    /// policies alone.
    pub(super) fn diff_policies(&mut self, live: &LiveSchema, target: &SchemaIr) {
        if self.provider != DatabaseProvider::Postgres {
            return;
        }
        for model in crate::ddl::managed_models(target) {
            if model.rls.is_none() {
                continue;
            }
            let table = model_table(model);
            let existing = live.table_policies(&table);

            for declared in &model.policies {
                match existing.iter().find(|policy| policy.name == declared.name) {
                    None => self.changes.push(Change::PolicyAdded {
                        table: table.clone(),
                        policy: declared.clone(),
                    }),
                    Some(current) if !same_policy(live, &table, current, declared) => {
                        self.changes.push(Change::PolicyChanged {
                            table: table.clone(),
                            from: current.clone(),
                            to: declared.clone(),
                        });
                    }
                    Some(_) => {}
                }
            }
            for current in existing {
                if !model
                    .policies
                    .iter()
                    .any(|declared| declared.name == current.name)
                {
                    self.changes.push(Change::PolicyDropped {
                        table: table.clone(),
                        policy: current.clone(),
                    });
                }
            }
        }
    }
}

/// Compares the parts of two policies, the expressions as PostgreSQL rewrote
/// the declared ones, ignoring whitespace and outer parentheses for one it
/// could not rewrite.
fn same_policy(
    live: &LiveSchema,
    table: &TableName,
    current: &PolicyIr,
    declared: &PolicyIr,
) -> bool {
    let same_expression =
        |current: &Option<String>, declared: &Option<String>| match (current, declared) {
            (None, None) => true,
            (Some(current), Some(declared)) => {
                let stored = live.stored_policy_expression(table, declared);
                current == stored || tidy_policy_expr(current) == tidy_policy_expr(stored)
            }
            _ => false,
        };
    current.kind == declared.kind
        && current.command == declared.command
        && current.roles == declared.roles
        && same_expression(&current.using, &declared.using)
        && same_expression(&current.check, &declared.check)
}
