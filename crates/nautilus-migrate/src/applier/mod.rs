//! Diff applier — translates each [`Change`] into one or more SQL statements
//! that, when executed, bring the live database in sync with the target schema.
//!
//! Statements retain their dependency order. Transaction boundaries belong to
//! the executor: PostgreSQL enum additions may require a separate phase, while
//! MySQL DDL may commit implicitly. SQLite rebuilds need one transaction.

use crate::ddl::{DatabaseProvider, DdlGenerator};
use crate::diff::Change;
use crate::error::{MigrationError, Result};
use crate::live::LiveSchema;
use crate::plan::{ChangeSqlPlan, TransactionRequirement};
use crate::provider::{ProviderSqlPlan, ProviderStrategy};
use crate::reverse::ChangeReverser;
use nautilus_core::TableName;
use nautilus_schema::ir::{FieldIr, ModelIr, PostgresExtensionIr, SchemaIr};

mod columns;
mod constraints;
mod indexes;
mod sqlite;
mod tables;
mod user_types;

use constraints::AddForeignKey;
pub(crate) use sqlite::SQLITE_REBUILD_MARKER;

/// Translates schema [`Change`]s into executable SQL statements.
///
/// ```ignore
/// let applier = DiffApplier::new(provider, &ddl, &schema_ir, &live);
/// let changes = nautilus_migrate::order_changes_for_apply(&changes, &live);
/// let plans = changes
///     .iter()
///     .map(|c| applier.plan_for(c).unwrap())
///     .collect();
/// let plan = nautilus_migrate::ApplyPlan::from_changes(provider, plans);
/// ```
pub struct DiffApplier<'a> {
    provider: DatabaseProvider,
    ddl: &'a DdlGenerator,
    schema: &'a SchemaIr,
    live: &'a LiveSchema,
}

impl<'a> DiffApplier<'a> {
    /// Create a new applier.
    pub fn new(
        provider: DatabaseProvider,
        ddl: &'a DdlGenerator,
        schema: &'a SchemaIr,
        live: &'a LiveSchema,
    ) -> Self {
        Self {
            provider,
            ddl,
            schema,
            live,
        }
    }

    /// Generate SQL, transaction requirements and reversal metadata together.
    pub fn plan_for(&self, change: &Change) -> Result<ChangeSqlPlan> {
        let statements = self.sql_for(change)?;
        let transaction = match change {
            Change::AlterEnum {
                removed_variants,
                reordered: false,
                ..
            } if self.provider == DatabaseProvider::Postgres && removed_variants.is_empty() => {
                TransactionRequirement::Standalone
            }
            _ => TransactionRequirement::Shared,
        };
        Ok(ChangeSqlPlan {
            change: change.clone(),
            statements,
            transaction,
            reversal: ChangeReverser::new(self.provider, self.live).reverse(change),
        })
    }

