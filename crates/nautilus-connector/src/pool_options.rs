//! Shared connection-pool and statement-cache overrides for connector executors.

use std::time::Duration;

use sqlx::{
    Database, Executor,
    mysql::{MySqlConnectOptions, MySqlPoolOptions},
    pool::PoolOptions as SqlxPoolOptions,
    postgres::PgConnectOptions,
    sqlite::SqliteConnectOptions,
};

use crate::error::{ConnectorError, Result};

/// Optional overrides for the sqlx connection pool and statement cache used by
/// Nautilus executors.
///
/// Any field left unset preserves the backend-specific defaults used by
/// [`crate::PgExecutor::new`], [`crate::MysqlExecutor::new`], or
/// [`crate::SqliteExecutor::new`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConnectorPoolOptions {
    max_connections: Option<u32>,
    min_connections: Option<u32>,
    acquire_timeout: Option<Duration>,
    idle_timeout: Option<Option<Duration>>,
    test_before_acquire: Option<bool>,
    statement_cache_capacity: Option<usize>,
    statement_timeout: Option<Duration>,
}

impl ConnectorPoolOptions {
    /// Create an empty set of pool overrides.
    pub const fn new() -> Self {
        Self {
            max_connections: None,
            min_connections: None,
            acquire_timeout: None,
            idle_timeout: None,
            test_before_acquire: None,
            statement_cache_capacity: None,
            statement_timeout: None,
        }
    }

    /// Override the maximum number of pooled connections.
    pub fn max_connections(mut self, max_connections: u32) -> Self {
        self.max_connections = Some(max_connections);
        self
    }

    /// Override the minimum number of pooled connections kept warm.
    pub fn min_connections(mut self, min_connections: u32) -> Self {
        self.min_connections = Some(min_connections);
        self
    }

    /// Override the maximum time spent waiting for a pooled connection.
    pub fn acquire_timeout(mut self, acquire_timeout: Duration) -> Self {
        self.acquire_timeout = Some(acquire_timeout);
        self
    }

    /// Override the maximum idle duration for pooled connections.
    ///
    /// Pass `None` to disable idle reaping entirely.
    pub fn idle_timeout(mut self, idle_timeout: impl Into<Option<Duration>>) -> Self {
        self.idle_timeout = Some(idle_timeout.into());
        self
    }

    /// Override whether sqlx pings a connection before returning it from the pool.
    pub fn test_before_acquire(mut self, test_before_acquire: bool) -> Self {
        self.test_before_acquire = Some(test_before_acquire);
        self
    }

    /// Override the per-connection statement cache capacity used by sqlx.
    ///
    /// Set this to `0` to disable statement caching entirely.
    pub fn statement_cache_capacity(mut self, statement_cache_capacity: usize) -> Self {
        self.statement_cache_capacity = Some(statement_cache_capacity);
        self
    }

    /// Cap how long the *database* runs a single statement before aborting it.
    ///
    /// This is the only cancellation that reaches the server: dropping or
    /// aborting the client-side future leaves the query running to completion.
    /// Maps to `statement_timeout` on PostgreSQL and to `max_execution_time` on
    /// MySQL; SQLite has no equivalent and ignores it.
    ///
    /// A zero duration means "no limit" on both backends.
    pub fn statement_timeout(mut self, statement_timeout: Duration) -> Self {
        self.statement_timeout = Some(statement_timeout);
        self
    }

    /// Return the configured maximum-connection override, if any.
    pub const fn get_max_connections(&self) -> Option<u32> {
        self.max_connections
    }

    /// Return the configured minimum-connection override, if any.
    pub const fn get_min_connections(&self) -> Option<u32> {
        self.min_connections
    }

    /// Return the configured acquire-timeout override, if any.
    pub const fn get_acquire_timeout(&self) -> Option<Duration> {
        self.acquire_timeout
    }

    /// Return the configured idle-timeout override, if any.
    ///
    /// `None` means "use the executor default". `Some(None)` means "disable
    /// idle timeout". `Some(Some(duration))` sets a custom timeout.
    pub const fn get_idle_timeout(&self) -> Option<Option<Duration>> {
        self.idle_timeout
    }

    /// Return the configured `test_before_acquire` override, if any.
    pub const fn get_test_before_acquire(&self) -> Option<bool> {
        self.test_before_acquire
    }

    /// Return the configured statement-cache-capacity override, if any.
    pub const fn get_statement_cache_capacity(&self) -> Option<usize> {
        self.statement_cache_capacity
    }

