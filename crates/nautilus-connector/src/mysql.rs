//! MySQL executor implementation.

use std::time::Duration;

use crate::address::first_reachable_address;
use crate::error::{ConnectorError as Error, Result};
use crate::single_row::{SingleRowExpectation, fetch_single_row};
use crate::utils::WholeMicroseconds;
use crate::{ConnectorPoolOptions, Executor, MysqlRowStream, Row, SqlxQuery};
use futures::future::BoxFuture;
use nautilus_core::Value;
use nautilus_dialect::Sql;
use sqlx::mysql::{MySqlConnectOptions, MySqlPool, MySqlPoolOptions, MySqlSslMode};

/// Bound on the connection opened only to explain why the pool did not open.
const DIAGNOSTIC_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Connect to the address of the host that answers first (see
/// [`crate::address`]), unless the connection uses a Unix socket or
/// `ssl-mode=VERIFY_IDENTITY` needs the host name to verify the certificate.
async fn with_reachable_host(options: MySqlConnectOptions) -> MySqlConnectOptions {
    if options.get_socket().is_some()
        || matches!(options.get_ssl_mode(), MySqlSslMode::VerifyIdentity)
    {
        return options;
    }
    match first_reachable_address(options.get_host(), options.get_port()).await {
        Some(ip) => options.host(&ip.to_string()),
        None => options,
    }
}

/// MySQL executor using sqlx.
///
/// Manages a connection pool and executes queries against MySQL databases.
///
/// ## Example
///
/// ```no_run
/// use nautilus_connector::{ConnectorResult, MysqlExecutor};
///
/// # async fn example() -> ConnectorResult<()> {
/// let executor = MysqlExecutor::new("mysql://user:pass@localhost/mydb").await?;
/// # let _ = executor;
/// # Ok(())
/// # }
/// ```
pub struct MysqlExecutor {
    pool: MySqlPool,
}

impl MysqlExecutor {
    /// Create a new MySQL executor with a connection pool.
    ///
    /// ## Parameters
    ///
    /// - `url`: MySQL connection URL (e.g., `mysql://user:pass@localhost/mydb`)
    ///
    /// ## Errors
    ///
    /// Returns `ConnectorError::Connection` if the pool cannot be created.
    pub async fn new(url: &str) -> Result<Self> {
        Self::new_with_options(url, ConnectorPoolOptions::default()).await
    }

    /// Create a new MySQL executor with explicit pool overrides.
    ///
    /// Any override not provided keeps the same default used by [`Self::new`].
    ///
    /// The future is boxed: SQLx's connection setup nests deep enough that,
    /// inlined, it pushes a caller's future past the compiler's default
    /// recursion limit (128) when the caller computes its layout.
    pub fn new_with_options(
        url: &str,
        pool_options: ConnectorPoolOptions,
    ) -> BoxFuture<'_, Result<Self>> {
        Box::pin(async move {
            let options =
                pool_options.apply_to_mysql_pool(MySqlPoolOptions::new().max_connections(5))?;
            let connect_options = with_reachable_host(
                pool_options.apply_to_mysql_connect_options(
                    url.parse::<MySqlConnectOptions>()
                        .map_err(|e| Error::connection(e, "Invalid MySQL connection options"))?,
                ),
            )
            .await;
            let pool = options.connect_with(connect_options.clone()).await;

            let pool = match pool {
                Ok(pool) => pool,
                Err(error) => return Err(Self::connect_error(error, &connect_options).await),
            };

            Ok(Self { pool })
        })
    }

    /// Turn a pool-creation failure into an error that names the real cause.
    ///
    /// sqlx reports a failure to open the pool's first connection as
    /// `PoolTimedOut`, which says only that the acquire timeout elapsed and
    /// hides whatever actually went wrong. Opening one connection directly
    /// recovers the underlying error, within a bound of its own so a host that
    /// never answers cannot hold the caller indefinitely.
    async fn connect_error(error: sqlx::Error, options: &MySqlConnectOptions) -> Error {
        if !matches!(error, sqlx::Error::PoolTimedOut) {
            return Error::connection(error, "Failed to connect to MySQL");
        }

        let attempt = tokio::time::timeout(
            DIAGNOSTIC_CONNECT_TIMEOUT,
            <sqlx::MySqlConnection as sqlx::Connection>::connect_with(options),
        );
        match attempt.await {
            Err(_) => Error::connection_msg(format!(
                "Failed to connect to MySQL: {}:{} did not answer within {}s",
                options.get_host(),
                options.get_port(),
                DIAGNOSTIC_CONNECT_TIMEOUT.as_secs()
            )),
            Ok(Err(cause)) => Error::connection(cause, "Failed to connect to MySQL"),
            Ok(Ok(_)) => Error::connection(
                error,
                "Failed to connect to MySQL within the pool acquire timeout",
            ),
        }
    }

    /// Get a reference to the underlying connection pool.
    pub fn pool(&self) -> &MySqlPool {
        &self.pool
    }

    /// Execute a raw SQL statement with no result rows (e.g., DDL).
    pub async fn execute_raw(&self, sql: &str) -> Result<()> {
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .persistent(false)
            .execute(&self.pool)
            .await
            .map(|_| ())
            .map_err(|e| Error::database(e, "DDL error"))
    }

    fn execute_collect_internal<'conn>(
        &'conn self,
        sql: &'conn Sql,
    ) -> BoxFuture<'conn, Result<Vec<Row>>> {
        Box::pin(async move {
            let mut conn = self
                .pool
                .acquire()
                .await
                .map_err(|e| Error::connection(e, "Failed to acquire connection"))?;

            let mut query =
                sqlx::query(sqlx::AssertSqlSafe(sql.text.as_str())).persistent(sql.persistent);
            for param in &sql.params {
                query = bind_value(query, param)?;
            }

            let mysql_rows = query
                .fetch_all(&mut *conn)
                .await
                .map_err(|e| Error::database(e, "Query execution failed"))?;

            drop(conn);

            crate::mysql_stream::decode_rows(&mysql_rows)
        })
    }

    fn execute_and_fetch_collect_internal<'conn>(
        &'conn self,
        mutation: &'conn Sql,
        fetch: &'conn Sql,
    ) -> BoxFuture<'conn, Result<Vec<Row>>> {
        Box::pin(async move {
            use sqlx::Executor as _;

            let mut conn = self
                .pool
                .acquire()
                .await
                .map_err(|e| Error::connection(e, "Failed to acquire connection"))?;

            let mut mutation_query = sqlx::query(sqlx::AssertSqlSafe(mutation.text.as_str()))
                .persistent(mutation.persistent);
            for param in &mutation.params {
                mutation_query = bind_value(mutation_query, param)?;
            }

            (&mut *conn)
                .execute(mutation_query)
                .await
                .map_err(|e| Error::database(e, "Mutation failed"))?;

            let mut fetch_query =
                sqlx::query(sqlx::AssertSqlSafe(fetch.text.as_str())).persistent(fetch.persistent);
            for param in &fetch.params {
                fetch_query = bind_value(fetch_query, param)?;
            }

            let mysql_rows = fetch_query
                .fetch_all(&mut *conn)
                .await
                .map_err(|e| Error::database(e, "Fetch failed"))?;

            drop(conn);

            crate::mysql_stream::decode_rows(&mysql_rows)
        })
    }
}

