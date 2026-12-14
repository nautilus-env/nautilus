use std::collections::HashMap;

use super::{SchemaInspector, group_mysql_foreign_keys};
use crate::error::{MigrationError, Result};
use crate::live::{
    ComputedKind, LiveColumn, LiveIndex, LiveIndexKind, LiveSchema, LiveTable, MysqlKeyLimits,
    MysqlTableKeyLimits,
};
use crate::normalize::predicates::{
    normalize_mysql_check_expr, normalize_provider_check_expr, unescape_mysql_expression,
};
use crate::normalize::types::normalize_mysql_type;
use crate::provider::DatabaseProvider;
use crate::utils::is_one_string_literal;
use nautilus_core::TableName;
use nautilus_schema::ir::{BasicIndexType, IndexColumnOrder, SortOrder};

impl SchemaInspector {
    pub(super) async fn inspect_mysql(
        &self,
        reset: Option<&nautilus_schema::ir::SchemaIr>,
    ) -> Result<LiveSchema> {
        use sqlx::Row as _;

        let pool = sqlx::MySqlPool::connect(&self.url)
            .await
            .map_err(|e| MigrationError::Database(format!("MySQL connection failed: {e}")))?;

        let table_rows = sqlx::query(
            "SELECT CAST(table_name AS CHAR) AS table_name \
             FROM information_schema.tables \
             WHERE table_schema = DATABASE() \
               AND table_type   = 'BASE TABLE' \
             ORDER BY table_name",
        )
        .fetch_all(&pool)
        .await
        .map_err(|e| MigrationError::Database(e.to_string()))?;

        let table_names: Vec<String> = table_rows
            .into_iter()
            .map(|r| r.try_get::<String, _>("table_name"))
            .collect::<std::result::Result<_, _>>()
            .map_err(|e| MigrationError::Database(e.to_string()))?;

        let table_names: Vec<String> = table_names
            .into_iter()
            .filter(|table_name| !table_name.starts_with("_nautilus_"))
            .collect();

        let view_rows = sqlx::query(
            "SELECT CAST(table_name AS CHAR) AS table_name              FROM information_schema.tables              WHERE table_schema = DATABASE()                AND table_type   = 'VIEW'              ORDER BY table_name",
        )
        .fetch_all(&pool)
        .await
        .map_err(|e| MigrationError::Database(e.to_string()))?;

        let view_names: Vec<String> = view_rows
            .into_iter()
            .map(|r| r.try_get::<String, _>("table_name"))
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| MigrationError::Database(e.to_string()))?
            .into_iter()
            .filter(|view_name| !view_name.starts_with("_nautilus_"))
            .collect();

        // Group shared metadata once so `db pull`/`db push` do not re-query
        // `information_schema` for every single table.
        let mut columns_by_table = split_mysql_rows_by_table(
            sqlx::query(
                "SELECT CAST(table_name            AS CHAR) AS table_name, \
                        CAST(column_name           AS CHAR) AS column_name, \
                        CAST(column_type           AS CHAR) AS column_type, \
                        CAST(is_nullable           AS CHAR) AS is_nullable, \
                        CAST(column_default        AS CHAR) AS column_default, \
                        CAST(generation_expression AS CHAR) AS generation_expression, \
                        CAST(extra                 AS CHAR) AS extra, \
                        CAST(charsets.maxlen     AS SIGNED) AS character_width \
                 FROM information_schema.columns \
                 LEFT JOIN information_schema.character_sets AS charsets USING (character_set_name) \
                 WHERE table_schema = DATABASE() \
                 ORDER BY table_name, ordinal_position",
            )
            .fetch_all(&pool)
            .await
            .map_err(|e| MigrationError::Database(e.to_string()))?,
            "column metadata",
        )?;

        let mut indexes_by_table = split_mysql_rows_by_table(
            sqlx::query(
                "SELECT CAST(table_name  AS CHAR) AS table_name, \
                        CAST(index_name  AS CHAR) AS index_name, \
                        CAST(column_name AS CHAR) AS column_name, \
                        non_unique                AS non_unique, \
                        seq_in_index              AS seq_in_index, \
                        CAST(index_type  AS CHAR) AS index_type, \
                        CAST(`collation` AS CHAR) AS sort_order \
                 FROM information_schema.statistics \
                 WHERE table_schema = DATABASE() \
                 ORDER BY table_name, index_name, seq_in_index",
            )
            .fetch_all(&pool)
            .await
            .map_err(|e| MigrationError::Database(e.to_string()))?,
            "index metadata",
        )?;

