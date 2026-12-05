//! Interactive transactions: their registry, lifetime and the implicit
//! transaction the engine opens around a multi-statement write.

use std::sync::Arc;
use std::time::{Duration, Instant};

use nautilus_connector::transaction::SavepointCommand;
use nautilus_connector::{Client, RowStream, TransactionExecutor};
use nautilus_dialect::{MysqlDialect, PostgresDialect, Sql, SqliteDialect};
use nautilus_protocol::ProtocolError;
use tokio::sync::{Mutex, OwnedMutexGuard};

use crate::state::{DatabaseClient, EngineState};

const EXPIRED_TRANSACTION_RETENTION: Duration = Duration::from_secs(60);

/// An active interactive transaction managed by the engine.
#[derive(Clone)]
pub struct ActiveTransaction {
    /// The transaction-scoped database client.
    pub client: TransactionClient,
    /// When this transaction was started.
    pub created_at: Instant,
    /// Maximum lifetime before auto-rollback, or `None` for a transaction the
    /// engine opened around one request, which ends with that request.
    pub timeout: Option<Duration>,
}

impl ActiveTransaction {
    fn has_expired(&self) -> bool {
        self.timeout
            .is_some_and(|timeout| self.created_at.elapsed() > timeout)
    }
}

/// A transaction-scoped database client shared across all backends.
pub type TransactionClient = Client<TransactionExecutor>;

tokio::task_local! {
    static ATOMIC_TRANSACTION: Arc<Mutex<()>>;
    static IMPLICIT_TRANSACTION_ID: String;
}

pub(super) fn query_event_transaction_id(id: Option<&str>) -> Option<&str> {
    id.filter(|id| {
        IMPLICIT_TRANSACTION_ID
            .try_with(|implicit| implicit.as_str() != *id)
            .unwrap_or(true)
    })
}

pub(super) struct TransactionAccess {
    client: TransactionClient,
    permit: Option<OwnedMutexGuard<()>>,
}

impl TransactionAccess {
    pub(super) fn executor(&self) -> &TransactionExecutor {
        self.client.executor()
    }

    pub(super) fn stream(self, sql: Sql) -> RowStream<'static> {
        self.client
            .executor()
            .execute_owned_locked(sql, self.permit)
    }
}

/// Keep exclusive access until the savepoint has been cleaned up, including
/// when cancellation drops the future while SQL is still in flight.
struct SavepointRecovery {
    access: TransactionAccess,
    savepoint: uuid::Uuid,
    finished: bool,
}

impl SavepointRecovery {
    async fn execute(&self, command: SavepointCommand) -> Result<(), ProtocolError> {
        self.access
            .executor()
            .execute_savepoint(command, self.savepoint)
            .await
            .map_err(|error| crate::state::database::connector_to_protocol(error, "Savepoint"))
    }
}

impl Drop for SavepointRecovery {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        // A reentrant savepoint is covered by the enclosing operation's recovery.
        let Some(permit) = self.access.permit.take() else {
            return;
        };
        let client = self.access.client.clone();
        let savepoint = self.savepoint;
        tokio::spawn(async move {
            let _permit = permit;
            let executor = client.executor();
            if executor
                .execute_savepoint(SavepointCommand::Rollback, savepoint)
                .await
                .is_err()
                || executor
                    .execute_savepoint(SavepointCommand::Release, savepoint)
                    .await
                    .is_err()
            {
                let _ = executor.rollback().await;
            }
        });
    }
}

/// Deregisters an engine-owned transaction if its future is cancelled.
struct ImplicitTransactionGuard<'a> {
    state: &'a EngineState,
    id: &'a str,
}

impl Drop for ImplicitTransactionGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut registry) = self.state.transactions.try_lock() {
            registry.remove(self.id);
        } else {
            let registry = Arc::clone(&self.state.transactions);
            let id = self.id.to_owned();
            tokio::spawn(async move {
                registry.lock().await.remove(&id);
            });
        }
    }
}