/// [`Executor`] implementation backed by a MySQL connection pool.
impl Executor for MysqlExecutor {
    type Row<'conn>
        = Row
    where
        Self: 'conn;
    type RowStream<'conn>
        = MysqlRowStream<'conn>
    where
        Self: 'conn;

    fn db_system_name(&self) -> &'static str {
        "mysql"
    }

    fn execute<'conn>(&'conn self, sql: &'conn Sql) -> Self::RowStream<'conn> {
        crate::streaming::spawn_streaming_query(crate::streaming::StreamingQuery::<
            sqlx::MySql,
            _,
            _,
        > {
            pool: self.pool.clone(),
            sql_text: sql.text.clone(),
            params: sql.params.clone(),
            bind: bind_value,
            decode: crate::mysql_stream::streaming_decoder(),
            query_context: "Query execution failed",
            persistent: sql.persistent,
        })
    }

    fn execute_owned(&self, sql: Sql) -> crate::row_stream::RowStream<'static> {
        crate::streaming::spawn_streaming_query(crate::streaming::StreamingQuery::<
            sqlx::MySql,
            _,
            _,
        > {
            pool: self.pool.clone(),
            sql_text: sql.text,
            params: sql.params,
            bind: bind_value,
            decode: crate::mysql_stream::streaming_decoder(),
            query_context: "Query execution failed",
            persistent: sql.persistent,
        })
    }

    fn execute_and_fetch<'conn>(
        &'conn self,
        mutation: &'conn Sql,
        fetch: &'conn Sql,
    ) -> Self::RowStream<'conn> {
        MysqlRowStream::from_rows_future(self.execute_and_fetch_collect_internal(mutation, fetch))
    }

    fn execute_collect<'conn>(
        &'conn self,
        sql: &'conn Sql,
    ) -> BoxFuture<'conn, Result<Vec<Self::Row<'conn>>>>
    where
        Self: 'conn,
    {
        self.execute_collect_internal(sql)
    }

    fn execute_one<'conn>(
        &'conn self,
        sql: &'conn Sql,
    ) -> BoxFuture<'conn, Result<Self::Row<'conn>>>
    where
        Self: 'conn,
    {
        Box::pin(async move {
            let mut conn = self
                .pool
                .acquire()
                .await
                .map_err(|e| Error::connection(e, "Failed to acquire connection"))?;

            let row = fetch_single_row::<sqlx::MySql, _, _, _>(
                &mut *conn,
                sql,
                bind_value,
                crate::mysql_stream::decode_row_internal,
                "Query execution failed",
                SingleRowExpectation::ExactlyOne,
            )
            .await?;

            drop(conn);
            // `ExactlyOne` already validated row_count == 1, so `row` is always
            // `Some` here; the fallback keeps this a graceful error, never a panic.
            row.ok_or_else(|| Error::database_msg("Expected exactly one row, got 0"))
        })
    }

    fn execute_optional<'conn>(
        &'conn self,
        sql: &'conn Sql,
    ) -> BoxFuture<'conn, Result<Option<Self::Row<'conn>>>>
    where
        Self: 'conn,
    {
        Box::pin(async move {
            let mut conn = self
                .pool
                .acquire()
                .await
                .map_err(|e| Error::connection(e, "Failed to acquire connection"))?;

            let row = fetch_single_row::<sqlx::MySql, _, _, _>(
                &mut *conn,
                sql,
                bind_value,
                crate::mysql_stream::decode_row_internal,
                "Query execution failed",
                SingleRowExpectation::ZeroOrOne,
            )
            .await?;

            drop(conn);
            Ok(row)
        })
    }

    impl_execute_affected!();
}

