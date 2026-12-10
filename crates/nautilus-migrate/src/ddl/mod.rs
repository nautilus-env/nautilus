use crate::error::Result;
use crate::live::model_table;
use crate::provider::ProviderStrategy;
use nautilus_core::TableName;
use nautilus_schema::ir::{
    DefaultValue, FieldIr, ModelIr, ResolvedFieldType, RowLevelSecurity, SchemaIr,
};

mod columns;
mod defaults;
pub(crate) mod indexes;
mod reset;
mod tables;
mod types;
mod user_types;

pub use crate::provider::DatabaseProvider;
pub(crate) use columns::generated_column_clause;
pub(crate) use defaults::is_sqlite_now;

/// Every model Nautilus manages, i.e. everything except `@@ignore`d and
/// `@@external` models and `view` blocks.
///
/// An ignored or external model names a table that exists but that Nautilus
/// neither creates nor drops; a view names a relation the database owns
/// outright. None may appear in any generated DDL.
pub(crate) fn managed_models(schema: &SchemaIr) -> Vec<&ModelIr> {
    schema
        .models
        .values()
        .filter(|model| !model.is_ignored && !model.is_external && !model.is_view)
        .collect()
}

/// Every field of `model` that maps to a column Nautilus manages.
///
/// Relation fields carry no column of their own, and `@ignore`d fields name a
/// column Nautilus neither creates nor alters.
pub(crate) fn managed_scalar_fields(model: &ModelIr) -> impl Iterator<Item = &FieldIr> {
    model.fields.iter().filter(|field| {
        !field.is_ignored && !matches!(field.field_type, ResolvedFieldType::Relation(_))
    })
}

/// Generates DDL (Data Definition Language) SQL from schema IR
pub struct DdlGenerator {
    provider: DatabaseProvider,
}

impl DdlGenerator {
    /// Create a new DDL generator
    pub fn new(provider: DatabaseProvider) -> Self {
        Self { provider }
    }

    /// Return the database provider this generator is configured for.
    pub fn provider(&self) -> DatabaseProvider {
        self.provider
    }

    /// Create managed tables in foreign-key dependency order, after their schemas,
    /// types and extensions; emit each table before its secondary indexes, and
    /// the row-level security policies, the triggers and the privileges of the
    /// datasource's `roles` once every table exists. A function or procedure
    /// comes before the tables when an expression of theirs names it, after
    /// them otherwise. The pg_cron jobs come last.
    pub fn generate_create_tables(&self, schema: &SchemaIr) -> Result<Vec<String>> {
        let mut statements = Vec::new();
        let strategy = ProviderStrategy::new(self.provider);

        if strategy.supports_user_defined_types() {
            if let Some(ds) = &schema.datasource {
                for declared in &ds.schemas {
                    statements.push(strategy.create_schema_sql(declared));
                }
                for ext in &ds.extensions {
                    statements.push(self.generate_create_extension(ext));
                }
            }
            for enum_def in schema.enums.values() {
                statements.push(self.generate_enum_type(enum_def));
            }
            for composite_type in schema.composite_types.values() {
                statements.push(self.generate_composite_type(composite_type)?);
            }
        }
        let all_models = managed_models(schema);
        let expressions: Vec<&str> = all_models
            .iter()
            .flat_map(|model| crate::functions::model_expressions(model))
            .collect();
        let (early, late): (Vec<_>, Vec<_>) = schema.functions.iter().partition(|function| {
            expressions
                .iter()
                .any(|expr| crate::functions::mentions(expr, &function.name))
        });
        if self.provider == DatabaseProvider::Postgres {
            statements.extend(self.generate_routines(schema, &early));
        }
        for model in crate::diff::topo_sort_models(&all_models) {
            statements.push(self.generate_create_table(model, schema)?);
            statements.extend(self.generate_create_indexes_for_model(model, schema));
            statements.extend(self.generate_row_level_security(model));
        }
        if self.provider == DatabaseProvider::Postgres {
            statements.extend(self.generate_routines(schema, &late));
            for model in &all_models {
                if model.rls.is_none() {
                    continue;
                }
                let table = model_table(model);
                statements.extend(
                    model
                        .policies
                        .iter()
                        .map(|policy| strategy.create_policy_sql(&table, policy)),
                );
            }
            for model in &all_models {
                let table = model_table(model);
                for trigger in &model.triggers {
                    statements.extend(crate::triggers::create_trigger_sql(&table, trigger));
                }
            }
            statements.extend(self.generate_privileges(schema, &all_models));
            statements.extend(schema.jobs.iter().map(crate::jobs::create_job_sql));
        }

        Ok(statements)
    }