        let mut foreign_keys_by_table = split_mysql_rows_by_table(
            sqlx::query(
                "SELECT \
                     CAST(kcu.table_name             AS CHAR) AS table_name, \
                     CAST(kcu.constraint_name        AS CHAR) AS constraint_name, \
                     CAST(kcu.column_name            AS CHAR) AS column_name, \
                     CAST(kcu.referenced_table_name  AS CHAR) AS referenced_table_name, \
                     CAST(kcu.referenced_column_name AS CHAR) AS referenced_column_name, \
                     CAST(rc.delete_rule             AS CHAR) AS delete_rule, \
                     CAST(rc.update_rule             AS CHAR) AS update_rule \
                 FROM information_schema.key_column_usage kcu \
                 JOIN information_schema.referential_constraints rc \
                   ON kcu.constraint_name   = rc.constraint_name \
                  AND kcu.constraint_schema = rc.constraint_schema \
                 WHERE kcu.table_schema = DATABASE() \
                   AND kcu.referenced_table_name IS NOT NULL \
                 ORDER BY kcu.table_name, kcu.constraint_name, kcu.ordinal_position",
            )
            .fetch_all(&pool)
            .await
            .map_err(|e| MigrationError::Database(e.to_string()))?,
            "foreign key metadata",
        )?;

        let mut checks_by_table = split_mysql_rows_by_table(
            sqlx::query(
                "SELECT CAST(tc.table_name      AS CHAR) AS table_name, \
                        CAST(tc.constraint_name AS CHAR) AS constraint_name, \
                        CAST(cc.check_clause    AS CHAR) AS check_clause \
                 FROM information_schema.table_constraints tc \
                 JOIN information_schema.check_constraints cc \
                   ON cc.constraint_schema = tc.constraint_schema \
                  AND cc.constraint_name   = tc.constraint_name \
                 WHERE tc.table_schema     = DATABASE() \
                   AND tc.constraint_type  = 'CHECK' \
                 ORDER BY tc.table_name, tc.constraint_name",
            )
            .fetch_all(&pool)
            .await
            .map_err(|e| MigrationError::Database(e.to_string()))?,
            "CHECK constraints",
        )?;

        let mut live = LiveSchema {
            mysql_key_limits: read_key_limits(&pool).await?,
            ..LiveSchema::default()
        };