/// Binds a [`Value`] to a MySQL sqlx query as a typed parameter.
///
/// `Decimal`, `DateTime`, and `Uuid` are serialized to strings because the
/// MySQL driver has no native support for those types.  Arrays are serialized
/// as JSON strings.
pub(crate) fn bind_value(
    query: SqlxQuery<sqlx::MySql>,
    value: &Value,
) -> Result<SqlxQuery<sqlx::MySql>> {
    match value {
        Value::Null | Value::TypedNull(_) => Ok(query.bind(None::<String>)),
        Value::Bool(b) => Ok(query.bind(b)),
        Value::I32(i) => Ok(query.bind(i)),
        Value::I64(i) => Ok(query.bind(i)),
        Value::F64(f) => Ok(query.bind(f)),
        Value::F32(f) => Ok(query.bind(f)),
        Value::Decimal(d) => Ok(query.bind(d.to_string())),
        Value::WideDecimal(text) => Ok(query.bind(text.as_str())),
        Value::DateTime(dt) => {
            Ok(query.bind(nautilus_core::IsoDateTime(dt.whole_microseconds()).to_string()))
        }
        Value::DateTimeTz(dt) => Ok(query.bind(
            nautilus_core::IsoDateTime(nautilus_core::utc_wall_time(dt.whole_microseconds()))
                .to_string(),
        )),
        Value::Date(d) => Ok(query.bind(nautilus_core::IsoDate(*d).to_string())),
        Value::Time(t) => {
            Ok(query.bind(nautilus_core::IsoTime(t.whole_microseconds()).to_string()))
        }
        Value::Interval(i) => Ok(query.bind(i.to_string())),
        Value::Uuid(u) => Ok(query.bind(u.to_string())),
        Value::String(s) => Ok(query.bind(s.as_str())),
        Value::Geometry(raw) | Value::Geography(raw) => Ok(query.bind(raw.as_str())),
        Value::Hstore(_) => Err(Error::database_msg(
            "HSTORE values are only supported on PostgreSQL",
        )),
        Value::Vector(_) => Err(Error::database_msg(
            "VECTOR values are only supported on PostgreSQL",
        )),
        Value::Bytes(b) => Ok(query.bind(b.as_slice())),
        Value::Json(j) => Ok(query.bind(j.to_string())),
        Value::Array(_) => Ok(query.bind(crate::utils::value_to_json(value).to_string())),
        Value::Extension { value, .. } | Value::Enum { value, .. } => {
            Ok(query.bind(value.as_str()))
        }
        Value::MappedEnum(value) => Ok(query.bind(value.db_label.as_str())),
        Value::Array2D(_) => Ok(query.bind(crate::utils::value_to_json(value).to_string())),
        Value::Composite { .. } => Err(Error::database_msg(
            "native composite-type values are only supported on PostgreSQL",
        )),
    }
}