    /// Generate SQL statement(s) for a single [`Change`].
    ///
    /// SQL-only compatibility API. Use [`Self::plan_for`] to retain transaction
    /// requirements without reclassifying the rendered text.
    pub fn sql_for(&self, change: &Change) -> Result<Vec<String>> {
        match change {
            Change::NewTable(model) => self.sql_create_table(model),
            Change::DroppedTable { name } => self.sql_drop_table(name),
            Change::PrimaryKeyChanged { table } => self.sql_alter_primary_key(table),

            Change::AddedColumn { table, field } => self.sql_add_column(table, field),
            Change::DroppedColumn { table, column } => self.sql_drop_column(table, column),
            Change::TypeChanged { table, column, .. } => self.sql_alter_column_type(table, column),
            Change::NullabilityChanged {
                table,
                column,
                now_required,
            } => self.sql_alter_column_nullability(table, column, *now_required),
            Change::DefaultChanged {
                table, column, to, ..
            } => self.sql_alter_column_default(table, column, to.as_deref()),
            Change::AutoIncrementChanged { table, column, .. } => {
                self.sql_alter_auto_increment(table, column)
            }
            Change::ComputedExprChanged { table, field, .. } => {
                self.sql_alter_computed_column(table, field)
            }

            Change::IndexAdded {
                table,
                columns,
                orders,
                unique,
                kind,
                index_name,
                predicate,
            } => {
                let name = index_name.clone().unwrap_or_else(|| {
                    crate::utils::default_index_name(self.provider, &table.name, columns)
                });
                self.sql_create_index(crate::provider::CreateIndex {
                    table,
                    name: &name,
                    columns,
                    orders,
                    unique: *unique,
                    kind,
                    if_not_exists: true,
                    predicate: predicate.as_deref(),
                })
            }
            Change::IndexDropped {
                table, index_name, ..
            } => self.sql_drop_index(table, index_name),

            Change::CheckChanged {
                table,
                column,
                from,
                to,
            } => self.sql_alter_check(table, column.as_deref(), from.as_deref(), to.as_deref()),
            Change::ForeignKeyAdded {
                table,
                constraint_name,
                columns,
                referenced_table,
                referenced_columns,
                on_delete,
                on_update,
            } => self.sql_add_foreign_key(AddForeignKey {
                table,
                constraint_name,
                columns,
                referenced_table,
                referenced_columns,
                on_delete: on_delete.as_deref(),
                on_update: on_update.as_deref(),
            }),
            Change::ForeignKeyDropped {
                table,
                constraint_name,
            } => self.sql_drop_foreign_key(table, constraint_name),
            Change::RowLevelSecurityChanged { table, from, to } => {
                Ok(self.strategy().row_level_security_sql(table, *from, *to))
            }
            Change::PolicyAdded { table, policy } => {
                Ok(vec![self.strategy().create_policy_sql(table, policy)])
            }
            Change::PolicyDropped { table, policy } => {
                Ok(vec![self.strategy().drop_policy_sql(table, &policy.name)])
            }
            Change::PolicyChanged { table, from, to } => {
                Ok(self.strategy().change_policy_sql(table, from, to))
            }
            Change::TriggerAdded { table, trigger } => {
                let statements = crate::triggers::create_trigger_sql(table, trigger);
                Ok(if self.external_trigger_table(table)? {
                    crate::triggers::or_replace(statements)
                } else {
                    statements
                })
            }
            Change::TriggerDropped { table, trigger } => {
                Ok(if self.external_trigger_table(table)? {
                    crate::triggers::drop_external_trigger_sql(table, &trigger.trigger)
                } else {
                    vec![crate::triggers::drop_trigger_sql(
                        table,
                        &trigger.trigger.name,
                    )]
                })
            }
            Change::TriggerChanged {
                table,
                from,
                to,
                recreate,
            } => Ok(if self.external_trigger_table(table)? && *recreate {
                crate::triggers::or_replace(crate::triggers::create_trigger_sql(table, to))
            } else {
                crate::triggers::change_trigger_sql(table, from, to, *recreate)
            }),
            Change::JobAdded { job } => Ok(vec![crate::jobs::create_job_sql(job)]),
            Change::JobDropped { job } => Ok(vec![crate::jobs::unschedule_sql(
                job.name.as_deref().unwrap_or_default(),
            )]),
            Change::JobChanged { from, to } => Ok(vec![crate::jobs::change_job_sql(from, to)]),
            Change::PrivilegesChanged { table, from, to } => {
                Ok(self.strategy().privileges_sql(table, from.as_ref(), to))
            }
            Change::SchemaUsageGranted { schema, roles } => {
                Ok(vec![self.strategy().grant_schema_usage_sql(schema, roles)])
            }
            Change::DefaultPrivilegesRevoked { from } => {
                Ok(vec![self.strategy().revoke_default_privileges_sql(from)])
            }

            Change::CreateSchema { name } => {
                self.sql_for_user_type(|this| Ok(vec![this.strategy().create_schema_sql(name)]))
            }

            Change::CreateCompositeType { name } => {
                self.sql_for_user_type(|this| this.sql_create_composite_type(name))
            }
            Change::DropCompositeType { name } => {
                self.sql_for_user_type(|this| Ok(vec![this.sql_drop_type(name)]))
            }
            Change::AlterCompositeType {
                name,
                added_fields,
                dropped_fields,
                type_changed_fields,
            } => self.sql_for_user_type(|this| {
                Ok(this.sql_alter_composite_type(
                    name,
                    added_fields,
                    dropped_fields,
                    type_changed_fields,
                ))
            }),
            Change::CreateEnum { name, variants } => {
                self.sql_for_user_type(|this| Ok(vec![this.sql_create_enum(name, variants)]))
            }
            Change::DropEnum { name } => {
                self.sql_for_user_type(|this| Ok(vec![this.sql_drop_type(name)]))
            }
            Change::AlterEnum {
                name,
                added_variants,
                removed_variants,
                reordered,
            } => self.sql_for_user_type(|this| {
                this.sql_alter_enum(name, added_variants, removed_variants, *reordered)
            }),
            Change::RenameEnumLabels { name, renames } => self.sql_for_user_type(|_| {
                Ok(crate::enum_labels::rename_enum_labels_sql(name, renames))
            }),
            Change::RelabelEnumColumn {
                table,
                column,
                list,
                renames,
            } => crate::enum_labels::relabel_column_sql(
                self.provider,
                table,
                column,
                *list,
                renames,
                self.live_column(table, column),
            ),

            Change::CreateExtension { name, schema } => self.sql_for_user_type(|this| {
                let ext = PostgresExtensionIr {
                    name: name.clone(),
                    schema: schema.clone(),
                };
                Ok(vec![this.ddl.generate_create_extension(&ext)])
            }),
            Change::DropExtension { name } => {
                self.sql_for_user_type(|this| Ok(vec![this.ddl.generate_drop_extension(name)]))
            }

            Change::FunctionCreated { function } => Ok(self.sql_create_routine(function, &[])),
            Change::FunctionReplaced {
                to,
                recreate: false,
                ..
            } => Ok(vec![crate::functions::create_sql(to, true)]),
            Change::FunctionReplaced {
                from,
                to,
                recreate: true,
            } => {
                let mut statements = vec![crate::functions::drop_sql(
                    &crate::functions::RoutineRef::live(from),
                )];
                statements.extend(self.sql_create_routine(to, &from.executors));
                Ok(statements)
            }
            Change::FunctionDropped { function, .. } => Ok(vec![crate::functions::drop_sql(
                &crate::functions::RoutineRef::live(function),
            )]),
            Change::FunctionPrivilegesChanged { routine, from, to } => {
                Ok(crate::functions::execute_privileges_sql(routine, from, to))
            }
        }
    }