    /// `CREATE` for each routine, a routine after those its body names, with the
    /// privileges it starts with.
    fn generate_routines(
        &self,
        schema: &SchemaIr,
        routines: &[&nautilus_schema::ir::FunctionIr],
    ) -> Vec<String> {
        let managed = schema
            .datasource
            .as_ref()
            .map(|datasource| datasource.roles.as_slice())
            .unwrap_or_default();
        let mut pending: Vec<&nautilus_schema::ir::FunctionIr> = routines.to_vec();
        let mut statements = Vec::new();
        while !pending.is_empty() {
            let next = pending
                .iter()
                .position(|function| {
                    !pending.iter().any(|other| {
                        other.name != function.name
                            && crate::functions::mentions(&function.body, &other.name)
                    })
                })
                .unwrap_or(0);
            let function = pending.remove(next);
            statements.push(crate::functions::create_sql(function, false));
            statements.extend(crate::functions::creation_privileges_sql(
                &crate::functions::RoutineRef::declared(function),
                managed,
                &function.execute,
                &[],
            ));
        }
        statements
    }

    /// The privileges the datasource's `roles` get on new tables, and `USAGE`
    /// on the declared schemas those tables live in.
    fn generate_privileges(&self, schema: &SchemaIr, models: &[&ModelIr]) -> Vec<String> {
        let roles = schema
            .datasource
            .as_ref()
            .map(|datasource| datasource.roles.as_slice())
            .unwrap_or_default();
        if roles.is_empty() {
            return Vec::new();
        }
        let strategy = ProviderStrategy::new(self.provider);
        let mut models = models.to_vec();
        models.sort_by_key(|model| model_table(model));
        let mut statements = Vec::new();
        let mut usage: std::collections::BTreeMap<&str, Vec<String>> = Default::default();
        for model in models {
            let declared = crate::privileges::declared_privileges(model, roles, false, None);
            statements.extend(strategy.privileges_sql(&model_table(model), None, &declared));
            if let Some(name) = &model.schema {
                let users = usage.entry(name).or_default();
                for role in roles.iter().filter(|role| declared.any_privilege(role)) {
                    if !users.contains(role) {
                        users.push(role.clone());
                    }
                }
            }
        }
        for (name, mut roles) in usage {
            if !roles.is_empty() {
                roles.sort();
                statements.push(strategy.grant_schema_usage_sql(name, &roles));
            }
        }
        statements
    }

    /// The statements that turn on the row-level security a new table's model
    /// declares with `@@rls`.
    pub(crate) fn generate_row_level_security(&self, model: &ModelIr) -> Vec<String> {
        let Some(rls) = model.rls else {
            return Vec::new();
        };
        ProviderStrategy::new(self.provider).row_level_security_sql(
            &model_table(model),
            RowLevelSecurity::default(),
            rls,
        )
    }

    /// Generate DROP TABLE statements for all models (in reverse dependency order)
    pub fn generate_drop_tables(&self, schema: &SchemaIr) -> Result<Vec<String>> {
        let mut statements = Vec::new();
        let strategy = ProviderStrategy::new(self.provider);
        let all_models = managed_models(schema);
        let sorted = crate::diff::topo_sort_models(&all_models);
        for model in sorted.into_iter().rev() {
            statements.push(strategy.drop_table_sql(&model_table(model), true));
        }

        if strategy.supports_user_defined_types() {
            for composite_type in schema.composite_types.values() {
                statements.push(strategy.drop_type_sql(&composite_type.db_name));
            }
            for enum_def in schema.enums.values() {
                statements.push(strategy.drop_type_sql(&enum_def.db_name));
            }
        }

        Ok(statements)
    }

    /// Quote an identifier for the target database
    pub(crate) fn quote_identifier(&self, name: &str) -> String {
        self.provider.quote_identifier(name)
    }

    /// Quote a table in the statement's table position, qualifying it with its
    /// schema when it has one.
    pub(crate) fn quote_table(&self, table: &TableName) -> String {
        ProviderStrategy::new(self.provider).quote_table(table)
    }

    /// Quote a PostgreSQL type identifier.
    ///
    /// We quote all emitted type names so mixed-case live types like
    /// `"PostStatus"` are addressed exactly as stored and never folded to
    /// `poststatus` by the SQL parser.
    fn quote_type_identifier(&self, name: &str) -> String {
        self.quote_identifier(name)
    }
}

/// Whether a field carries the `autoincrement()` default.
pub(crate) fn field_is_autoincrement(field: &FieldIr) -> bool {
    matches!(
        &field.default_value,
        Some(DefaultValue::Function(function)) if function.name == "autoincrement"
    )
}
