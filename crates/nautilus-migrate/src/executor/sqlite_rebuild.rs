use crate::inspector::sqlite_sql_tokens;
use nautilus_core::ident::quote_ident;
use sqlx::AnyConnection;

use super::{SQLITE_REBUILD_MARKER, execute_sql, legacy_sqlite_rebuild};

pub(super) struct TableSwap {
    source: String,
    replacement: String,
}

impl TableSwap {
    /// Identify the DROP and RENAME of a generated rebuild, including files
    /// written before the rebuild marker was introduced.
    pub(super) fn at_drop(statements: &[String], index: usize) -> Option<Self> {
        let start = index.checked_sub(2)?;
        let [create, copy, drop, rename, ..] = &statements[start..] else {
            return None;
        };
        let source = drop.strip_prefix("DROP TABLE ")?;
        let replacement = rename
            .strip_prefix("ALTER TABLE ")?
            .strip_suffix(&format!(" RENAME TO {source}"))?;

        if let Some(create) = create.strip_prefix(SQLITE_REBUILD_MARKER) {
            if !create
                .trim_start()
                .starts_with(&format!("CREATE TABLE {replacement} ("))
                || !copy.starts_with(&format!("INSERT INTO {replacement} ("))
                || !copy.ends_with(&format!(" FROM {source}"))
            {
                return None;
            }
        } else if start == 0 || !legacy_sqlite_rebuild(&statements[start - 1..]) {
            return None;
        }

        Some(Self {
            source: unquote_identifier(source)?,
            replacement: unquote_identifier(replacement)?,
        })
    }

    pub(super) async fn prepare(&self, conn: &mut AnyConnection) -> sqlx::Result<Vec<String>> {
        // The copy's INSERT creates its sequence row even for an empty table.
        // Carry over the old counter before DROP TABLE deletes it.
        let has_sequence: i64 = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE name = 'sqlite_sequence')",
        )
        .fetch_one(&mut *conn)
        .await?;
        if has_sequence != 0 {
            sqlx::query(
                "UPDATE main.sqlite_sequence
                 SET seq = MAX(seq, COALESCE(
                     (SELECT MAX(seq) FROM main.sqlite_sequence WHERE name = ?), seq
                 ))
                 WHERE name = ?",
            )
            .bind(&self.source)
            .bind(&self.replacement)
            .execute(&mut *conn)
            .await?;
        }
        sqlx::query_scalar(
            "SELECT sql FROM main.sqlite_schema
             WHERE tbl_name = ? COLLATE NOCASE
               AND (type = 'trigger' OR (
                   type = 'index' AND sql IS NOT NULL AND EXISTS (
                       SELECT 1 FROM pragma_index_info(sqlite_schema.name, 'main') WHERE cid = -2
                   )
               ))
             ORDER BY rowid",
        )
        .bind(&self.source)
        .fetch_all(conn)
        .await
    }

    pub(super) async fn create_replacement(
        &self,
        conn: &mut AnyConnection,
        sql: &str,
    ) -> sqlx::Result<()> {
        let (without_rowid, strict): (i64, i64) = sqlx::query_as(
            "SELECT wr, strict FROM pragma_table_list
             WHERE schema = 'main' AND name = ? COLLATE NOCASE",
        )
        .bind(&self.source)
        .fetch_one(&mut *conn)
        .await?;
        let suffix = match (without_rowid != 0, strict != 0) {
            (true, true) => " WITHOUT ROWID, STRICT",
            (true, false) => " WITHOUT ROWID",
            (false, true) => " STRICT",
            (false, false) => return execute_sql(conn, sql).await,
        };
        let create = sql.trim_end().trim_end_matches(';');
        execute_sql(conn, &format!("{create}{suffix}")).await
    }
}

fn unquote_identifier(identifier: &str) -> Option<String> {
    let name = identifier.strip_prefix('"')?.strip_suffix('"')?;
    let name = name.replace("\"\"", "\"");
    (quote_ident(&name, '"') == identifier).then_some(name)
}

pub(super) async fn rename_replacement(
    conn: &mut AnyConnection,
    sql: &str,
    restore_legacy_alter_table: &mut bool,
) -> sqlx::Result<()> {
    let legacy: i64 = sqlx::query_scalar("PRAGMA legacy_alter_table")
        .persistent(false)
        .fetch_one(&mut *conn)
        .await?;
    if legacy != 0 {
        return execute_sql(conn, sql).await;
    }

    // Dependent views and triggers still refer to the original name while
    // it is absent between DROP and RENAME. Skip validation for this rename.
    *restore_legacy_alter_table = true;
    execute_sql(conn, "PRAGMA legacy_alter_table = ON").await?;
    execute_sql(conn, sql).await?;
    disable_legacy_alter_table(conn).await?;
    *restore_legacy_alter_table = false;
    Ok(())
}

pub(super) async fn disable_legacy_alter_table(conn: &mut AnyConnection) -> sqlx::Result<()> {
    execute_sql(conn, "PRAGMA legacy_alter_table = OFF").await
}

