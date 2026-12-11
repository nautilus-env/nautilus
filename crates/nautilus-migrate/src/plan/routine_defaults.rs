use std::collections::BTreeMap;

use nautilus_core::TableName;

use super::{ChangeSqlPlan, ReversalPlan};
use crate::change::Change;
use crate::functions::RoutineRef;
use crate::live::LiveSchema;
use crate::provider::{DatabaseProvider, ProviderStrategy};

struct DefaultTransition<'a> {
    original: &'a str,
    target: Option<String>,
    first: usize,
    last: usize,
}

impl DefaultTransition<'_> {
    fn include(&mut self, index: usize) {
        self.first = self.first.min(index);
        self.last = self.last.max(index);
    }
}

/// Keep defaults out of the way of DROP FUNCTION and bind them again after
/// the recreation. The reverse plan detaches the new defaults and binds the
/// original catalog expressions after restoring the old functions.
pub(super) fn plan_routine_defaults(plans: &mut [ChangeSqlPlan], live: &LiveSchema) {
    let mut defaults = BTreeMap::<(TableName, String), DefaultTransition<'_>>::new();
    for (index, plan) in plans.iter().enumerate() {
        if let Change::FunctionReplaced {
            from,
            recreate: true,
            ..
        } = &plan.change
            && let Some(dependents) = live.routine_defaults.get(&RoutineRef::live(from))
        {
            for default in dependents {
                if live.tables.contains_key(&default.table) {
                    defaults
                        .entry((default.table.clone(), default.column.clone()))
                        .or_insert_with(|| DefaultTransition {
                            original: &default.expression,
                            target: Some(default.expression.clone()),
                            first: index,
                            last: index,
                        })
                        .include(index);
                }
            }
        }
    }
    if defaults.is_empty() {
        return;
    }

    for plan in plans.iter() {
        match &plan.change {
            Change::DroppedTable { name } => defaults.retain(|(table, _), _| table != name),
            Change::DroppedColumn { table, column }
            | Change::ComputedExprChanged { table, column, .. } => {
                defaults.remove(&(table.clone(), column.clone()));
            }
            _ => {}
        }
    }

    for (index, plan) in plans.iter_mut().enumerate() {
        match &plan.change {
            Change::DefaultChanged {
                table, column, to, ..
            } => {
                if let Some(default) = defaults.get_mut(&(table.clone(), column.clone())) {
                    default.include(index);
                    default.target.clone_from(to);
                    plan.statements.clear();
                    plan.reversal = ReversalPlan::from(Vec::new());
                }
            }
            Change::TypeChanged { table, column, .. } => {
                if let Some(default) = defaults.get_mut(&(table.clone(), column.clone())) {
                    default.include(index);
                }
            }
            _ => {}
        }
    }

    let strategy = ProviderStrategy::new(DatabaseProvider::Postgres);
    for ((table, column), default) in defaults {
        let sql = |value| strategy.postgres_column_default_sql(&table, &column, value);
        let first = &mut plans[default.first];
        first.statements.insert(0, sql(None));
        first.reversal.append(sql(Some(default.original)));
        if let Some(target) = default.target.as_deref() {
            let last = &mut plans[default.last];
            last.statements.push(sql(Some(target)));
            last.reversal.prepend(sql(None));
        }
    }
}
