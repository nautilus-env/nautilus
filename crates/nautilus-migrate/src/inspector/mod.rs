//! Live-schema inspector — queries a running database to build a [`LiveSchema`].

mod mysql;
mod postgres;
mod postgres_functions;
mod postgres_indexes;
mod postgres_jobs;
mod postgres_privileges;
mod postgres_triggers;
mod sqlite;

use std::collections::HashSet;

pub(super) use postgres_indexes::group_pg_indexes;

use crate::ddl::DatabaseProvider;
use crate::error::Result;
use crate::live::{LiveForeignKey, LiveSchema};
use crate::normalize::predicates::normalize_sqlite_check_expr;
use crate::normalize::sql_text::quoted_sql_prefix_len;
use nautilus_core::TableName;
use nautilus_schema::ir::SchemaIr;

/// Inspects a live database and returns a snapshot of its current schema.
pub struct SchemaInspector {
    provider: DatabaseProvider,
    url: String,
    schemas: Vec<String>,
    target_enums: HashSet<String>,
    target_policies: Vec<(TableName, Vec<String>)>,
    target_functions: Vec<nautilus_schema::ir::FunctionIr>,
    target_triggers: Vec<(TableName, Vec<nautilus_schema::ir::TriggerIr>)>,
    external_tables: Vec<(TableName, Vec<String>)>,
    roles: Vec<String>,
}

impl SchemaInspector {
    /// Create a new inspector for the given provider and connection URL.
    pub fn new(provider: DatabaseProvider, url: impl Into<String>) -> Self {
        Self {
            provider,
            url: url.into(),
            schemas: Vec::new(),
            target_enums: HashSet::new(),
            target_policies: Vec::new(),
            target_functions: Vec::new(),
            target_triggers: Vec::new(),
            external_tables: Vec::new(),
            roles: Vec::new(),
        }
    }

    /// Restrict introspection to the PostgreSQL schemas the datasource declares.
    ///
    /// An empty list keeps the single-schema behaviour: only `current_schema()`
    /// is scanned and its tables come back unqualified. With a list, every named
    /// schema is scanned and each table carries its schema, so two tables of the
    /// same name in different schemas stay distinct.
    #[must_use]
    pub fn with_schemas(mut self, schemas: Vec<String>) -> Self {
        self.schemas = schemas;
        self
    }

    /// Names of PostgreSQL enums declared by the requested Nautilus schema.
    ///
    /// These remain visible even if the connection's default schema is outside
    /// the table scan and no managed table has started using the enum yet.
    #[must_use]
    pub fn with_target_enums(mut self, names: impl IntoIterator<Item = String>) -> Self {
        self.target_enums.extend(names);
        self
    }

    /// The policies a target schema declares, so that PostgreSQL rewrites
    /// their expressions into [`LiveSchema::policy_expressions`]: the form the
    /// diff compares with the live policies.
    #[must_use]
    pub fn with_target_policies(mut self, target: &SchemaIr) -> Self {
        for model in crate::ddl::managed_models(target) {
            if model.rls.is_none() || model.policies.is_empty() {
                continue;
            }
            let mut expressions: Vec<String> = model
                .policies
                .iter()
                .flat_map(|policy| [policy.using.clone(), policy.check.clone()])
                .flatten()
                .collect();
            expressions.sort();
            expressions.dedup();
            self.target_policies
                .push((crate::live::model_table(model), expressions));
        }
        self
    }

    /// The functions and procedures a target schema declares, so that
    /// PostgreSQL spells their signatures into
    /// [`LiveSchema::function_signatures`]: the form the diff compares with the
    /// live routines.
    #[must_use]
    pub fn with_target_functions(mut self, target: &SchemaIr) -> Self {
        self.target_functions
            .extend(target.functions.iter().cloned());
        self
    }

    /// The triggers a target schema declares with a `when:` condition, so
    /// that PostgreSQL rewrites the conditions into
    /// [`LiveSchema::trigger_conditions`]: the form the diff compares with the
    /// live triggers. The tables of its `@@external` models, with the names of
    /// the triggers each declares, go to [`LiveSchema::external_tables`].
    #[must_use]
    pub fn with_target_triggers(mut self, target: &SchemaIr) -> Self {
        let external = target
            .models
            .values()
            .filter(|model| model.is_external && !model.is_view);
        for model in crate::ddl::managed_models(target)
            .into_iter()
            .chain(external)
        {
            if model.is_external {
                self.external_tables.push((
                    crate::live::model_table(model),
                    model
                        .triggers
                        .iter()
                        .map(|trigger| trigger.name.clone())
                        .collect(),
                ));
            }
            let triggers: Vec<nautilus_schema::ir::TriggerIr> = model
                .triggers
                .iter()
                .filter(|trigger| trigger.condition.is_some())
                .cloned()
                .collect();
            if !triggers.is_empty() {
                self.target_triggers
                    .push((crate::live::model_table(model), triggers));
            }
        }
        self
    }