    /// Return the configured server-side statement-timeout override, if any.
    pub const fn get_statement_timeout(&self) -> Option<Duration> {
        self.statement_timeout
    }

    pub(crate) fn apply_to<DB: Database>(
        &self,
        mut options: SqlxPoolOptions<DB>,
    ) -> Result<SqlxPoolOptions<DB>> {
        let max = self
            .max_connections
            .unwrap_or(options.get_max_connections());
        let min = self
            .min_connections
            .unwrap_or(options.get_min_connections());
        let problem = if max == 0 {
            Some("max_connections must be at least 1".to_string())
        } else if min > max {
            Some(format!(
                "min_connections ({min}) exceeds max_connections ({max})"
            ))
        } else {
            None
        };
        if let Some(problem) = problem {
            return Err(ConnectorError::connection(
                sqlx::Error::Configuration(problem.into()),
                "Invalid connection pool options",
            ));
        }
        if let Some(max_connections) = self.max_connections {
            options = options.max_connections(max_connections);
        }
        if let Some(min_connections) = self.min_connections {
            options = options.min_connections(min_connections);
        }
        if let Some(acquire_timeout) = self.acquire_timeout {
            options = options.acquire_timeout(acquire_timeout);
        }
        if let Some(idle_timeout) = self.idle_timeout {
            options = options.idle_timeout(idle_timeout);
        }
        if let Some(test_before_acquire) = self.test_before_acquire {
            options = options.test_before_acquire(test_before_acquire);
        }
        Ok(options)
    }

    pub(crate) fn apply_to_postgres_connect_options(
        &self,
        mut options: PgConnectOptions,
    ) -> PgConnectOptions {
        if let Some(statement_cache_capacity) = self.statement_cache_capacity {
            options = options.statement_cache_capacity(statement_cache_capacity);
        }
        if let Some(statement_timeout) = self.statement_timeout {
            options = options.options([("statement_timeout", statement_timeout.as_millis())]);
        }
        options
    }

    /// Apply the pool overrides and configure each MySQL session to reject
    /// values that overflow or would be truncated by a write.
    ///
    /// PostgreSQL carries `statement_timeout` in the startup packet, but MySQL
    /// has no connect option for `max_execution_time`, so it has to be set once
    /// per connection as it enters the pool.
    pub(crate) fn apply_to_mysql_pool(
        &self,
        options: MySqlPoolOptions,
    ) -> Result<MySqlPoolOptions> {
        let options = self.apply_to(options)?;
        let statement_timeout = self.statement_timeout;
        Ok(options.after_connect(move |connection, _metadata| {
            Box::pin(async move {
                connection
                    .execute(
                        "SET SESSION sql_mode = IF(\
                        FIND_IN_SET('STRICT_TRANS_TABLES', @@SESSION.sql_mode) OR \
                        FIND_IN_SET('STRICT_ALL_TABLES', @@SESSION.sql_mode), \
                        @@SESSION.sql_mode, \
                        CONCAT_WS(',', NULLIF(@@SESSION.sql_mode, ''), 'STRICT_TRANS_TABLES'))",
                    )
                    .await?;
                if let Some(timeout) = statement_timeout {
                    let set_timeout =
                        format!("SET SESSION max_execution_time = {}", timeout.as_millis());
                    connection.execute(sqlx::AssertSqlSafe(set_timeout)).await?;
                }
                Ok(())
            })
        }))
    }

    pub(crate) fn apply_to_mysql_connect_options(
        &self,
        mut options: MySqlConnectOptions,
    ) -> MySqlConnectOptions {
        if let Some(statement_cache_capacity) = self.statement_cache_capacity {
            options = options.statement_cache_capacity(statement_cache_capacity);
        }
        options
    }

