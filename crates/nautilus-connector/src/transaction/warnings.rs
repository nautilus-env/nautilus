//! The conditions a MySQL statement raised, read back on the transaction's
//! connection right after it.
//!
//! MySQL keeps them until the next statement that is not itself a diagnostic
//! one, so the mutation and the reads below run under one lock of the handle.
//! `SHOW WARNINGS` cannot be prepared, so the reads go over the text protocol.

use futures::future::BoxFuture;
use nautilus_core::Value;
use nautilus_dialect::Sql;
use sqlx::MySqlConnection;

use super::execute::bind_query;
use super::handle::TxHandle;
use super::mysql::MysqlTransaction;
use crate::error::{ConnectorError as Error, Result};

/// One condition `SHOW WARNINGS` lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MysqlWarning {
    /// `Note`, `Warning` or `Error`.
    pub level: String,
    /// MySQL's error code: 1062 for a duplicate key, 1265 for a value cut to
    /// fit its column, and so on.
    pub code: u32,
    /// MySQL's text for it.
    pub message: String,
}

/// The conditions one MySQL statement raised.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MysqlWarnings {
    /// How many the statement raised, `SHOW COUNT(*) WARNINGS`.
    pub total: u64,
    /// The ones MySQL kept, at most `max_error_count` of them, in order.
    pub listed: Vec<MysqlWarning>,
}

/// Run a mutation on the transaction's connection and read the conditions it
/// raised before releasing the connection.
pub(super) fn affected_with_warnings_on(
    tx_arc: TxHandle<MysqlTransaction>,
    sql: Sql,
) -> BoxFuture<'static, Result<(usize, MysqlWarnings)>> {
    Box::pin(async move {
        let query = bind_query::<sqlx::MySql, _>(
            sql.text,
            &sql.params,
            sql.persistent,
            crate::mysql::bind_value,
        )?;
        let mut guard = tx_arc.lock().await;
        let tx = guard
            .as_mut()
            .ok_or_else(|| Error::database_msg("Transaction already closed"))?;

        use sqlx::Executor as _;
        let result = (&mut **tx)
            .execute(query)
            .await
            .map_err(|e| Error::database(e, "Mutation failed"))?;
        let warnings = read_warnings(tx).await?;
        Ok((result.rows_affected() as usize, warnings))
    })
}

async fn read_warnings(connection: &mut MySqlConnection) -> Result<MysqlWarnings> {
    let count = sqlx::raw_sql("SHOW COUNT(*) WARNINGS")
        .fetch_all(&mut *connection)
        .await
        .map_err(|e| Error::database(e, "SHOW COUNT(*) WARNINGS failed"))?;
    let total = crate::mysql_stream::decode_rows(&count)?
        .first()
        .and_then(|row| row.get_by_pos(0))
        .and_then(non_negative)
        .ok_or_else(|| Error::database_msg("SHOW COUNT(*) WARNINGS returned no count"))?;
    if total == 0 {
        return Ok(MysqlWarnings::default());
    }

    let rows = sqlx::raw_sql("SHOW WARNINGS")
        .fetch_all(&mut *connection)
        .await
        .map_err(|e| Error::database(e, "SHOW WARNINGS failed"))?;
    let listed = crate::mysql_stream::decode_rows(&rows)?
        .iter()
        .map(|row| {
            let text = |idx| match row.get_by_pos(idx) {
                Some(Value::String(text)) => text.clone(),
                Some(other) => format!("{other:?}"),
                None => String::new(),
            };
            MysqlWarning {
                level: text(0),
                code: row
                    .get_by_pos(1)
                    .and_then(non_negative)
                    .and_then(|code| u32::try_from(code).ok())
                    .unwrap_or_default(),
                message: text(2),
            }
        })
        .collect();
    Ok(MysqlWarnings { total, listed })
}

fn non_negative(value: &Value) -> Option<u64> {
    match value {
        Value::I64(n) => u64::try_from(*n).ok(),
        Value::I32(n) => u64::try_from(*n).ok(),
        Value::String(text) => text.parse().ok(),
        _ => None,
    }
}