impl EngineState {
    /// Run `operation` on one connection, opening a transaction for it when the
    /// caller did not supply one.
    ///
    /// An implicit transaction is committed when `operation` returns `Ok` and
    /// rolled back otherwise; a caller-supplied one is left open, since its
    /// lifetime belongs to whoever started it. Statements that have to observe
    /// each other — an insert and the read-back of the key it generated, a
    /// parent row and the children hung from it — must share a connection, and
    /// the pool hands out a different one per statement.
    ///
    /// An implicit transaction has no deadline: like a single statement, it
    /// lasts as long as the request that opened it, and cancelling the request
    /// rolls it back.
    pub async fn in_transaction<T, F, Fut>(
        &self,
        transaction_id: Option<&str>,
        operation: F,
    ) -> Result<T, ProtocolError>
    where
        F: FnOnce(String) -> Fut,
        Fut: std::future::Future<Output = Result<T, ProtocolError>>,
    {
        if let Some(id) = transaction_id {
            return operation(id.to_string()).await;
        }

        self.in_new_transaction(None, None, |id| {
            IMPLICIT_TRANSACTION_ID.scope(id.clone(), operation(id))
        })
        .await
    }

    /// Run an operation in an engine-owned transaction, rolled back after
    /// `timeout` if one is given.
    pub(crate) async fn in_new_transaction<T, F, Fut>(
        &self,
        timeout: Option<Duration>,
        isolation: Option<nautilus_protocol::IsolationLevel>,
        operation: F,
    ) -> Result<T, ProtocolError>
    where
        F: FnOnce(String) -> Fut,
        Fut: std::future::Future<Output = Result<T, ProtocolError>>,
    {
        let id = uuid::Uuid::new_v4().to_string();
        self.open_transaction(id.clone(), timeout, isolation)
            .await?;
        let guard = ImplicitTransactionGuard {
            state: self,
            id: &id,
        };

        let outcome = match operation(id.clone()).await {
            Ok(value) => self.commit_transaction(&id).await.map(|()| value),
            Err(error) => {
                let _ = self.rollback_transaction(&id).await;
                Err(error)
            }
        };
        std::mem::forget(guard);
        outcome
    }

    /// Run `operation` on one connection so that, when it fails, nothing it
    /// wrote is left behind.
    ///
    /// With no `transaction_id` that is [`Self::in_transaction`]. In a
    /// transaction of the caller's, a savepoint taken first is rolled back to
    /// on failure, which leaves the caller's transaction as it was and still
    /// open — as a single failing statement would.
    pub(crate) async fn atomically<T, F, Fut>(
        &self,
        transaction_id: Option<&str>,
        operation: F,
    ) -> Result<T, ProtocolError>
    where
        F: FnOnce(String) -> Fut,
        Fut: std::future::Future<Output = Result<T, ProtocolError>>,
    {
        let Some(id) = transaction_id else {
            return self.in_transaction(None, operation).await;
        };

        let access = self.transaction_client_for_request(id).await?;
        let operation_lock = Arc::clone(access.executor().operation_lock());
        ATOMIC_TRANSACTION
            .scope(operation_lock, async move {
                let mut recovery = SavepointRecovery {
                    access,
                    savepoint: uuid::Uuid::new_v4(),
                    finished: false,
                };
                recovery.execute(SavepointCommand::Create).await?;
                let outcome = operation(id.to_string()).await;
                if outcome.is_err() && recovery.execute(SavepointCommand::Rollback).await.is_err() {
                    return outcome;
                }
                let released = recovery.execute(SavepointCommand::Release).await;
                recovery.finished = released.is_ok();
                outcome.and_then(|value| released.map(|()| value))
            })
            .await
    }

    /// Begin a new interactive transaction.
    pub async fn begin_transaction(
        &self,
        id: String,
        timeout: Duration,
        isolation_level: Option<nautilus_protocol::IsolationLevel>,
    ) -> Result<(), ProtocolError> {
        self.open_transaction(id, Some(timeout), isolation_level)
            .await
    }