    pub(crate) fn apply_to_sqlite_connect_options(
        &self,
        mut options: SqliteConnectOptions,
    ) -> SqliteConnectOptions {
        if let Some(statement_cache_capacity) = self.statement_cache_capacity {
            options = options.statement_cache_capacity(statement_cache_capacity);
        }
        options
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use sqlx::{
        ConnectOptions,
        mysql::MySqlConnectOptions,
        postgres::{PgConnectOptions, PgPoolOptions},
        sqlite::SqliteConnectOptions,
    };

    use super::ConnectorPoolOptions;

    #[test]
    fn apply_to_preserves_unspecified_backend_defaults() {
        let base = PgPoolOptions::new()
            .max_connections(10)
            .min_connections(1)
            .acquire_timeout(Duration::from_secs(10))
            .idle_timeout(Duration::from_secs(300))
            .test_before_acquire(true);

        let applied = ConnectorPoolOptions::new()
            .max_connections(24)
            .apply_to(base)
            .unwrap();

        assert_eq!(applied.get_max_connections(), 24);
        assert_eq!(applied.get_min_connections(), 1);
        assert_eq!(applied.get_acquire_timeout(), Duration::from_secs(10));
        assert_eq!(applied.get_idle_timeout(), Some(Duration::from_secs(300)));
        assert!(applied.get_test_before_acquire());
    }

    #[test]
    fn apply_to_rejects_invalid_effective_connection_limits() {
        let defaults = PgPoolOptions::new().max_connections(5).min_connections(1);
        for (options, expected) in [
            (
                ConnectorPoolOptions::new().max_connections(0),
                "max_connections must be at least 1",
            ),
            (
                ConnectorPoolOptions::new().min_connections(6),
                "min_connections (6) exceeds max_connections (5)",
            ),
            (
                ConnectorPoolOptions::new()
                    .max_connections(2)
                    .min_connections(5),
                "min_connections (5) exceeds max_connections (2)",
            ),
        ] {
            assert!(
                options
                    .apply_to(defaults.clone())
                    .unwrap_err()
                    .to_string()
                    .contains(expected)
            );
        }
        let options = ConnectorPoolOptions::new()
            .max_connections(1)
            .min_connections(1)
            .apply_to(defaults)
            .unwrap();
        assert_eq!(options.get_min_connections(), options.get_max_connections());
    }

    #[test]
    fn apply_to_can_disable_idle_timeout() {
        let base = PgPoolOptions::new().idle_timeout(Duration::from_secs(300));

        let applied = ConnectorPoolOptions::new()
            .idle_timeout(None)
            .apply_to(base)
            .unwrap();

        assert_eq!(applied.get_idle_timeout(), None);
    }

    #[test]
    fn apply_to_postgres_connect_options_sends_statement_timeout_at_startup() {
        let applied = ConnectorPoolOptions::new()
            .statement_timeout(Duration::from_millis(2_500))
            .apply_to_postgres_connect_options(
                "postgres://localhost/nautilus"
                    .parse::<PgConnectOptions>()
                    .expect("postgres url should parse"),
            );

        assert_eq!(applied.get_options(), Some("-c statement_timeout=2500"));
    }

    #[test]
    fn statement_timeout_is_unset_by_default() {
        assert_eq!(ConnectorPoolOptions::new().get_statement_timeout(), None);

        let applied = ConnectorPoolOptions::new().apply_to_postgres_connect_options(
            "postgres://localhost/nautilus"
                .parse::<PgConnectOptions>()
                .expect("postgres url should parse"),
        );
        assert_eq!(applied.get_options(), None);
    }

    #[test]
    fn apply_to_postgres_connect_options_can_override_statement_cache_capacity() {
        let applied = ConnectorPoolOptions::new()
            .statement_cache_capacity(7)
            .apply_to_postgres_connect_options(
                "postgres://localhost/nautilus"
                    .parse::<PgConnectOptions>()
                    .expect("postgres url should parse"),
            );

        let query = applied.to_url_lossy();
        assert_eq!(
            query
                .query_pairs()
                .find(|(key, _)| key == "statement-cache-capacity")
                .map(|(_, value)| value.into_owned())
                .as_deref(),
            Some("7")
        );
    }

    #[test]
    fn apply_to_mysql_connect_options_can_override_statement_cache_capacity() {
        let applied = ConnectorPoolOptions::new()
            .statement_cache_capacity(9)
            .apply_to_mysql_connect_options(
                "mysql://root:password@localhost/nautilus"
                    .parse::<MySqlConnectOptions>()
                    .expect("mysql url should parse"),
            );

        let query = applied.to_url_lossy();
        assert_eq!(
            query
                .query_pairs()
                .find(|(key, _)| key == "statement-cache-capacity")
                .map(|(_, value)| value.into_owned())
                .as_deref(),
            Some("9")
        );
    }

    #[test]
    fn apply_to_sqlite_connect_options_can_override_statement_cache_capacity() {
        let applied = ConnectorPoolOptions::new()
            .statement_cache_capacity(0)
            .apply_to_sqlite_connect_options(
                "sqlite://nautilus.db"
                    .parse::<SqliteConnectOptions>()
                    .expect("sqlite url should parse"),
            );

        assert!(
            format!("{applied:?}").contains("statement_cache_capacity: 0"),
            "sqlite connect options should reflect the overridden statement cache capacity: {applied:?}"
        );
    }
}