        for table_name in table_names {
            let col_rows = columns_by_table.remove(&table_name).unwrap_or_default();
            let mut columns = build_mysql_columns(&col_rows)?;
            if let Some(limits) = &mut live.mysql_key_limits
                && let Some(table) = limits.tables.get_mut(&TableName::new(table_name.clone()))
            {
                for row in &col_rows {
                    if let Some(width) = row.try_get::<Option<i64>, _>("character_width")? {
                        table
                            .column_widths
                            .insert(row.try_get("column_name")?, width as u32);
                    }
                }
            }

            let stat_rows = indexes_by_table.remove(&table_name).unwrap_or_default();

            let mut primary_key = Vec::new();
            let mut idx_order = Vec::new();
            let mut idx_map = std::collections::HashMap::new();

            for row in &stat_rows {
                let index_name: String = row
                    .try_get("index_name")
                    .map_err(|e| MigrationError::Database(e.to_string()))?;
                let col_name: String = row
                    .try_get("column_name")
                    .map_err(|e| MigrationError::Database(e.to_string()))?;
                let non_unique: i8 = row
                    .try_get("non_unique")
                    .map_err(|e| MigrationError::Database(e.to_string()))?;
                let index_type: String = row
                    .try_get("index_type")
                    .map_err(|e| MigrationError::Database(e.to_string()))?;
                let sort_order: Option<String> = row
                    .try_get("sort_order")
                    .map_err(|e| MigrationError::Database(e.to_string()))?;
                let order = IndexColumnOrder {
                    sort: if sort_order.as_deref() == Some("D") {
                        SortOrder::Desc
                    } else {
                        SortOrder::Asc
                    },
                    nulls: None,
                };

                if index_name == "PRIMARY" {
                    primary_key.push(col_name);
                    continue;
                }

                if !idx_map.contains_key(&index_name) {
                    idx_order.push(index_name.clone());
                    idx_map.insert(
                        index_name.clone(),
                        (non_unique == 0, index_type, Vec::new(), Vec::new()),
                    );
                }
                let entry = idx_map.get_mut(&index_name).unwrap();
                entry.2.push(col_name);
                entry.3.push(order);
            }

            let indexes: Vec<LiveIndex> = idx_order
                .into_iter()
                .filter_map(|name| {
                    idx_map
                        .remove(&name)
                        .map(|(unique, method, columns, orders)| {
                            let lower = method.to_lowercase();
                            let kind = match lower.parse::<BasicIndexType>() {
                                Ok(b) => LiveIndexKind::Basic(b),
                                Err(_) => LiveIndexKind::Unknown(Some(lower)),
                            };
                            LiveIndex {
                                name,
                                columns,
                                orders,
                                unique,
                                kind,
                                predicate: None,
                            }
                        })
                })
                .collect();

            let fk_rows = foreign_keys_by_table
                .remove(&table_name)
                .unwrap_or_default();
            let check_rows = checks_by_table.remove(&table_name).unwrap_or_default();

            let mut table_check_constraints = Vec::new();
            let mut table_check_names = HashMap::new();
            let mut column_check_map = std::collections::HashMap::new();
            let column_names: HashMap<String, &str> = columns
                .iter()
                .map(|column| {
                    (
                        crate::provider::column_check_constraint_name(
                            DatabaseProvider::Mysql,
                            &table_name,
                            &column.name,
                        ),
                        column.name.as_str(),
                    )
                })
                .collect();

            for row in &check_rows {
                let con_name: String = row
                    .try_get("constraint_name")
                    .map_err(|e| MigrationError::Database(e.to_string()))?;
                let check_clause: String = row
                    .try_get("check_clause")
                    .map_err(|e| MigrationError::Database(e.to_string()))?;

                let expr = normalize_mysql_check_expr(&check_clause);
                if let Some(col) = column_names.get(&con_name) {
                    column_check_map.insert((*col).to_string(), expr);
                } else {
                    table_check_names.insert(
                        normalize_provider_check_expr(&expr, DatabaseProvider::Mysql),
                        con_name,
                    );
                    table_check_constraints.push(expr);
                }
            }

            for col in &mut columns {
                if let Some(expr) = column_check_map.get(&col.name) {
                    col.check_expr = Some(expr.clone());
                }
            }

            if !table_check_names.is_empty() {
                live.check_constraint_names
                    .insert(TableName::new(table_name.clone()), table_check_names);
            }
            live.tables.insert(
                TableName::new(table_name.clone()),
                LiveTable {
                    name: TableName::new(table_name),
                    columns,
                    primary_key,
                    indexes,
                    check_constraints: table_check_constraints,
                    foreign_keys: group_mysql_foreign_keys(fk_rows),
                },
            );
        }

        for view_name in view_names {
            let col_rows = columns_by_table.remove(&view_name).unwrap_or_default();
            let mut columns = build_mysql_columns(&col_rows)?;
            for column in &mut columns {
                column.default_value = None;
                column.generated_expr = None;
                column.computed_kind = None;
                column.check_expr = None;
                column.auto_increment = false;
            }
            live.views.insert(
                TableName::new(view_name.clone()),
                LiveTable {
                    name: TableName::new(view_name),
                    columns,
                    primary_key: Vec::new(),
                    indexes: Vec::new(),
                    check_constraints: Vec::new(),
                    foreign_keys: Vec::new(),
                },
            );
        }

        if let Some(target) = reset {
            self.exclude_unmanaged_tables(&mut live, target)?;
            let inbound = sqlx::query_as::<_, (String, String, String)>(
                "SELECT DISTINCT CAST(table_schema AS CHAR), CAST(table_name AS CHAR), \
                    CAST(referenced_table_name AS CHAR) \
                 FROM information_schema.key_column_usage \
                 WHERE referenced_table_schema = DATABASE() AND table_schema <> DATABASE()",
            )
            .fetch_all(&pool)
            .await?;
            for (schema, child, parent) in inbound {
                super::check_inbound_reference(
                    &live,
                    &TableName::qualified(schema, child),
                    &TableName::new(parent),
                )?;
            }
        }
        Ok(live)
    }
}

