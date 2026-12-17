use crate::ddl::DatabaseProvider;
use crate::diff::Change;
use crate::live::LiveSchema;
use crate::plan::ReversalPlan;
use crate::provider::ProviderStrategy;
use nautilus_core::TableName;

mod columns;
mod indexes;
mod snapshot;
mod tables;

pub(crate) const MANUAL_REVERSAL: &str = "-- Cannot auto-reverse";

/// Builds best-effort down-SQL for a single [`Change`].
///
/// Reversal is deliberately partial: a destructive change carries only the
/// information needed to apply it forward, so arms that cannot be recovered
/// from the diff plus the live snapshot emit a comment placeholder rather than
/// SQL that would silently lose data.
pub(crate) struct ChangeReverser<'a> {
    provider: DatabaseProvider,
    strategy: ProviderStrategy,
    live: &'a LiveSchema,
}

impl<'a> ChangeReverser<'a> {
    pub(crate) fn new(provider: DatabaseProvider, live: &'a LiveSchema) -> Self {
        Self {
            provider,
            strategy: ProviderStrategy::new(provider),
            live,
        }
    }

    /// Reverse a change where the provider and live snapshot support it.
    /// Creating a schema has no reversal: it may contain unmanaged objects.
    pub(crate) fn reverse(&self, change: &Change) -> ReversalPlan {
        match change {
            Change::NewTable(model) => self.reverse_new_table(&crate::live::model_table(model)),
            Change::DroppedTable { name } => self.reverse_dropped_table(name),
            Change::PrimaryKeyChanged { table } => self.reverse_primary_key_change(table),

            Change::AddedColumn { table, field } => {
                self.reverse_added_column(table, &field.db_name)
            }
            Change::DroppedColumn { table, column } => self.reverse_dropped_column(table, column),
            Change::TypeChanged {
                table,
                column,
                from,
                ..
            } => self.reverse_type_change(table, column, from),
            Change::NullabilityChanged {
                table,
                column,
                now_required,
            } => self.reverse_nullability_change(table, column, *now_required),
            Change::DefaultChanged {
                table,
                column,
                from,
                ..
            } => self.reverse_default_change(table, column, from.as_deref()),
            Change::AutoIncrementChanged { table, column, .. } => {
                self.reverse_auto_increment_change(table, column)
            }
            Change::ComputedExprChanged { table, column, .. } => {
                cannot_reverse(format!("computed expression change: {}.{}", table, column))
            }

            Change::IndexAdded {
                table,
                columns,
                unique,
                index_name,
                ..
            } => self.reverse_index_added(table, columns, *unique, index_name.as_deref()),
            Change::IndexDropped {
                table,
                columns,
                unique,
                index_name,
                ..
            } => self.reverse_index_dropped(table, columns, *unique, index_name),

            Change::CheckChanged { table, column, .. } => {
                let target = match column {
                    Some(col) => format!("{}.{}", table, col),
                    None => table.to_string(),
                };
                cannot_reverse(format!("CHECK constraint change on {}", target))
            }
            Change::ForeignKeyAdded {
                table,
                constraint_name,
                ..
            } => self.reverse_foreign_key_added(table, constraint_name),
            Change::ForeignKeyDropped {
                table,
                constraint_name,
            } => cannot_reverse(format!(
                "DROP FOREIGN KEY {} on {}; restore manually",
                constraint_name, table
            )),
            Change::RowLevelSecurityChanged { table, from, to } => self
                .strategy
                .row_level_security_sql(table, *to, *from)
                .into(),
            Change::PolicyAdded { table, policy } => {
                vec![self.strategy.drop_policy_sql(table, &policy.name)].into()
            }
            Change::PolicyDropped { table, policy } => {
                vec![self.strategy.create_policy_sql(table, policy)].into()
            }
            Change::PolicyChanged { table, from, to } => {
                self.strategy.change_policy_sql(table, to, from).into()
            }
            Change::TriggerAdded { table, trigger } => {
                if self.live.external_tables.contains_key(table) {
                    crate::triggers::drop_external_trigger_sql(table, trigger).into()
                } else {
                    vec![crate::triggers::drop_trigger_sql(table, &trigger.name)].into()
                }
            }
            Change::TriggerDropped { table, trigger } => {
                crate::triggers::restore_trigger_sql(table, trigger).into()
            }
            Change::TriggerChanged {
                table,
                from,
                to,
                recreate: false,
            } => vec![crate::triggers::mode_sql(table, &to.name, from.mode)].into(),
            Change::TriggerChanged {
                table,
                from,
                to,
                recreate: true,
            } => {
                if self.live.external_tables.contains_key(table) {
                    return crate::triggers::or_replace(crate::triggers::restore_trigger_sql(
                        table, from,
                    ))
                    .into();
                }
                let mut statements = vec![crate::triggers::drop_trigger_sql(table, &to.name)];
                statements.extend(crate::triggers::restore_trigger_sql(table, from));
                statements.into()
            }
            Change::JobAdded { job } => vec![crate::jobs::unschedule_sql(&job.name)].into(),
            Change::JobDropped { job } => vec![crate::jobs::restore_job_sql(job, None)].into(),
            Change::JobChanged { from, to } => {
                vec![crate::jobs::restore_job_sql(from, Some(to.active))].into()
            }
            Change::PrivilegesChanged { table, from, to } => match from {
                Some(from) => self.strategy.privileges_sql(table, Some(to), from).into(),
                None => Vec::new().into(),
            },
            Change::SchemaUsageGranted { schema, roles } => {
                vec![self.strategy.revoke_schema_usage_sql(schema, roles)].into()
            }
            Change::DefaultPrivilegesRevoked { from } => {
                self.strategy.grant_default_privileges_sql(from).into()
            }

            Change::CreateCompositeType { name } | Change::CreateEnum { name, .. } => {
                self.reverse_user_type(|| vec![self.drop_type_sql(name)].into())
            }
            Change::DropCompositeType { name } | Change::AlterCompositeType { name, .. } => self
                .reverse_user_type(|| {
                    cannot_reverse(format!(
                        "composite type change for '{}'; restore manually",
                        name
                    ))
                }),
            Change::DropEnum { name } | Change::AlterEnum { name, .. } => {
                self.reverse_user_type(|| {
                    cannot_reverse(format!("enum type change for '{}'; restore manually", name))
                })
            }
            Change::CreateExtension { name, .. } => {
                self.reverse_user_type(|| vec![self.strategy.drop_extension_sql(name)].into())
            }
            Change::CreateSchema { .. } => {
                self.reverse_user_type(|| ReversalPlan::manual(Vec::new()))
            }
            Change::DropExtension { name } => self.reverse_user_type(|| {
                cannot_reverse(format!("extension drop for '{}'; reinstall manually", name))
            }),
            Change::RenameEnumLabels { name, renames } => self.reverse_user_type(|| {
                crate::enum_labels::rename_enum_labels_sql(name, &inverse_renames(renames)).into()
            }),
            Change::RelabelEnumColumn {
                table,
                column,
                list,
                renames,
            } => self.reverse_relabel_enum_column(table, column, *list, renames),

            Change::FunctionCreated { function } => vec![crate::functions::drop_sql(
                &crate::functions::RoutineRef::declared(function),
            )]
            .into(),
            Change::FunctionReplaced {
                from,
                recreate: false,
                ..
            } => vec![from.definition.trim_end().to_string()].into(),
            Change::FunctionReplaced {
                from,
                to,
                recreate: true,
            } => {
                let mut statements = vec![crate::functions::drop_sql(
                    &crate::functions::RoutineRef::declared(to),
                )];
                statements.extend(crate::functions::restore_sql(from));
                statements.into()
            }
            Change::FunctionDropped { function, .. } => {
                crate::functions::restore_sql(function).into()
            }
            Change::FunctionPrivilegesChanged { routine, from, to } => {
                crate::functions::execute_privileges_sql(routine, to, from).into()
            }
        }
    }

