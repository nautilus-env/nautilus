use super::{DatabaseProvider, DdlGenerator};
use crate::live::model_table;
use crate::provider::{CreateIndex, ProviderStrategy};
use crate::utils::{default_index_name, disambiguated_identifier};
use nautilus_schema::ir::{ModelIr, SchemaIr};

/// Default names are scoped to a schema on PostgreSQL and to the database on
/// SQLite. The table/column separator can otherwise give two distinct
/// definitions the same name.
pub(crate) fn secondary_index_name(
    provider: DatabaseProvider,
    schema: &SchemaIr,
    model: &ModelIr,
    columns: &[String],
) -> String {
    let name = default_index_name(provider, &model.db_name, columns);
    if provider == DatabaseProvider::Mysql {
        return name;
    }
    let collision = schema.models.values().any(|other| {
        !other.is_ignored
            && !other.is_view
            && other.schema == model.schema
            && other.db_name != model.db_name
            && other.indexes.iter().any(|index| {
                let other_name = index.map.clone().unwrap_or_else(|| {
                    let columns = index
                        .fields
                        .iter()
                        .map(|field| {
                            other
                                .find_field(field)
                                .map_or_else(|| field.clone(), |field| field.db_name.clone())
                        })
                        .collect::<Vec<_>>();
                    default_index_name(provider, &other.db_name, &columns)
                });
                if provider == DatabaseProvider::Sqlite {
                    name.eq_ignore_ascii_case(&other_name)
                } else {
                    name == other_name
                }
            })
    });
    if collision {
        disambiguated_identifier(provider, &name, &format!("{}\0{name}", model.db_name))
    } else {
        name
    }
}

impl DdlGenerator {
    /// Generate standalone CREATE INDEX statements for the model's `@@index` declarations.
    ///
    /// Unique constraints are emitted inline in `generate_create_table`, so this
    /// only covers explicit secondary indexes.
    pub(crate) fn generate_create_indexes_for_model(
        &self,
        model: &ModelIr,
        schema: &SchemaIr,
    ) -> Vec<String> {
        let strategy = ProviderStrategy::new(self.provider);
        model
            .indexes
            .iter()
            .map(|idx| {
                let columns: Vec<String> = idx
                    .fields
                    .iter()
                    .map(|name| {
                        model
                            .find_field(name)
                            .map(|f| f.db_name.clone())
                            .unwrap_or_else(|| name.clone())
                    })
                    .collect();
                let index_name = idx.map.clone().unwrap_or_else(|| {
                    secondary_index_name(self.provider, schema, model, &columns)
                });
                strategy.create_index_sql(CreateIndex {
                    table: &model_table(model),
                    name: &index_name,
                    columns: &columns,
                    orders: &idx.orders,
                    unique: false,
                    kind: &idx.kind,
                    if_not_exists: true,
                    predicate: idx.predicate.as_deref(),
                })
            })
            .collect()
    }
}
