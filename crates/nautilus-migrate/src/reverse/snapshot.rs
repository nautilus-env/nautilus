use crate::ddl::DatabaseProvider;
use crate::live::{LiveForeignKey, LiveIndex, LiveSchema, LiveTable};
use crate::normalize::predicates::normalize_provider_check_expr;
use crate::provider::{
    CreateIndex, ProviderStrategy, column_check_constraint_name, table_check_constraint_name,
};
use crate::utils::schema_bool_expr_to_sql;
use nautilus_core::TableName;

/// Reconstruct a dropped table and its indexes from the live snapshot.
/// SQLite inlines a single INTEGER primary key with AUTOINCREMENT.
pub(super) fn create_table_sql_from_live(
    table: &LiveTable,
    schema: &LiveSchema,
    provider: DatabaseProvider,
) -> Vec<String> {
    let q = |name: &str| provider.quote_identifier(name);
    let strategy = ProviderStrategy::new(provider);
    let sqlite_inline_pk = provider == DatabaseProvider::Sqlite
        && table.primary_key.len() == 1
        && table
            .columns
            .iter()
            .any(|c| c.name == table.primary_key[0] && c.col_type.to_lowercase() == "integer");

    let mut col_lines = Vec::new();
    let mut checks = Vec::new();
    for col in &table.columns {
        let is_pk = table.primary_key.contains(&col.name);
        let mut definition = if sqlite_inline_pk && is_pk {
            format!("{} INTEGER PRIMARY KEY AUTOINCREMENT", q(&col.name))
        } else {
            let serial = if provider == DatabaseProvider::Postgres && col.auto_increment {
                match col.col_type.as_str() {
                    "smallint" => Some("SMALLSERIAL"),
                    "integer" => Some("SERIAL"),
                    "bigint" => Some("BIGSERIAL"),
                    _ => None,
                }
            } else {
                None
            };
            let mut parts = vec![q(&col.name), serial.unwrap_or(&col.col_type).to_owned()];
            if !col.nullable {
                parts.push("NOT NULL".to_string());
            }
            if provider == DatabaseProvider::Mysql && col.auto_increment {
                parts.push("AUTO_INCREMENT".to_string());
            } else if serial.is_none()
                && let Some(default) = &col.default_value
            {
                parts.push(format!("DEFAULT {}", default));
            }
            parts.join(" ")
        };
        if let Some(expr) = &col.check_expr {
            let expr = schema_bool_expr_to_sql(expr, provider);
            if provider == DatabaseProvider::Sqlite {
                definition.push_str(&format!(" CHECK ({expr})"));
            } else {
                let name = q(&column_check_constraint_name(
                    provider,
                    &table.name.name,
                    &col.name,
                ));
                checks.push(format!("  CONSTRAINT {name} CHECK ({expr})"));
            }
        }
        col_lines.push(format!("  {definition}"));
    }

    col_lines.extend(checks);
    for expr in &table.check_constraints {
        let predicate = schema_bool_expr_to_sql(expr, provider);
        if provider == DatabaseProvider::Sqlite {
            col_lines.push(format!("  CHECK ({predicate})"));
        } else {
            let name = schema
                .table_check_name(&table.name, &normalize_provider_check_expr(expr, provider))
                .map_or_else(
                    || table_check_constraint_name(provider, &table.name.name, expr),
                    str::to_owned,
                );
            col_lines.push(format!("  CONSTRAINT {} CHECK ({predicate})", q(&name)));
        }
    }
    if provider == DatabaseProvider::Sqlite {
        col_lines.extend(
            table
                .foreign_keys
                .iter()
                .map(|fk| format!("  {}", foreign_key_definition(fk, provider))),
        );
    }

    if !sqlite_inline_pk && !table.primary_key.is_empty() {
        let pk_cols = table
            .primary_key
            .iter()
            .map(|c| q(c))
            .collect::<Vec<_>>()
            .join(", ");
        col_lines.push(format!("  PRIMARY KEY ({})", pk_cols));
    }

    let mut stmts = vec![format!(
        "CREATE TABLE IF NOT EXISTS {} (\n{}\n)",
        strategy.quote_table(&table.name),
        col_lines.join(",\n"),
    )];

    for idx in &table.indexes {
        stmts.push(create_index_sql_from_live(&table.name, idx, provider));
    }

    stmts
}

