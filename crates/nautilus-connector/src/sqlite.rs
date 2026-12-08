//! SQLite executor implementation.

use crate::error::{ConnectorError as Error, Result};
use crate::single_row::{SingleRowExpectation, fetch_single_row};
use crate::{ConnectorPoolOptions, Executor, Row, SqliteRowStream, SqlxQuery};
use futures::future::BoxFuture;
use nautilus_core::Value;
use nautilus_dialect::Sql;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePool, SqlitePoolOptions};

#[allow(unsafe_code)]
mod decimal_arithmetic;
pub use decimal_arithmetic::SQLITE_DECIMAL_ARITHMETIC;

/// SQLite executor using sqlx.
///
/// Manages a connection pool and executes queries against SQLite databases.
///
/// ## Example
///
/// ```no_run
/// use nautilus_connector::{ConnectorResult, SqliteExecutor};
///
/// # async fn example() -> ConnectorResult<()> {
/// let on_disk = SqliteExecutor::new("sqlite:mydb.db").await?;
/// let in_memory = SqliteExecutor::new("sqlite::memory:").await?;
/// # let _ = (on_disk, in_memory);
/// # Ok(())
/// # }
/// ```
pub struct SqliteExecutor {
    pool: SqlitePool,
}

impl SqliteExecutor {
    /// Create a new SQLite executor with a connection pool.
    ///
    /// ## Parameters
    ///
    /// - `url`: SQLite connection URL (e.g., `sqlite:mydb.db` or `sqlite::memory:`)
    ///
    /// ## Errors
    ///
    /// Returns `ConnectorError::Connection` if the pool cannot be created.
    pub async fn new(url: &str) -> Result<Self> {
        Self::new_with_options(url, ConnectorPoolOptions::default()).await
    }

    /// Create a new SQLite executor with explicit pool overrides.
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
            let connect_options = pool_options.apply_to_sqlite_connect_options(
                url.parse::<SqliteConnectOptions>()
                    .map_err(|e| Error::connection(e, "Invalid SQLite connection options"))?,
            );
            let pool = pool_options
                .apply_to(SqlitePoolOptions::new().max_connections(5))?
                .after_connect(|conn, _| Box::pin(decimal_arithmetic::register(conn)))
                .connect_with(connect_options)
                .await
                .map_err(|e| Error::connection(e, "Failed to connect to SQLite"))?;

            Ok(Self { pool })
        })
    }

    /// Get a reference to the underlying connection pool.
    pub fn pool(&self) -> &SqlitePool {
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

            let sqlite_rows = query
                .fetch_all(&mut *conn)
                .await
                .map_err(|e| Error::database(e, "Query execution failed"))?;

            drop(conn);

            crate::sqlite_stream::decode_rows(&sqlite_rows)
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

            let sqlite_rows = fetch_query
                .fetch_all(&mut *conn)
                .await
                .map_err(|e| Error::database(e, "Fetch failed"))?;

            drop(conn);

            crate::sqlite_stream::decode_rows(&sqlite_rows)
        })
    }
}

/// [`Executor`] implementation backed by a SQLite connection pool.
impl Executor for SqliteExecutor {
    type Row<'conn>
        = Row
    where
        Self: 'conn;
    type RowStream<'conn>
        = SqliteRowStream<'conn>
    where
        Self: 'conn;