    /// Rewrite the labels back and, for a MySQL `ENUM`, restore the type the
    /// column had before.
    fn reverse_relabel_enum_column(
        &self,
        table: &TableName,
        column: &str,
        list: bool,
        renames: &[(String, String)],
    ) -> ReversalPlan {
        let inverse = inverse_renames(renames);
        let before = self
            .live
            .tables
            .get(table)
            .and_then(|t| t.columns.iter().find(|c| c.name == column))
            .map(|live_column| {
                let mut before = live_column.clone();
                crate::enum_labels::relabel_live_column(&mut before, self.provider, &inverse);
                before
            });
        match crate::enum_labels::relabel_column_sql(
            self.provider,
            table,
            column,
            list,
            &inverse,
            before.as_ref(),
        ) {
            Ok(statements) => statements.into(),
            Err(_) => missing_snapshot(format!("enum labels of {}.{}", table, column)),
        }
    }

    fn quote(&self, name: &str) -> String {
        self.provider.quote_identifier(name)
    }

    /// Quote a table in the statement's table position, qualifying it with its
    /// schema when it has one.
    fn quote_table(&self, table: &TableName) -> String {
        self.strategy.quote_table(table)
    }

    /// Run `build` only on providers with user-defined types; elsewhere the
    /// forward change was itself a no-op, so its reversal must be empty.
    fn reverse_user_type(&self, build: impl FnOnce() -> ReversalPlan) -> ReversalPlan {
        if self.strategy.supports_user_defined_types() {
            build()
        } else {
            Vec::new().into()
        }
    }

    fn drop_type_sql(&self, name: &str) -> String {
        self.strategy.drop_type_sql(name)
    }

    fn reverse_foreign_key_added(&self, table: &TableName, constraint_name: &str) -> ReversalPlan {
        match self.strategy.drop_foreign_key_sql(table, constraint_name) {
            Some(sql) => vec![sql].into(),
            None => cannot_reverse(format!("ADD FOREIGN KEY on SQLite: {}", constraint_name)),
        }
    }

    fn quote_all(&self, columns: &[String]) -> String {
        columns
            .iter()
            .map(|column| self.quote(column))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn cannot_reverse(detail: String) -> ReversalPlan {
    ReversalPlan::manual(vec![format!("{MANUAL_REVERSAL} {detail}")])
}

fn missing_snapshot(detail: String) -> ReversalPlan {
    ReversalPlan::manual(vec![format!(
        "{MANUAL_REVERSAL}: {} (no live snapshot)",
        detail
    )])
}

fn inverse_renames(renames: &[(String, String)]) -> Vec<(String, String)> {
    renames
        .iter()
        .rev()
        .map(|(from, to)| (to.clone(), from.clone()))
        .collect()
}