    async fn open_transaction(
        &self,
        id: String,
        timeout: Option<Duration>,
        isolation_level: Option<nautilus_protocol::IsolationLevel>,
    ) -> Result<(), ProtocolError> {
        let isolation = isolation_level.map(connector_isolation_level);
        let tx_client = match self.client() {
            DatabaseClient::Postgres(c) => {
                let tx_exec = TransactionExecutor::begin_postgres(c.executor().pool(), isolation)
                    .await
                    .map_err(|e| ProtocolError::TransactionFailed(e.to_string()))?;
                Client::new(PostgresDialect, tx_exec)
            }
            DatabaseClient::Mysql(c) => {
                let tx_exec = TransactionExecutor::begin_mysql(c.executor().pool(), isolation)
                    .await
                    .map_err(|e| ProtocolError::TransactionFailed(e.to_string()))?;
                Client::new(MysqlDialect, tx_exec)
            }
            DatabaseClient::Sqlite(c) => {
                // SQLite has no SET TRANSACTION ISOLATION LEVEL to apply.
                let tx_exec = TransactionExecutor::begin_sqlite(c.executor().pool())
                    .await
                    .map_err(|e| ProtocolError::TransactionFailed(e.to_string()))?;
                Client::new(SqliteDialect, tx_exec)
            }
        };

        let active = ActiveTransaction {
            client: tx_client,
            created_at: Instant::now(),
            timeout,
        };

        self.expired_transactions.lock().await.remove(&id);
        self.transactions.lock().await.insert(id, active);
        Ok(())
    }

    /// Register an already-open transaction client so engine requests can reuse it.
    ///
    /// This is used by embedded generated clients that manage the database
    /// transaction outside the engine but still want all query semantics to flow
    /// through the engine handlers.
    pub async fn register_external_transaction(
        &self,
        id: String,
        client: TransactionClient,
        timeout: Duration,
    ) {
        let active = ActiveTransaction {
            client,
            created_at: Instant::now(),
            timeout: Some(timeout),
        };

        self.expired_transactions.lock().await.remove(&id);
        self.transactions.lock().await.insert(id, active);
    }

    /// Remove a previously registered external transaction without committing it.
    ///
    /// The caller remains responsible for committing or rolling back the actual
    /// database transaction.
    pub async fn unregister_external_transaction(&self, id: &str) {
        self.transactions.lock().await.remove(id);
        self.expired_transactions.lock().await.remove(id);
    }

    /// Commit a transaction by ID and remove it from the map.
    pub async fn commit_transaction(&self, id: &str) -> Result<(), ProtocolError> {
        let _access = self.transaction_client_for_request(id).await?;
        let active = self.take_transaction(id).await?;
        if active.has_expired() {
            self.expire_active_transaction(id, active).await;
            return Err(Self::transaction_timeout_error(id));
        }
        active
            .client
            .executor()
            .commit()
            .await
            .map_err(|e| ProtocolError::TransactionFailed(format!("Commit failed: {}", e)))
    }

    /// Rollback a transaction by ID and remove it from the map.
    pub async fn rollback_transaction(&self, id: &str) -> Result<(), ProtocolError> {
        let _access = self.transaction_client_for_request(id).await?;
        let active = self.take_transaction(id).await?;
        if active.has_expired() {
            self.expire_active_transaction(id, active).await;
            return Err(Self::transaction_timeout_error(id));
        }
        active
            .client
            .executor()
            .rollback()
            .await
            .map_err(|e| ProtocolError::TransactionFailed(format!("Rollback failed: {}", e)))
    }

    /// Expire (rollback + remove) a timed-out transaction.
    async fn expire_transaction(&self, id: &str) {
        // Not inlined into `if let`: the guard would then be held across the rollback.
        let removed = self.transactions.lock().await.remove(id);
        if let Some(active) = removed {
            self.expire_active_transaction(id, active).await;
        }
    }

    /// Reap all timed-out transactions. Called periodically by the engine.
    pub async fn reap_expired_transactions(&self) {
        let expired: Vec<(String, ActiveTransaction)> = {
            let mut txs = self.transactions.lock().await;
            let expired_ids: Vec<String> = txs
                .iter()
                .filter(|(_, tx)| tx.has_expired())
                .map(|(id, _)| id.clone())
                .collect();
            expired_ids
                .into_iter()
                .filter_map(|id| txs.remove(&id).map(|active| (id, active)))
                .collect()
        };
        for (id, active) in expired {
            tracing::warn!(transaction_id = %id, "reaping expired transaction");
            self.expire_active_transaction(&id, active).await;
        }
    }