    /// The PostgreSQL roles whose privileges the datasource manages (its
    /// `roles`), read into [`LiveSchema::privileges`]. Inspection fails when one
    /// of them does not exist or owns an inspected table.
    #[must_use]
    pub fn with_roles(mut self, roles: impl IntoIterator<Item = String>) -> Self {
        self.roles.extend(roles);
        self
    }

    /// Connect to the database and return the current [`LiveSchema`].
    pub async fn inspect(&self) -> Result<LiveSchema> {
        match self.provider {
            DatabaseProvider::Postgres => self.inspect_postgres(None).await,
            DatabaseProvider::Sqlite => self.inspect_sqlite().await,
            DatabaseProvider::Mysql => self.inspect_mysql(None).await,
        }
    }

    /// Tables for `db reset` and `db drop`, including obsolete tables but
    /// excluding explicit `@@external` and `@@ignore` models. Check inbound
    /// references before CASCADE or disabled FK checks can affect other tables.
    pub async fn inspect_for_reset(&self, target: &SchemaIr) -> Result<LiveSchema> {
        match self.provider {
            DatabaseProvider::Postgres => self.inspect_postgres(Some(target)).await,
            DatabaseProvider::Mysql => self.inspect_mysql(Some(target)).await,
            DatabaseProvider::Sqlite => {
                let mut live = self.inspect_sqlite().await?;
                self.exclude_unmanaged_tables(&mut live, target)?;
                Ok(live)
            }
        }
    }

    fn exclude_unmanaged_tables(&self, live: &mut LiveSchema, target: &SchemaIr) -> Result<()> {
        let mut protected = Vec::new();
        for model in target
            .models
            .values()
            .filter(|m| m.is_external || m.is_ignored)
        {
            let key = live.table_key(self.provider, model);
            if let Some(table) = live.tables.remove(&key) {
                protected.push(table);
            }
        }
        for table in protected {
            for fk in &table.foreign_keys {
                check_inbound_reference(live, &table.name, &fk.referenced_table)?;
            }
        }
        Ok(())
    }
}

fn check_inbound_reference(live: &LiveSchema, child: &TableName, parent: &TableName) -> Result<()> {
    if live.tables.contains_key(parent) {
        return Err(crate::error::MigrationError::InvalidState(format!(
            "Cannot clear '{parent}' because unmanaged table '{child}' references it"
        )));
    }
    Ok(())
}

/// Parse generation expressions from a SQLite CREATE TABLE statement.
///
/// Returns a map of lower-cased column name -> expression body with original
/// expression casing preserved.
/// Looks for patterns like `col_name TYPE AS (expr) STORED` or `... VIRTUAL`.
fn parse_sqlite_generated_exprs(create_sql: &str) -> std::collections::HashMap<String, String> {
    sqlite_table_definitions(create_sql)
        .into_iter()
        .filter_map(|def| {
            let (name, rest) = sqlite_column_definition(def)?;
            let expr = sqlite_expression_clause(rest, "as")?;
            Some((name.to_ascii_lowercase(), expr.trim().to_owned()))
        })
        .collect()
}

/// Parse CHECK constraints from a SQLite CREATE TABLE statement.
///
/// Returns `(column_checks, table_checks)` where `column_checks` maps
/// lower-cased column name -> normalized expression body and `table_checks`
/// holds normalized table-level expressions. Original expression casing is
/// preserved.
fn parse_sqlite_check_constraints(
    create_sql: &str,
) -> (std::collections::HashMap<String, String>, Vec<String>) {
    let mut column_checks: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    let mut table_checks: Vec<String> = Vec::new();

    for def in sqlite_table_definitions(create_sql) {
        if let Some((name, rest)) = sqlite_column_definition(def) {
            if let Some(expr) = sqlite_expression_clause(rest, "check") {
                column_checks.insert(name.to_ascii_lowercase(), normalize_sqlite_check_expr(expr));
            }
        } else if let Some(expr) = sqlite_expression_clause(def, "check") {
            table_checks.push(normalize_sqlite_check_expr(expr));
        }
    }

    (column_checks, table_checks)
}

