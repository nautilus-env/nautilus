//! MySQL transaction ownership and isolation setup.
//!
//! MySQL applies `SET TRANSACTION` to the next transaction, so isolation must be
//! set before `BEGIN` on the same connection. A pooled guard owns that connection
//! across both operations: incomplete preparation closes it, and an open
//! transaction is rolled back before the connection goes back to the pool.
//!
//! The guard sends `BEGIN`, `COMMIT` and `ROLLBACK` itself. SQLx's own
//! transaction cannot replace it: a `BEGIN` cancelled before its answer leaves
//! that transaction unaware it may be open, and its connection returns to the
//! pool with the transaction, or the pending isolation, still in place.

use std::ops::{Deref, DerefMut};

use sqlx::{MySql, MySqlConnection, MySqlPool, pool::PoolConnection};

use super::IsolationLevel;
use crate::error::{ConnectorError as Error, Result};

/// MySQL transaction storage shared by the executor's query helpers.
///
/// Both variants dereference to the transaction's connection, preserving support
/// for externally opened SQLx transactions alongside the pooled opener.
pub(super) enum MysqlTransaction {
    /// An already-open transaction supplied by the caller.
    Sqlx(sqlx::Transaction<'static, MySql>),
    /// A transaction whose isolation setup and connection are owned here.
    Pooled(PooledMysqlTransaction),
}

/// Determines the cleanup required when a pooled transaction is dropped.
enum State {
    /// Isolation may be pending or `BEGIN` may be awaiting acknowledgement.
    Preparing,
    /// `BEGIN` succeeded; dropping the guard must roll the transaction back.
    Open,
    /// Commit or rollback succeeded; the connection can return to the pool.
    Closed,
}

/// Owns a pooled connection from preparation through transaction completion.
///
/// The connection stays inside this guard while `BEGIN` runs, so cancellation
/// cannot return a pending isolation override to the pool.
pub(super) struct PooledMysqlTransaction {
    /// Always present until `Drop` takes it to close or roll it back.
    connection: Option<PoolConnection<MySql>>,
    state: State,
}

impl PooledMysqlTransaction {
    /// Acquire a connection and optionally set isolation for its next transaction.
    ///
    /// The returned guard is still preparing: dropping it before a successful
    /// `BEGIN` discards the connection, including on setup errors or cancellation.
    async fn prepare(pool: &MySqlPool, isolation: Option<IsolationLevel>) -> Result<Self> {
        let mut tx =
            Self {
                connection: Some(pool.acquire().await.map_err(|e| {
                    Error::connection(e, "Failed to acquire transaction connection")
                })?),
                state: State::Preparing,
            };
        if let Some(isolation) = isolation {
            sqlx::raw_sql(isolation.set_transaction_sql())
                .execute(tx.connection_mut())
                .await
                .map_err(|e| Error::database(e, "SET ISOLATION failed"))?;
        }
        Ok(tx)
    }

    fn connection_mut(&mut self) -> &mut MySqlConnection {
        self.connection
            .as_deref_mut()
            .expect("the connection is only taken on drop")
    }

    /// Commit and release the connection after the server acknowledges it.
    ///
    /// On error or cancellation, the open guard still rolls back on drop.
    async fn commit(mut self) -> std::result::Result<(), sqlx::Error> {
        sqlx::raw_sql("COMMIT")
            .execute(self.connection_mut())
            .await?;
        self.state = State::Closed;
        Ok(())
    }

    /// Roll back and release the connection after the server acknowledges it.
    ///
    /// On error or cancellation, the open guard still rolls back on drop.
    async fn rollback(mut self) -> std::result::Result<(), sqlx::Error> {
        sqlx::raw_sql("ROLLBACK")
            .execute(self.connection_mut())
            .await?;
        self.state = State::Closed;
        Ok(())
    }
}

impl Drop for PooledMysqlTransaction {
    /// Discard incomplete preparation or roll back an open transaction.
    fn drop(&mut self) {
        let Some(mut connection) = self.connection.take() else {
            return;
        };
        match self.state {
            // SET affects the next transaction, and BEGIN may have reached the
            // server without being acknowledged. Neither state may enter the pool.
            State::Preparing => connection.close_on_drop(),
            // The connection reaches the pool only once ROLLBACK has answered;
            // a connection that cannot roll back is closed, which rolls back.
            State::Open => match tokio::runtime::Handle::try_current() {
                Ok(runtime) => {
                    runtime.spawn(async move {
                        if sqlx::raw_sql("ROLLBACK")
                            .execute(&mut *connection)
                            .await
                            .is_err()
                        {
                            connection.close_on_drop();
                        }
                    });
                }
                Err(_) => connection.close_on_drop(),
            },
            State::Closed => {}
        }
    }
}

impl MysqlTransaction {
    /// Prepare isolation and begin a transaction on the same pooled connection.
    ///
    /// Errors or cancellation before `BEGIN` completes discard the connection.
    /// Successful transactions retain normal pool reuse after commit or rollback.
    pub(super) async fn begin(pool: &MySqlPool, isolation: Option<IsolationLevel>) -> Result<Self> {
        let mut tx = PooledMysqlTransaction::prepare(pool, isolation).await?;
        sqlx::raw_sql("BEGIN")
            .execute(tx.connection_mut())
            .await
            .map_err(|e| Error::connection(e, "Failed to begin transaction"))?;
        tx.state = State::Open;
        Ok(Self::Pooled(tx))
    }

    /// Consume the handle and commit through its owning transaction implementation.
    pub(super) async fn commit(self) -> std::result::Result<(), sqlx::Error> {
        match self {
            Self::Sqlx(tx) => tx.commit().await,
            Self::Pooled(tx) => tx.commit().await,
        }
    }

    /// Consume the handle and roll back through its owning transaction implementation.
    pub(super) async fn rollback(self) -> std::result::Result<(), sqlx::Error> {
        match self {
            Self::Sqlx(tx) => tx.rollback().await,
            Self::Pooled(tx) => tx.rollback().await,
        }
    }
}

impl Deref for MysqlTransaction {
    type Target = MySqlConnection;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Sqlx(tx) => tx,
            Self::Pooled(tx) => tx
                .connection
                .as_deref()
                .expect("the connection is only taken on drop"),
        }
    }
}

impl DerefMut for MysqlTransaction {
    fn deref_mut(&mut self) -> &mut Self::Target {
        match self {
            Self::Sqlx(tx) => tx,
            Self::Pooled(tx) => tx.connection_mut(),
        }
    }
}

#[cfg(test)]
mod tests;