pub(super) fn foreign_key_definition(fk: &LiveForeignKey, provider: DatabaseProvider) -> String {
    let quote_columns = |columns: &[String]| {
        columns
            .iter()
            .map(|col| provider.quote_identifier(col))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut definition = format!(
        "CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {} ({})",
        provider.quote_identifier(&fk.constraint_name),
        quote_columns(&fk.columns),
        ProviderStrategy::new(provider).quote_table(&fk.referenced_table),
        quote_columns(&fk.referenced_columns),
    );
    if let Some(action) = &fk.on_delete {
        definition.push_str(&format!(" ON DELETE {action}"));
    }
    if let Some(action) = &fk.on_update {
        definition.push_str(&format!(" ON UPDATE {action}"));
    }
    definition
}

pub(super) fn create_index_sql_from_live(
    table_name: &TableName,
    index: &LiveIndex,
    provider: DatabaseProvider,
) -> String {
    index_sql_from_live(table_name, index, provider, false)
}

/// MySQL: put `index` back in place of the index that took its name.
pub(super) fn replace_index_sql_from_live(
    table_name: &TableName,
    index: &LiveIndex,
    provider: DatabaseProvider,
) -> String {
    index_sql_from_live(table_name, index, provider, true)
}

fn index_sql_from_live(
    table_name: &TableName,
    index: &LiveIndex,
    provider: DatabaseProvider,
    replace: bool,
) -> String {
    let kind = index.kind.to_index_kind();
    let predicate = index
        .predicate
        .as_deref()
        .map(|expr| schema_bool_expr_to_sql(expr, provider));
    let create = CreateIndex {
        table: table_name,
        name: &index.name,
        columns: &index.columns,
        orders: &index.orders,
        unique: index.unique,
        kind: &kind,
        if_not_exists: true,
        predicate: predicate.as_deref(),
    };
    let strategy = ProviderStrategy::new(provider);
    if replace {
        strategy.replace_index_sql(create)
    } else {
        strategy.create_index_sql(create)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::change::Change;
    use crate::live::LiveColumn;
    use crate::normalize::predicates::normalize_check_expr;
    use crate::reverse::ChangeReverser;

    fn live_table_with_index(table: &str, column: &str, index: LiveIndex) -> LiveTable {
        LiveTable {
            name: TableName::new(table),
            columns: vec![
                LiveColumn {
                    name: "id".to_string(),
                    col_type: "integer".to_string(),
                    nullable: false,
                    default_value: None,
                    generated_expr: None,
                    computed_kind: None,
                    check_expr: None,
                    auto_increment: false,
                    self_updating: false,
                },
                LiveColumn {
                    name: column.to_string(),
                    col_type: "text".to_string(),
                    nullable: false,
                    default_value: None,
                    generated_expr: None,
                    computed_kind: None,
                    check_expr: None,
                    auto_increment: false,
                    self_updating: false,
                },
            ],
            primary_key: vec!["id".to_string()],
            indexes: vec![index],
            check_constraints: vec![],
            foreign_keys: vec![],
        }
    }

    #[test]
    fn dropped_table_down_sql_preserves_postgres_index_name_and_method() {
        let stmts = create_table_sql_from_live(
            &live_table_with_index(
                "User",
                "email",
                LiveIndex {
                    name: "email_hash_idx".to_string(),
                    columns: vec!["email".to_string()],
                    orders: Vec::new(),
                    unique: false,
                    kind: crate::live::LiveIndexKind::Basic(
                        nautilus_schema::ir::BasicIndexType::Hash,
                    ),
                    predicate: None,
                },
            ),
            &LiveSchema::default(),
            DatabaseProvider::Postgres,
        );

        assert!(
            stmts.iter().any(|sql| {
                sql.contains("CREATE INDEX IF NOT EXISTS \"email_hash_idx\"")
                    && sql.contains("ON \"User\" USING HASH (\"email\")")
            }),
            "down SQL must preserve the live physical name and USING HASH method: {:?}",
            stmts
        );
        assert!(
            !stmts.iter().any(|sql| sql.contains("idx_User_email")),
            "down SQL must not fall back to auto-generated index names: {:?}",
            stmts
        );
    }

    #[test]
    fn dropped_table_down_sql_preserves_mysql_fulltext_index_name() {
        let stmts = create_table_sql_from_live(
            &live_table_with_index(
                "Post",
                "body",
                LiveIndex {
                    name: "body_search".to_string(),
                    columns: vec!["body".to_string()],
                    orders: Vec::new(),
                    unique: false,
                    kind: crate::live::LiveIndexKind::Basic(
                        nautilus_schema::ir::BasicIndexType::FullText,
                    ),
                    predicate: None,
                },
            ),
            &LiveSchema::default(),
            DatabaseProvider::Mysql,
        );

        assert!(
            stmts.iter().any(|sql| {
                sql.contains("CREATE FULLTEXT INDEX `body_search`")
                    && sql.contains("ON `Post` (`body`)")
            }),
            "down SQL must preserve MySQL FULLTEXT index metadata: {:?}",
            stmts
        );
        assert!(
            !stmts.iter().any(|sql| sql.contains("idx_Post_body")),
            "down SQL must not fall back to auto-generated index names: {:?}",
            stmts
        );
    }

    #[test]
    fn dropped_table_down_sql_restores_checks_and_foreign_key_actions() {
        let mut table = live_table_with_index(
            "Child",
            "net amount",
            LiveIndex {
                name: "amount_idx".into(),
                columns: vec!["net amount".into()],
                orders: Vec::new(),
                unique: false,
                kind: crate::live::LiveIndexKind::Basic(nautilus_schema::ir::BasicIndexType::BTree),
                predicate: None,
            },
        );
        table.columns[1].col_type = "integer".into();
        table.columns[1].check_expr = Some(r#""net amount" >= 0"#.into());
        let predicate = "id IN [1, 2]";
        table.check_constraints.push(predicate.into());
        table.foreign_keys.push(LiveForeignKey {
            constraint_name: "amount_fk".into(),
            columns: vec!["net amount".into()],
            referenced_table: TableName::new("Parent"),
            referenced_columns: vec!["id".into()],
            on_delete: Some("CASCADE".into()),
            on_update: Some("RESTRICT".into()),
        });
        let mut live = LiveSchema::default();
        let name = table.name.clone();
        live.tables.insert(name.clone(), table);
        live.check_constraint_names
            .entry(name.clone())
            .or_default()
            .insert(normalize_check_expr(predicate), "existing_check".into());
        let change = Change::DroppedTable { name };

        let (sql, deferred) = ChangeReverser::new(DatabaseProvider::Postgres, &live)
            .reverse(&change)
            .into_statement_groups();
        assert!(sql[0].contains(r#"CONSTRAINT "chk_Child_net amount" CHECK ("net amount" >= 0)"#));
        assert!(sql[0].contains(r#"CONSTRAINT "existing_check" CHECK (id IN (1, 2))"#));
        assert_eq!(
            deferred,
            [
                r#"ALTER TABLE "Child" ADD CONSTRAINT "amount_fk" FOREIGN KEY ("net amount") REFERENCES "Parent" ("id") ON DELETE CASCADE ON UPDATE RESTRICT"#
            ]
        );

        let (sql, deferred) = ChangeReverser::new(DatabaseProvider::Sqlite, &live)
            .reverse(&change)
            .into_statement_groups();
        assert!(sql[0].contains(r#""net amount" integer NOT NULL CHECK ("net amount" >= 0)"#));
        assert!(sql[0].contains(r#"FOREIGN KEY ("net amount") REFERENCES "Parent" ("id") ON DELETE CASCADE ON UPDATE RESTRICT"#));
        assert!(deferred.is_empty());
    }
}