    fn db_system_name(&self) -> &'static str {
        "sqlite"
    }

    fn execute<'conn>(&'conn self, sql: &'conn Sql) -> Self::RowStream<'conn> {
        crate::streaming::spawn_streaming_query(crate::streaming::StreamingQuery::<
            sqlx::Sqlite,
            _,
            _,
        > {
            pool: self.pool.clone(),
            sql_text: sql.text.clone(),
            params: sql.params.clone(),
            bind: bind_value,
            decode: crate::sqlite_stream::streaming_decoder(),
            query_context: "Query execution failed",
            persistent: sql.persistent,
        })
    }

    fn execute_owned(&self, sql: Sql) -> crate::row_stream::RowStream<'static> {
        crate::streaming::spawn_streaming_query(crate::streaming::StreamingQuery::<
            sqlx::Sqlite,
            _,
            _,
        > {
            pool: self.pool.clone(),
            sql_text: sql.text,
            params: sql.params,
            bind: bind_value,
            decode: crate::sqlite_stream::streaming_decoder(),
            query_context: "Query execution failed",
            persistent: sql.persistent,
        })
    }

    fn execute_and_fetch<'conn>(
        &'conn self,
        mutation: &'conn Sql,
        fetch: &'conn Sql,
    ) -> Self::RowStream<'conn> {
        SqliteRowStream::from_rows_future(self.execute_and_fetch_collect_internal(mutation, fetch))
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

            let row = fetch_single_row::<sqlx::Sqlite, _, _, _>(
                &mut *conn,
                sql,
                bind_value,
                crate::sqlite_stream::decode_row_internal,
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

            let row = fetch_single_row::<sqlx::Sqlite, _, _, _>(
                &mut *conn,
                sql,
                bind_value,
                crate::sqlite_stream::decode_row_internal,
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

/// Whether a SQLite `DECIMAL` column stores `decimal` as written and reads it
/// back unchanged.
///
/// SQLite has no decimal type. The column holds a whole number that fits in 64
/// bits as an integer, which [`bind_value`] binds it as, and anything else as a
/// 64-bit float, which keeps [`f64::DIGITS`] significant digits.
pub fn sqlite_keeps_decimal(decimal: &rust_decimal::Decimal) -> bool {
    if whole_i64(decimal).is_some() {
        return true;
    }
    let mut mantissa = decimal.mantissa().unsigned_abs();
    if mantissa == 0 {
        return true;
    }
    while mantissa.is_multiple_of(10) {
        mantissa /= 10;
    }
    mantissa.ilog10() < f64::DIGITS
}

fn whole_i64(decimal: &rust_decimal::Decimal) -> Option<i64> {
    decimal
        .is_integer()
        .then(|| i64::try_from(*decimal).ok())
        .flatten()
}

/// Binds a [`Value`] to a SQLite sqlx query as a typed parameter.
///
/// `Decimal`, `DateTime`, and `Uuid` are serialized to strings because SQLite
/// has no native support for those types.  Arrays are serialized as JSON strings.
///
/// A whole `Decimal` that fits in 64 bits is bound as an integer. A `DECIMAL`
/// column converts the text `12345678901234567.00` through a float, which
/// keeps 15 significant digits, and stores it as `12345678901234568`.
pub(crate) fn bind_value(
    query: SqlxQuery<sqlx::Sqlite>,
    value: &Value,
) -> Result<SqlxQuery<sqlx::Sqlite>> {
    match value {
        Value::Null | Value::TypedNull(_) => Ok(query.bind(None::<String>)),
        Value::Bool(b) => Ok(query.bind(b)),
        Value::I32(i) => Ok(query.bind(i)),
        Value::I64(i) => Ok(query.bind(i)),
        Value::F64(f) => Ok(query.bind(f)),
        Value::F32(f) => Ok(query.bind(f)),
        Value::Decimal(d) => Ok(match whole_i64(d) {
            Some(whole) => query.bind(whole),
            None => query.bind(d.to_string()),
        }),
        Value::WideDecimal(text) => Ok(query.bind(text.as_str())),
        Value::DateTime(dt) => Ok(query.bind(nautilus_core::IsoDateTime(*dt).to_string())),
        Value::DateTimeTz(dt) => {
            Ok(query
                .bind(nautilus_core::IsoDateTime(nautilus_core::utc_wall_time(*dt)).to_string()))
        }
        Value::Date(d) => Ok(query.bind(nautilus_core::IsoDate(*d).to_string())),
        Value::Time(t) => Ok(query.bind(nautilus_core::IsoTime(*t).to_string())),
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
