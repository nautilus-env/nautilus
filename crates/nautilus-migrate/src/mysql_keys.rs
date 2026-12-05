//! Index size preflight for MySQL, using the charset and engine of the target.

use nautilus_schema::ir::{BasicIndexType, IndexKind, ResolvedFieldType, ScalarType, SchemaIr};

use crate::ddl::{DatabaseProvider, DdlGenerator, managed_models};
use crate::error::{MigrationError, Result};
use crate::live::{LiveSchema, model_table};
use crate::normalize::types::column_types_match;

/// Check declared MySQL keys against the inspected database. When rebuilding
/// tables, use the database defaults that the new tables will inherit.
pub fn check_mysql_key_widths(live: &LiveSchema, schema: &SchemaIr, rebuild: bool) -> Result<()> {
    let Some(limits) = &live.mysql_key_limits else {
        return Ok(());
    };
    let ddl = DdlGenerator::new(DatabaseProvider::Mysql);
    for model in managed_models(schema) {
        let name = model_table(model);
        let table_limits = limits.tables.get(&name).filter(|_| !rebuild);
        let table = live.tables.get(&name).filter(|_| !rebuild);
        let limit = table_limits.map_or(limits.default_key_bytes, |table| table.key_bytes);
        let table_width = table_limits.map_or(limits.default_character_width, |table| {
            table.character_width
        });
        let keys = std::iter::once(("primary key", model.primary_key.fields()))
            .chain(model.unique_constraints.iter().map(|key| {
                (
                    "unique key",
                    key.fields.iter().map(String::as_str).collect(),
                )
            }))
            .chain(
                model
                    .indexes
                    .iter()
                    .filter(|index| {
                        !matches!(index.kind, IndexKind::Basic(BasicIndexType::FullText))
                    })
                    .map(|index| ("index", index.fields.iter().map(String::as_str).collect())),
            );

        for (kind, fields) in keys {
            let mut size = 0u64;
            for name in &fields {
                let Some(field) = model.find_field(name) else {
                    continue;
                };
                let width = if let Some(column) = table.and_then(|table| {
                    table
                        .columns
                        .iter()
                        .find(|column| column.name == field.db_name)
                }) && column_types_match(
                    DatabaseProvider::Mysql,
                    &column.col_type,
                    &ddl.column_type_sql(field)?,
                ) {
                    table_limits
                        .and_then(|table| table.column_widths.get(&field.db_name))
                        .copied()
                        .unwrap_or(table_width)
                } else {
                    table_width
                };
                size += key_field_bytes(&field.field_type, width);
            }
            if size > u64::from(limit) {
                return Err(MigrationError::ValidationError(format!(
                    "MySQL {kind} on {}({}) needs at least {size} bytes, above the {limit}-byte limit for its storage engine and character set",
                    model.logical_name,
                    fields.join(", "),
                )));
            }
        }
    }
    Ok(())
}

fn key_field_bytes(field_type: &ResolvedFieldType, width: u32) -> u64 {
    let width = u64::from(width);
    match field_type {
        ResolvedFieldType::Scalar(ScalarType::String) => 255 * width,
        ResolvedFieldType::Scalar(ScalarType::Char { length } | ScalarType::VarChar { length }) => {
            u64::from(*length) * width
        }
        ResolvedFieldType::Scalar(ScalarType::Uuid) => 36 * width,
        ResolvedFieldType::Scalar(ScalarType::Boolean) => 1,
        ResolvedFieldType::Scalar(ScalarType::SmallInt) => 2,
        ResolvedFieldType::Scalar(ScalarType::Int | ScalarType::Float4) => 4,
        ResolvedFieldType::Scalar(ScalarType::BigInt | ScalarType::Float) => 8,
        // A lower bound suffices to reject an index that cannot fit.
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live::MysqlKeyLimits;

    #[test]
    fn mysql_key_preflight_uses_the_target_charset_and_skips_fulltext() {
        let schema = |index| {
            nautilus_schema::validate_schema_source(&format!(
                r#"
datasource db {{ provider = "mysql" url = "mysql://localhost/app" }}
model Example {{ id Int @id a String b String c String d String {index} }}
"#
            ))
            .unwrap()
            .ir
        };
        let live = |width| LiveSchema {
            mysql_key_limits: Some(MysqlKeyLimits {
                default_character_width: width,
                default_key_bytes: 3072,
                tables: Default::default(),
            }),
            ..LiveSchema::default()
        };
        for constraint in ["@@index([a, b, c, d])", "@@unique([a, b, c, d])"] {
            let schema = schema(constraint);
            let error = check_mysql_key_widths(&live(4), &schema, true).unwrap_err();
            assert!(error.to_string().contains("4080 bytes"), "{error}");
            check_mysql_key_widths(&live(1), &schema, true).unwrap();
        }
        check_mysql_key_widths(
            &live(4),
            &schema("@@index([a, b, c, d], type: FullText)"),
            true,
        )
        .unwrap();
    }
}