    /// `CREATE` for `function` and the privileges it starts with: `EXECUTE`
    /// for its `#[execute]` roles, and for the roles in `restore` the
    /// datasource does not manage.
    fn sql_create_routine(
        &self,
        function: &nautilus_schema::ir::FunctionIr,
        restore: &[String],
    ) -> Vec<String> {
        let managed = self
            .schema
            .datasource
            .as_ref()
            .map(|datasource| datasource.roles.as_slice())
            .unwrap_or_default();
        let mut statements = vec![crate::functions::create_sql(function, false)];
        statements.extend(crate::functions::creation_privileges_sql(
            &crate::functions::RoutineRef::declared(function),
            managed,
            &function.execute,
            restore,
        ));
        statements
    }

    /// Run `build` only when the provider supports user-defined types and
    /// extensions; otherwise the change is a silent no-op.
    fn sql_for_user_type<F>(&self, build: F) -> Result<Vec<String>>
    where
        F: FnOnce(&Self) -> Result<Vec<String>>,
    {
        if !self.strategy().supports_user_defined_types() {
            return Ok(vec![]);
        }
        build(self)
    }

    /// Whether `table` belongs to an `@@external` model, whose triggers take
    /// the statements that need no more than `TRIGGER` on it. Fails, before
    /// any statement runs, when the role lacks even that.
    fn external_trigger_table(&self, table: &TableName) -> Result<bool> {
        match self.live.external_tables.get(table) {
            None => Ok(false),
            Some(true) => Ok(true),
            Some(false) => Err(MigrationError::ValidationError(format!(
                "Cannot change the triggers of table {table}: it does not exist, or the role \
                 db push connects as lacks the TRIGGER privilege on it"
            ))),
        }
    }

    fn strategy(&self) -> ProviderStrategy {
        ProviderStrategy::new(self.provider)
    }

    /// Quote an identifier for the target provider.
    fn q(&self, name: &str) -> String {
        self.provider.quote_identifier(name)
    }

    /// Quote a table in the statement's table position, qualifying it with its
    /// schema when it has one.
    fn q_table(&self, table: &TableName) -> String {
        self.strategy().quote_table(table)
    }

    fn materialize_provider_plan(
        &self,
        table: &TableName,
        plan: ProviderSqlPlan,
    ) -> Result<Vec<String>> {
        match plan {
            ProviderSqlPlan::Statements(stmts) => Ok(stmts),
            ProviderSqlPlan::RequiresTableRebuild => self.sqlite_rebuild(table),
        }
    }

    /// Find a [`FieldIr`] by table DB-name and column DB-name.
    fn find_field(&self, table: &TableName, column: &str) -> Result<&FieldIr> {
        let model = self.find_model(table)?;
        model
            .fields
            .iter()
            .find(|f| f.db_name == column)
            .ok_or_else(|| MigrationError::Other(format!("Field not found: {}.{}", table, column)))
    }

    fn live_column(&self, table: &TableName, column: &str) -> Option<&crate::live::LiveColumn> {
        self.live
            .tables
            .get(table)?
            .columns
            .iter()
            .find(|c| c.name == column)
    }

    /// Find a [`ModelIr`] by table DB-name.
    fn find_model(&self, table: &TableName) -> Result<&ModelIr> {
        self.schema
            .models
            .values()
            .find(|m| crate::live::model_table(m) == *table)
            .ok_or_else(|| MigrationError::Other(format!("Model not found for table: {}", table)))
    }
}
