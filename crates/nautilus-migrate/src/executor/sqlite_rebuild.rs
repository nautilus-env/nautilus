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
             WHERE type = 'trigger' AND tbl_name = ? COLLATE NOCASE
             ORDER BY rowid",
        )
        .bind(&self.source)
        .fetch_all(conn)
        .await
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

pub(super) async fn restore_triggers(
    conn: &mut AnyConnection,
    triggers: Vec<String>,
) -> sqlx::Result<()> {
    for sql in triggers {
        execute_sql(conn, &sql).await?;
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