pub(crate) fn sqlite_table_definitions(sql: &str) -> Vec<&str> {
    let mut chars = sqlite_sql_chars(sql);
    let Some((open, _)) = chars.find(|(_, ch)| *ch == '(') else {
        return Vec::new();
    };
    let mut start = open + 1;
    let mut depth = 0;
    let mut definitions = Vec::new();
    for (pos, ch) in chars {
        match ch {
            '(' => depth += 1,
            ')' | ',' if depth == 0 => {
                definitions.push(sql[start..pos].trim());
                if ch == ')' {
                    break;
                }
                start = pos + 1;
            }
            ')' => depth -= 1,
            _ => {}
        }
    }
    definitions
}

fn sqlite_column_definition(def: &str) -> Option<(String, &str)> {
    let name = sqlite_sql_tokens(def).next()?;
    if matches!(
        name.to_ascii_lowercase().as_str(),
        "check" | "constraint" | "primary" | "unique" | "foreign"
    ) {
        return None;
    }
    let end = name.as_ptr() as usize - def.as_ptr() as usize + name.len();
    Some((sqlite_identifier(name), &def[end..]))
}

pub(crate) fn sqlite_identifier(token: &str) -> String {
    match token.as_bytes()[0] {
        b'[' => token[1..token.len() - 1].to_owned(),
        quote @ (b'"' | b'\'' | b'`') if token.len() >= 2 => {
            let quote = char::from(quote);
            token[1..token.len() - 1].replace(&format!("{quote}{quote}"), &quote.to_string())
        }
        _ => token.to_owned(),
    }
}

fn sqlite_expression_clause<'a>(sql: &'a str, keyword: &str) -> Option<&'a str> {
    let mut depth = 0;
    for (pos, ch) in sqlite_sql_chars(sql) {
        match ch {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ if depth == 0
                && (pos == 0 || !sqlite_identifier_byte(sql.as_bytes()[pos - 1]))
                && sql[pos..]
                    .get(..keyword.len())
                    .is_some_and(|s| s.eq_ignore_ascii_case(keyword)) =>
            {
                if let Some(body) = sql[pos + keyword.len()..].trim_start().strip_prefix('(') {
                    let mut depth = 0;
                    for (end, ch) in sqlite_sql_chars(body) {
                        match ch {
                            '(' => depth += 1,
                            ')' if depth == 0 => return Some(&body[..end]),
                            ')' => depth -= 1,
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }
    None
}

fn sqlite_identifier_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$') || !byte.is_ascii()
}

fn sqlite_quoted_len(sql: &str) -> Option<usize> {
    match sql.as_bytes().first() {
        Some(b'\'' | b'"' | b'`') => Some(quoted_sql_prefix_len(sql, false)),
        Some(b'[') => Some(sql.find(']').map_or(sql.len(), |pos| pos + 1)),
        _ => None,
    }
}

fn sqlite_comment_len(sql: &str) -> Option<usize> {
    if sql.starts_with("--") {
        return Some(sql.find('\n').unwrap_or(sql.len()));
    }
    sql.strip_prefix("/*")
        .map(|rest| rest.find("*/").map_or(sql.len(), |pos| pos + 4))
}

pub(crate) fn sqlite_sql_tokens(mut sql: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        loop {
            sql = sql.trim_start();
            if let Some(len) = sqlite_comment_len(sql) {
                sql = &sql[len..];
                continue;
            }
            let first = sql.chars().next()?;
            let len = sqlite_quoted_len(sql).unwrap_or_else(|| {
                if sqlite_identifier_byte(sql.as_bytes()[0]) {
                    sql.bytes()
                        .take_while(|byte| sqlite_identifier_byte(*byte))
                        .count()
                } else {
                    first.len_utf8()
                }
            });
            let (token, rest) = sql.split_at(len);
            sql = rest;
            return Some(token);
        }
    })
}

fn sqlite_sql_chars(mut sql: &str) -> impl Iterator<Item = (usize, char)> + '_ {
    let mut offset = 0;
    std::iter::from_fn(move || {
        while !sql.is_empty() {
            let skipped = sqlite_quoted_len(sql).or_else(|| sqlite_comment_len(sql));
            if let Some(len) = skipped {
                sql = &sql[len..];
                offset += len;
            } else {
                let ch = sql.chars().next()?;
                let start = offset;
                sql = &sql[ch.len_utf8()..];
                offset += ch.len_utf8();
                return Some((start, ch));
            }
        }
        None
    })
}