    fn transaction_timeout_error(id: &str) -> ProtocolError {
        ProtocolError::TransactionTimeout(format!("Transaction '{}' timed out", id))
    }

    fn transaction_not_found_error(id: &str) -> ProtocolError {
        ProtocolError::TransactionNotFound(format!("Transaction '{}' not found", id))
    }

    async fn transaction_lookup_error(&self, id: &str) -> ProtocolError {
        let mut expired = self.expired_transactions.lock().await;
        expired.retain(|_, expired_at| expired_at.elapsed() <= EXPIRED_TRANSACTION_RETENTION);
        if expired.contains_key(id) {
            Self::transaction_timeout_error(id)
        } else {
            Self::transaction_not_found_error(id)
        }
    }

    pub(super) async fn transaction_client_for_request(
        &self,
        id: &str,
    ) -> Result<TransactionAccess, ProtocolError> {
        let client = self.lookup_transaction_client(id).await?;
        let lock = client.executor().operation_lock();
        if ATOMIC_TRANSACTION
            .try_with(|current| Arc::ptr_eq(current, lock))
            .unwrap_or(false)
        {
            return Ok(TransactionAccess {
                client,
                permit: None,
            });
        }
        let permit = Arc::clone(lock).lock_owned().await;
        let current = self.lookup_transaction_client(id).await?;
        if !Arc::ptr_eq(current.executor().operation_lock(), lock) {
            return Err(Self::transaction_not_found_error(id));
        }
        Ok(TransactionAccess {
            client,
            permit: Some(permit),
        })
    }

    async fn lookup_transaction_client(
        &self,
        id: &str,
    ) -> Result<TransactionClient, ProtocolError> {
        enum TransactionLookup {
            Ready(TransactionClient),
            TimedOut,
            Missing,
        }

        let lookup = {
            let txs = self.transactions.lock().await;
            match txs.get(id) {
                Some(active) if active.has_expired() => TransactionLookup::TimedOut,
                Some(active) => TransactionLookup::Ready(active.client.clone()),
                None => TransactionLookup::Missing,
            }
        };

        match lookup {
            TransactionLookup::Ready(client) => Ok(client),
            TransactionLookup::TimedOut => {
                self.expire_transaction(id).await;
                Err(Self::transaction_timeout_error(id))
            }
            TransactionLookup::Missing => Err(self.transaction_lookup_error(id).await),
        }
    }

    async fn take_transaction(&self, id: &str) -> Result<ActiveTransaction, ProtocolError> {
        let removed = self.transactions.lock().await.remove(id);
        match removed {
            Some(active) => Ok(active),
            None => Err(self.transaction_lookup_error(id).await),
        }
    }

    async fn expire_active_transaction(&self, id: &str, active: ActiveTransaction) {
        {
            let mut expired = self.expired_transactions.lock().await;
            expired.retain(|_, expired_at| expired_at.elapsed() <= EXPIRED_TRANSACTION_RETENTION);
            expired.insert(id.to_string(), Instant::now());
        }
        let _ = active.client.executor().rollback().await;
    }
}

/// Map the protocol's isolation level onto the connector's.
fn connector_isolation_level(
    level: nautilus_protocol::IsolationLevel,
) -> nautilus_connector::IsolationLevel {
    match level {
        nautilus_protocol::IsolationLevel::ReadUncommitted => {
            nautilus_connector::IsolationLevel::ReadUncommitted
        }
        nautilus_protocol::IsolationLevel::ReadCommitted => {
            nautilus_connector::IsolationLevel::ReadCommitted
        }
        nautilus_protocol::IsolationLevel::RepeatableRead => {
            nautilus_connector::IsolationLevel::RepeatableRead
        }
        nautilus_protocol::IsolationLevel::Serializable => {
            nautilus_connector::IsolationLevel::Serializable
        }
    }
}
