//! Privileges of the datasource's `roles`: on every managed table they are
//! exactly what the model's `@@grant`s give, and a role with a privilege on a
//! table may use its schema.

use std::collections::{BTreeMap, BTreeSet};

use nautilus_schema::ir::{ResolvedFieldType, SchemaIr};

use super::DiffAccumulator;
use crate::change::Change;
use crate::ddl::DatabaseProvider;
use crate::live::{LiveSchema, model_table};
use crate::privileges::declared_privileges;

impl DiffAccumulator {
    /// Emit a privilege change for every managed table, join tables and new
    /// tables included, whose roles' privileges differ from the declared ones,
    /// and the schema `USAGE` those roles lack. Nothing without `roles`.
    pub(super) fn diff_privileges(&mut self, live: &LiveSchema, target: &SchemaIr) {
        if self.provider != DatabaseProvider::Postgres {
            return;
        }
        let Some(roles) = target
            .datasource
            .as_ref()
            .map(|datasource| &datasource.roles)
            .filter(|roles| !roles.is_empty())
        else {
            return;
        };
        let inspected = live.privileges.as_ref();
        let maintain = inspected.is_some_and(|privileges| privileges.maintain);
        let mut missing_usage: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

        let mut models = crate::ddl::managed_models(target);
        models.sort_by_key(|model| model_table(model));
        for model in models {
            let table = model_table(model);
            let live_table = inspected.and_then(|privileges| privileges.tables.get(&table));
            let to = declared_privileges(model, roles, maintain, live_table);

            if let Some(inspected) = inspected {
                let schema = model
                    .schema
                    .clone()
                    .unwrap_or_else(|| inspected.default_schema.clone());
                for role in roles.iter().filter(|role| to.any_privilege(role)) {
                    let usable = inspected
                        .schema_usage
                        .get(&schema)
                        .is_some_and(|users| users.contains(role));
                    if !usable {
                        missing_usage
                            .entry(schema.clone())
                            .or_default()
                            .insert(role.clone());
                    }
                }
            }

            let from = if live.tables.contains_key(&table) {
                let Some(live_table) = live_table else {
                    continue;
                };
                let columns: BTreeSet<&str> = model
                    .fields
                    .iter()
                    .filter(|field| !matches!(field.field_type, ResolvedFieldType::Relation(_)))
                    .map(|field| field.db_name.as_str())
                    .collect();
                let from = live_table.restricted_to(&to, &columns);
                if from == to {
                    continue;
                }
                Some(from)
            } else {
                None
            };
            self.changes
                .push(Change::PrivilegesChanged { table, from, to });
        }

        for (schema, roles) in missing_usage {
            self.changes.push(Change::SchemaUsageGranted {
                schema,
                roles: roles.into_iter().collect(),
            });
        }

        if target
            .datasource
            .as_ref()
            .is_some_and(|datasource| datasource.manage_default_privileges)
        {
            for from in &live.default_privileges {
                self.changes
                    .push(Change::DefaultPrivilegesRevoked { from: from.clone() });
            }
        }
    }
}