/// Group raw PostgreSQL FK rows (one row per FK column) into
/// [`LiveForeignKey`] values.
///
/// `qualified` mirrors how the tables themselves are keyed: a single-schema
/// inspection leaves every name bare, so stamping the referenced table with its
/// schema there would make it point at a table the snapshot does not hold.
/// A target outside `home_schema`, the inspected schema, keeps its schema even
/// then: bare, an FK to `auth.users` would compare equal to one to `users`.
fn group_pg_foreign_keys(
    rows: Vec<sqlx::postgres::PgRow>,
    home_schema: &str,
    qualified: bool,
) -> Vec<LiveForeignKey> {
    use sqlx::Row as _;

    let mut ordered: Vec<String> = Vec::new();
    let mut map: std::collections::HashMap<String, LiveForeignKey> =
        std::collections::HashMap::new();

    for row in rows {
        let con_name: String = row.try_get("constraint_name").unwrap_or_default();
        let col: String = row.try_get("column_name").unwrap_or_default();
        let ref_table: String = row.try_get("referenced_table").unwrap_or_default();
        let ref_schema: Option<String> = row
            .try_get::<Option<String>, _>("referenced_schema")
            .ok()
            .flatten()
            .filter(|schema| qualified || schema != home_schema);
        let ref_col: String = row.try_get("referenced_column").unwrap_or_default();
        let del_type: String = row.try_get("delete_type").unwrap_or_default();
        let upd_type: String = row.try_get("update_type").unwrap_or_default();

        if !ordered.contains(&con_name) {
            ordered.push(con_name.clone());
        }

        let entry = map
            .entry(con_name.clone())
            .or_insert_with(|| LiveForeignKey {
                constraint_name: con_name,
                columns: Vec::new(),
                referenced_table: TableName::with_schema(ref_schema, ref_table),
                referenced_columns: Vec::new(),
                on_delete: pg_fk_action(&del_type),
                on_update: pg_fk_action(&upd_type),
            });
        entry.columns.push(col);
        entry.referenced_columns.push(ref_col);
    }

    ordered
        .into_iter()
        .filter_map(|name| map.remove(&name))
        .collect()
}

/// Decode a PostgreSQL single-character FK action code into a SQL string.
fn pg_fk_action(code: &str) -> Option<String> {
    match code {
        "a" => None,
        "r" => Some("RESTRICT".to_string()),
        "c" => Some("CASCADE".to_string()),
        "n" => Some("SET NULL".to_string()),
        "d" => Some("SET DEFAULT".to_string()),
        _ => None,
    }
}

/// Group SQLite `PRAGMA foreign_key_list` rows into [`LiveForeignKey`] values.
fn group_sqlite_foreign_keys(
    table_name: &str,
    rows: Vec<sqlx::sqlite::SqliteRow>,
) -> Vec<LiveForeignKey> {
    use sqlx::Row as _;

    type SqliteFkColumn = (i64, String, String);
    type SqliteFkGroup = (String, Vec<SqliteFkColumn>, String, String);

    let mut ordered: Vec<i64> = Vec::new();
    let mut map: std::collections::HashMap<i64, SqliteFkGroup> = std::collections::HashMap::new();

    for row in rows {
        let id: i64 = row.try_get("id").unwrap_or(0);
        let seq: i64 = row.try_get("seq").unwrap_or(0);
        let ref_table: String = row.try_get("table").unwrap_or_default();
        let from_col: String = row.try_get("from").unwrap_or_default();
        let to_col: String = row.try_get("to").unwrap_or_default();
        let on_update: String = row.try_get("on_update").unwrap_or_default();
        let on_delete: String = row.try_get("on_delete").unwrap_or_default();

        if !ordered.contains(&id) {
            ordered.push(id);
        }
        let entry = map
            .entry(id)
            .or_insert_with(|| (ref_table, Vec::new(), on_delete, on_update));
        entry.1.push((seq, from_col, to_col));
    }

    let mut result: Vec<LiveForeignKey> = Vec::new();
    for fk_id in ordered {
        if let Some((ref_table, mut cols, on_delete, on_update)) = map.remove(&fk_id) {
            cols.sort_by_key(|(seq, _, _)| *seq);
            let fk_cols: Vec<String> = cols.iter().map(|(_, f, _)| f.clone()).collect();
            let ref_cols: Vec<String> = cols.iter().map(|(_, _, t)| t.clone()).collect();
            let constraint_name = fk_auto_name(table_name, &fk_cols);
            result.push(LiveForeignKey {
                constraint_name,
                columns: fk_cols,
                referenced_table: TableName::new(ref_table),
                referenced_columns: ref_cols,
                on_delete: sqlite_fk_action(&on_delete),
                on_update: sqlite_fk_action(&on_update),
            });
        }
    }
    result
}