async fn read_key_limits(pool: &sqlx::MySqlPool) -> Result<Option<MysqlKeyLimits>> {
    let defaults: Option<(i64, i64, String, String)> = sqlx::query_as(
        "SELECT CAST(c.maxlen AS SIGNED), CAST(@@innodb_page_size AS SIGNED), \
                CAST(@@default_storage_engine AS CHAR), CAST(@@innodb_default_row_format AS CHAR) \
         FROM information_schema.schemata s \
         JOIN information_schema.character_sets c ON c.character_set_name = s.default_character_set_name \
         WHERE s.schema_name = DATABASE()",
    )
    .fetch_optional(pool)
    .await?;
    let Some((default_width, page_size, default_engine, default_row_format)) = defaults else {
        return Ok(None);
    };
    let tables: Vec<(String, i64, String, String)> = sqlx::query_as(
        "SELECT CAST(t.table_name AS CHAR), CAST(c.maxlen AS SIGNED), \
                CAST(t.engine AS CHAR), CAST(t.row_format AS CHAR) \
         FROM information_schema.tables t \
         JOIN information_schema.collations coll ON coll.collation_name = t.table_collation \
         JOIN information_schema.character_sets c ON c.character_set_name = coll.character_set_name \
         WHERE t.table_schema = DATABASE() AND t.table_type = 'BASE TABLE'",
    )
    .fetch_all(pool)
    .await?;
    Ok(Some(MysqlKeyLimits {
        default_character_width: default_width as u32,
        default_key_bytes: mysql_key_bytes(&default_engine, &default_row_format, page_size),
        tables: tables
            .into_iter()
            .map(|(name, width, engine, row_format)| {
                (
                    TableName::new(name),
                    MysqlTableKeyLimits {
                        character_width: width as u32,
                        column_widths: HashMap::new(),
                        key_bytes: mysql_key_bytes(&engine, &row_format, page_size),
                    },
                )
            })
            .collect(),
    }))
}

fn mysql_key_bytes(engine: &str, row_format: &str, page_size: i64) -> u32 {
    if engine.eq_ignore_ascii_case("MyISAM") {
        1000
    } else if engine.eq_ignore_ascii_case("InnoDB") {
        let large_limit = match page_size {
            4096 => 768,
            8192 => 1536,
            _ => 3072,
        };
        if row_format.eq_ignore_ascii_case("Compact")
            || row_format.eq_ignore_ascii_case("Redundant")
        {
            large_limit.min(767)
        } else {
            large_limit
        }
    } else {
        u32::MAX
    }
}

fn build_mysql_columns(rows: &[sqlx::mysql::MySqlRow]) -> Result<Vec<LiveColumn>> {
    use sqlx::Row as _;

    let mut columns = Vec::with_capacity(rows.len());
    for row in rows {
        let col_name: String = row
            .try_get("column_name")
            .map_err(|e| MigrationError::Database(e.to_string()))?;
        let column_type: String = row
            .try_get("column_type")
            .map_err(|e| MigrationError::Database(e.to_string()))?;
        let is_nullable: String = row
            .try_get("is_nullable")
            .map_err(|e| MigrationError::Database(e.to_string()))?;
        let column_default: Option<String> = row
            .try_get("column_default")
            .map_err(|e| MigrationError::Database(e.to_string()))?;
        let generation_expression: Option<String> = row
            .try_get("generation_expression")
            .map_err(|e| MigrationError::Database(e.to_string()))?;
        let extra: String = row
            .try_get("extra")
            .map_err(|e| MigrationError::Database(e.to_string()))?;

        let generated_expr = generation_expression.filter(|s| !s.is_empty());
        let computed_kind = generated_expr.as_ref().map(|_| {
            if extra.to_lowercase().contains("virtual") {
                ComputedKind::Virtual
            } else {
                ComputedKind::Stored
            }
        });

        columns.push(LiveColumn {
            name: col_name,
            col_type: normalize_mysql_type(&column_type),
            nullable: is_nullable.eq_ignore_ascii_case("YES"),
            default_value: mysql_default_literal(&column_type, &extra, column_default),
            generated_expr,
            computed_kind,
            check_expr: None,
            auto_increment: extra.to_ascii_lowercase().contains("auto_increment"),
            self_updating: extra
                .to_ascii_lowercase()
                .contains("on update current_timestamp"),
        });
    }
    Ok(columns)
}

