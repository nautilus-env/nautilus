//! Probes for stored composites that cannot satisfy the target schema.

use nautilus_schema::ir::{ResolvedFieldType, SchemaIr};

use crate::ddl::{DatabaseProvider, DdlGenerator, managed_models, managed_scalar_fields};
use crate::error::Result;
use crate::live::{LiveSchema, model_table};
use crate::normalize::types::column_types_match;

pub(crate) struct RequiredCompositeProbe {
    pub(crate) sql: String,
    pub(crate) json_paths: Vec<String>,
    pub(crate) location: String,
    pub(crate) required: String,
}

pub(crate) fn required_composite_probes(
    provider: DatabaseProvider,
    live: &LiveSchema,
    schema: &SchemaIr,
) -> Result<Vec<RequiredCompositeProbe>> {
    let ddl = DdlGenerator::new(provider);
    let mut probes = Vec::new();
    for model in managed_models(schema) {
        let table_name = model_table(model);
        let Some(table) = live.tables.get(&table_name) else {
            continue;
        };
        for field in managed_scalar_fields(model) {
            let ResolvedFieldType::CompositeType { type_name, db_name } = &field.field_type else {
                continue;
            };
            let Some(composite) = schema.composite_types.get(type_name) else {
                continue;
            };
            let required: Vec<_> = composite
                .fields
                .iter()
                .filter(|field| field.is_required)
                .collect();
            if required.is_empty() {
                continue;
            }
            let Some(column) = table
                .columns
                .iter()
                .find(|column| column.name == field.db_name)
            else {
                continue;
            };
            if !column_types_match(provider, &column.col_type, &ddl.column_type_sql(field)?) {
                continue;
            }

            let column = format!("source.{}", ddl.quote_identifier(&field.db_name));
            let predicate = match provider {
                DatabaseProvider::Postgres => {
                    let Some(native) = live.composite_types.get(db_name) else {
                        continue;
                    };
                    let record = if field.is_array {
                        "items.item"
                    } else {
                        &column
                    };
                    let missing = if required.iter().any(|field| {
                        !native
                            .fields
                            .iter()
                            .any(|stored| stored.name == field.db_name)
                    }) {
                        String::from("TRUE")
                    } else {
                        required
                            .iter()
                            .map(|field| {
                                format!(
                                    "({record}).{} IS NULL",
                                    ddl.quote_identifier(&field.db_name)
                                )
                            })
                            .collect::<Vec<_>>()
                            .join(" OR ")
                    };
                    let invalid = format!("{record} IS DISTINCT FROM NULL AND ({missing})");
                    if field.is_array {
                        format!(
                            "EXISTS (SELECT 1 FROM (SELECT unnest({column}) AS item) AS items WHERE {invalid})"
                        )
                    } else {
                        invalid
                    }
                }
                DatabaseProvider::Sqlite => {
                    let value = if field.is_array {
                        "item.value"
                    } else {
                        &column
                    };
                    let missing = required
                        .iter()
                        .map(|_| format!("COALESCE(json_type({value}, ?), 'null') = 'null'"))
                        .collect::<Vec<_>>()
                        .join(" OR ");
                    let invalid = if field.is_array {
                        format!(
                            "CASE json_type({column}) WHEN 'null' THEN 0 WHEN 'array' THEN \
                            EXISTS (SELECT 1 FROM json_each({column}) AS item WHERE CASE item.type \
                                WHEN 'null' THEN 0 WHEN 'object' THEN {missing} ELSE 1 END) ELSE 1 END"
                        )
                    } else {
                        format!("json_type({column}) <> 'null' AND ({missing})")
                    };
                    format!(
                        "CASE WHEN json_valid({column}) THEN {invalid} ELSE {column} IS NOT NULL END"
                    )
                }
                DatabaseProvider::Mysql => {
                    let value = if field.is_array {
                        "item.document"
                    } else {
                        &column
                    };
                    let missing = required
                        .iter()
                        .map(|_| {
                            format!(
                                "COALESCE(JSON_TYPE(JSON_EXTRACT({value}, ?)), 'NULL') = 'NULL'"
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(" OR ");
                    if field.is_array {
                        format!(
                            "JSON_TYPE({column}) NOT IN ('NULL', 'ARRAY') OR EXISTS (SELECT 1 FROM \
                            JSON_TABLE({column}, '$[*]' COLUMNS(document JSON PATH '$')) AS item \
                            WHERE item.document IS NOT NULL AND JSON_TYPE(item.document) <> 'NULL' AND ({missing}))"
                        )
                    } else {
                        format!("JSON_TYPE({column}) <> 'NULL' AND ({missing})")
                    }
                }
            };
            probes.push(RequiredCompositeProbe {
                sql: format!(
                    "SELECT 1 FROM {} AS source WHERE {predicate} LIMIT 1",
                    ddl.quote_table(&table_name)
                ),
                json_paths: if provider == DatabaseProvider::Postgres {
                    Vec::new()
                } else {
                    required
                        .iter()
                        .map(|field| format!("$.\"{}\"", field.logical_name))
                        .collect()
                },
                location: format!("{}.{}", model.logical_name, field.logical_name),
                required: required
                    .iter()
                    .map(|field| field.logical_name.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
            });
        }
    }
    Ok(probes)
}