/// Normalise a SQLite FK action string.
fn sqlite_fk_action(s: &str) -> Option<String> {
    match s.to_uppercase().as_str() {
        "NO ACTION" | "" => None,
        other => Some(other.to_string()),
    }
}

/// Group MySQL FK rows into [`LiveForeignKey`] values.
fn group_mysql_foreign_keys(rows: Vec<sqlx::mysql::MySqlRow>) -> Vec<LiveForeignKey> {
    use sqlx::Row as _;

    let mut ordered: Vec<String> = Vec::new();
    let mut map: std::collections::HashMap<String, LiveForeignKey> =
        std::collections::HashMap::new();

    for row in rows {
        let con_name: String = row.try_get("constraint_name").unwrap_or_default();
        let col: String = row.try_get("column_name").unwrap_or_default();
        let ref_table: String = row.try_get("referenced_table_name").unwrap_or_default();
        let ref_col: String = row.try_get("referenced_column_name").unwrap_or_default();
        let del_rule: String = row.try_get("delete_rule").unwrap_or_default();
        let upd_rule: String = row.try_get("update_rule").unwrap_or_default();

        if !ordered.contains(&con_name) {
            ordered.push(con_name.clone());
        }
        let entry = map
            .entry(con_name.clone())
            .or_insert_with(|| LiveForeignKey {
                constraint_name: con_name,
                columns: Vec::new(),
                referenced_table: TableName::new(ref_table),
                referenced_columns: Vec::new(),
                on_delete: mysql_fk_action(&del_rule),
                on_update: mysql_fk_action(&upd_rule),
            });
        entry.columns.push(col);
        entry.referenced_columns.push(ref_col);
    }

    ordered
        .into_iter()
        .filter_map(|name| map.remove(&name))
        .collect()
}

/// Normalise a MySQL FK action rule string.
fn mysql_fk_action(s: &str) -> Option<String> {
    match s.to_uppercase().as_str() {
        "NO ACTION" | "" => None,
        other => Some(other.to_string()),
    }
}

/// Derive an auto-generated FK constraint name from table and FK column list.
fn fk_auto_name(table: &str, columns: &[String]) -> String {
    format!("fk_{}_{}", table, columns.join("_"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_generated_expr_preserves_expression_casing() {
        let exprs = parse_sqlite_generated_exprs(
            r#"CREATE TABLE users (
  "Id" INTEGER PRIMARY KEY,
  "FullName" TEXT AS ("FirstName" || ' ' || "LastName") STORED
)"#,
        );

        assert_eq!(
            exprs.get("fullname"),
            Some(&r#""FirstName" || ' ' || "LastName""#.to_string())
        );
    }

    #[test]
    fn sqlite_check_parser_preserves_literals_and_uses_lowercase_keys() {
        let (column_checks, table_checks) = parse_sqlite_check_constraints(
            r#"CREATE TABLE users (
  "Status" TEXT CHECK ("Status" IN ('Draft', 'PUBLISHED')),
  "Role" TEXT,
  CHECK ("Role" IN ('ADMIN', 'User'))
)"#,
        );

        assert_eq!(
            column_checks.get("status"),
            Some(&r#""Status" IN ['Draft', 'PUBLISHED']"#.to_string())
        );
        assert_eq!(
            table_checks,
            vec![r#""Role" IN ['ADMIN', 'User']"#.to_string()]
        );
    }

    #[test]
    fn sqlite_check_no_space_before_paren() {
        let (column_checks, table_checks) = parse_sqlite_check_constraints(
            r#"CREATE TABLE users (
  "Status" TEXT CHECK("Status" IN ('Draft', 'PUBLISHED')),
  CHECK("age" > 0)
)"#,
        );

        assert_eq!(
            column_checks.get("status"),
            Some(&r#""Status" IN ['Draft', 'PUBLISHED']"#.to_string())
        );
        assert_eq!(table_checks, vec![r#""age" > 0"#.to_string()]);
    }

    #[test]
    fn sqlite_check_constraint_no_space_table_level() {
        let (column_checks, table_checks) = parse_sqlite_check_constraints(
            r#"CREATE TABLE orders (
  id INTEGER PRIMARY KEY,
  quantity INTEGER,
  CONSTRAINT chk_qty CHECK(quantity > 0)
)"#,
        );

        assert!(column_checks.is_empty());
        assert_eq!(table_checks, vec!["quantity > 0".to_string()]);
    }
}