fn split_mysql_rows_by_table(
    rows: Vec<sqlx::mysql::MySqlRow>,
    metadata_label: &str,
) -> Result<HashMap<String, Vec<sqlx::mysql::MySqlRow>>> {
    use sqlx::Row as _;

    let mut grouped: HashMap<String, Vec<sqlx::mysql::MySqlRow>> = HashMap::new();
    for row in rows {
        let table_name: String = row.try_get("table_name").map_err(|e| {
            MigrationError::Database(format!(
                "failed to read table_name while grouping MySQL {metadata_label}: {e}"
            ))
        })?;
        grouped.entry(table_name).or_default().push(row);
    }
    Ok(grouped)
}

/// Present a MySQL column default the way the DDL generator writes it.
///
/// `information_schema` reports the *value* of a literal default, so a string
/// or enum default arrives unquoted (`basic`, not `'basic'`) and would compare
/// unequal to the generated DDL forever. An expression default is flagged in
/// `extra` as `DEFAULT_GENERATED` and is read back as the SQL it is
/// ([`unescape_mysql_expression`]); one that is only a string keeps its
/// parentheses, because `('x')` is the form a `TEXT` or `JSON` column takes
/// and `'x'` would be pulled as a literal the DDL writes bare.
fn mysql_default_literal(
    column_type: &str,
    extra: &str,
    default_value: Option<String>,
) -> Option<String> {
    let default_value = default_value?;

    if extra.to_ascii_uppercase().contains("DEFAULT_GENERATED") {
        let expression = unescape_mysql_expression(&default_value);
        return Some(if is_one_string_literal(&expression) {
            format!("({expression})")
        } else {
            expression
        });
    }

    let base_type = column_type
        .split(['(', ' '])
        .next()
        .unwrap_or(column_type)
        .to_ascii_lowercase();
    let quoted = matches!(
        base_type.as_str(),
        "char"
            | "varchar"
            | "tinytext"
            | "text"
            | "mediumtext"
            | "longtext"
            | "enum"
            | "set"
            | "date"
            | "time"
    );

    if quoted {
        Some(crate::utils::quote_enum_label(
            DatabaseProvider::Mysql,
            &default_value,
        ))
    } else {
        Some(default_value)
    }
}

#[cfg(test)]
mod default_tests {
    use super::*;

    fn generated(reported: &str) -> String {
        mysql_default_literal(
            "varchar(40)",
            "DEFAULT_GENERATED",
            Some(reported.to_string()),
        )
        .unwrap()
    }

    #[test]
    fn expression_defaults_read_back_as_sql() {
        assert_eq!(generated("uuid()"), "uuid()");
        assert_eq!(generated("now()"), "now()");
        assert_eq!(
            generated(r"concat(_utf8mb4\'it\\\'s\',_latin1\'x\')"),
            r"concat('it\'s','x')"
        );
        assert_eq!(generated(r"_utf8mb4\'[1]\'"), "('[1]')");
        assert_eq!(generated(r"_utf8mb4\'a\' || _utf8mb4\'b\'"), "'a' || 'b'");
    }

    #[test]
    fn literal_defaults_are_quoted_by_column_type() {
        assert_eq!(
            mysql_default_literal("varchar(40)", "", Some("it's".to_string())),
            Some("'it''s'".to_string())
        );
        assert_eq!(
            mysql_default_literal("int", "", Some("-1".to_string())),
            Some("-1".to_string())
        );
    }

    #[test]
    fn a_string_literal_is_told_from_an_expression() {
        assert!(is_one_string_literal("'x'"));
        assert!(is_one_string_literal("'it''s'"));
        assert!(is_one_string_literal(r"'it\'s'"));
        assert!(is_one_string_literal("''"));
        assert!(!is_one_string_literal("'a' || 'b'"));
        assert!(!is_one_string_literal("concat('a')"));
        assert!(!is_one_string_literal("'"));
    }
}