pub(super) async fn restore_objects(
    conn: &mut AnyConnection,
    objects: Vec<String>,
) -> sqlx::Result<()> {
    for sql in objects {
        execute_sql(conn, &sql).await?;
    }
    Ok(())
}

pub(super) struct Trigger {
    name: String,
    table: String,
    event: String,
    update_of: Vec<String>,
}

impl Trigger {
    fn from_catalog(name: String, table: String, sql: &str) -> Option<Self> {
        let mut tokens = sqlite_sql_tokens(sql).peekable();
        tokens.find(|token| token.eq_ignore_ascii_case("TRIGGER"))?;
        if tokens.peek()?.eq_ignore_ascii_case("IF") {
            tokens.nth(2)?;
        }
        tokens.next()?; // Trigger name
        if tokens.peek() == Some(&".") {
            tokens.nth(1)?;
        }
        let mut event = tokens.next()?;
        if event.eq_ignore_ascii_case("INSTEAD") {
            tokens.next()?; // OF
            event = tokens.next()?;
        } else if event.eq_ignore_ascii_case("BEFORE") || event.eq_ignore_ascii_case("AFTER") {
            event = tokens.next()?;
        }
        let mut update_of = Vec::new();
        if event.eq_ignore_ascii_case("UPDATE") && tokens.next()?.eq_ignore_ascii_case("OF") {
            for token in tokens.take_while(|token| !token.eq_ignore_ascii_case("ON")) {
                if token != "," {
                    let column = match token.as_bytes()[0] {
                        b'[' => token[1..token.len() - 1].to_owned(),
                        quote @ (b'"' | b'\'' | b'`') => {
                            let quote = char::from(quote);
                            token[1..token.len() - 1]
                                .replace(&format!("{quote}{quote}"), &quote.to_string())
                        }
                        _ => token.to_owned(),
                    };
                    update_of.push(column);
                }
            }
        }
        Some(Self {
            name,
            table,
            event: event.to_ascii_uppercase(),
            update_of,
        })
    }

    async fn validate(&self, conn: &mut AnyConnection) -> sqlx::Result<()> {
        let table = format!("main.{}", quote_ident(&self.table, '"'));
        let sql = match self.event.as_str() {
            "INSERT" => format!("EXPLAIN INSERT INTO {table} DEFAULT VALUES"),
            "DELETE" => format!("EXPLAIN DELETE FROM {table}"),
            "UPDATE" => {
                let columns: Vec<String> = sqlx::query_scalar(
                    "SELECT name FROM pragma_table_xinfo(?, 'main') WHERE hidden = 0",
                )
                .bind(&self.table)
                .fetch_all(&mut *conn)
                .await?;
                for column in &self.update_of {
                    if !columns.iter().any(|name| name.eq_ignore_ascii_case(column)) {
                        return Err(sqlx::Error::Protocol(format!(
                            "UPDATE OF refers to missing column {column:?}"
                        )));
                    }
                }
                let assignments = columns
                    .iter()
                    .map(|column| format!("{} = NULL", quote_ident(column, '"')))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("EXPLAIN UPDATE {table} SET {assignments}")
            }
            _ => return Ok(()),
        };
        execute_sql(conn, &sql).await
    }
}

pub(super) async fn valid_triggers(conn: &mut AnyConnection) -> sqlx::Result<Vec<Trigger>> {
    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT name, tbl_name, sql FROM main.sqlite_schema WHERE type = 'trigger' ORDER BY name",
    )
    .fetch_all(&mut *conn)
    .await?;
    let mut valid = Vec::new();
    for (name, table, sql) in rows {
        if let Some(trigger) = Trigger::from_catalog(name, table, &sql)
            && trigger.validate(conn).await.is_ok()
        {
            valid.push(trigger);
        }
    }
    Ok(valid)
}

pub(super) async fn check_triggers(
    conn: &mut AnyConnection,
    triggers: Vec<Trigger>,
) -> sqlx::Result<()> {
    for trigger in triggers {
        let exists: i64 = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE type = 'trigger' AND name = ?)",
        )
        .bind(&trigger.name)
        .fetch_one(&mut *conn)
        .await?;
        if exists != 0 {
            trigger.validate(conn).await.map_err(|error| {
                sqlx::Error::Protocol(format!("trigger {:?}: {error}", trigger.name))
            })?;
        }
    }
    Ok(())
}

pub(super) async fn check_views(conn: &mut AnyConnection) -> sqlx::Result<()> {
    let names: Vec<String> =
        sqlx::query_scalar("SELECT name FROM main.sqlite_schema WHERE type = 'view' ORDER BY name")
            .fetch_all(&mut *conn)
            .await?;
    for name in names {
        let sql = format!("SELECT * FROM main.{} LIMIT 0", quote_ident(&name, '"'));
        execute_sql(conn, &sql).await?;
    }
    Ok(())
}
