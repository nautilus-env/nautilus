//! Error types for the Nautilus connector layer.
//!
//! Runtime execution failures (database errors, connection failures, row-decoding
//! problems) are represented here as [`ConnectorError`], keeping `nautilus-core`
//! free of any dependency on database driver concepts.

/// Classification of the underlying `sqlx::Error` discriminant.
///
/// Enables programmatic inspection of the original error category without
/// storing the non-`Clone` `sqlx::Error` itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SqlxErrorKind {
    /// Not originating from sqlx (e.g. logic errors, type mismatches).
    None,
    /// A database-level error (constraint violation, syntax error, etc.).
    Database,
    /// Unique constraint violation (e.g. duplicate key).
    UniqueConstraint,
    /// Foreign key constraint violation.
    ForeignKeyConstraint,
    /// Check constraint violation.
    CheckConstraint,
    /// NOT NULL constraint violation (inserting NULL into a non-nullable column).
    NullConstraint,
    /// Deadlock detected between concurrent transactions.
    Deadlock,
    /// A lock could not be obtained: requested with `NOWAIT`, or not granted
    /// within the lock timeout.
    LockNotAvailable,
    /// Serialization failure — transaction must be retried.
    SerializationFailure,
    /// The table, index, type or schema being created already exists.
    DuplicateObject,
    /// I/O error during communication.
    Io,
    /// TLS handshake failure.
    Tls,
    /// Protocol-level error.
    Protocol,
    /// Expected row was not found.
    RowNotFound,
    /// Requested type not found in the database.
    TypeNotFound,
    /// Column index out of bounds.
    ColumnIndexOutOfBounds,
    /// Named column not found.
    ColumnNotFound,
    /// Column decode failure.
    ColumnDecode,
    /// General decode failure.
    Decode,
    /// Connection pool timed out.
    PoolTimedOut,
    /// Connection pool was closed.
    PoolClosed,
    /// A background pool worker crashed.
    WorkerCrashed,
    /// Configuration error.
    Configuration,
}

impl SqlxErrorKind {
    /// Classify a `sqlx::Error` into its corresponding kind.
    pub fn from_sqlx(e: &sqlx::Error) -> Self {
        match e {
            sqlx::Error::Database(db_err) => {
                if db_err.is_unique_violation() {
                    SqlxErrorKind::UniqueConstraint
                } else if db_err.is_foreign_key_violation()
                    || is_sqlite_foreign_key_restrict(db_err.as_ref())
                {
                    SqlxErrorKind::ForeignKeyConstraint
                } else if db_err.is_check_violation() {
                    SqlxErrorKind::CheckConstraint
                } else {
                    // Detect NOT NULL, deadlock, lock and serialization failures via SQLState
                    // (PostgreSQL) or error message patterns (MySQL, SQLite).
                    let state = db_err.code();
                    let state = state.as_deref().unwrap_or("");
                    let msg = db_err.message();
                    if state == "23502"
                        || db_err
                            .try_downcast_ref::<sqlx::mysql::MySqlDatabaseError>()
                            .is_some_and(|error| error.number() == 1364)
                        || msg.contains("NOT NULL constraint")
                        || msg.contains("not-null constraint")
                        || msg.contains("cannot be null")
                    {
                        SqlxErrorKind::NullConstraint
                    } else if state == "40P01" || msg.to_ascii_lowercase().contains("deadlock") {
                        SqlxErrorKind::Deadlock
                    } else if state == "55P03" || is_mysql_lock_not_available(db_err.as_ref()) {
                        SqlxErrorKind::LockNotAvailable
                    } else if state == "40001"
                        || msg.to_ascii_lowercase().contains("serialization failure")
                        || msg.to_ascii_lowercase().contains("could not serialize")
                    {
                        SqlxErrorKind::SerializationFailure
                    } else if is_duplicate_object(db_err.as_ref(), state) {
                        SqlxErrorKind::DuplicateObject
                    } else {
                        SqlxErrorKind::Database
                    }
                }
            }
            sqlx::Error::Io(_) => SqlxErrorKind::Io,
            sqlx::Error::Tls(_) => SqlxErrorKind::Tls,
            sqlx::Error::Protocol(_) => SqlxErrorKind::Protocol,
            sqlx::Error::RowNotFound => SqlxErrorKind::RowNotFound,
            sqlx::Error::TypeNotFound { .. } => SqlxErrorKind::TypeNotFound,
            sqlx::Error::ColumnIndexOutOfBounds { .. } => SqlxErrorKind::ColumnIndexOutOfBounds,
            sqlx::Error::ColumnNotFound(_) => SqlxErrorKind::ColumnNotFound,
            sqlx::Error::ColumnDecode { .. } => SqlxErrorKind::ColumnDecode,
            sqlx::Error::Decode(_) => SqlxErrorKind::Decode,
            sqlx::Error::PoolTimedOut => SqlxErrorKind::PoolTimedOut,
            sqlx::Error::PoolClosed => SqlxErrorKind::PoolClosed,
            sqlx::Error::WorkerCrashed => SqlxErrorKind::WorkerCrashed,
            sqlx::Error::Configuration(_) => SqlxErrorKind::Configuration,
            // sqlx::Error is #[non_exhaustive]; new variants default to None
            #[allow(unreachable_patterns)]
            _ => SqlxErrorKind::None,
        }
    }
}

/// MySQL reports a lock it could not take as error 3572 (`FOR UPDATE NOWAIT`)
/// or 1205 (lock wait timeout), both under the generic SQLSTATE `HY000`, so
/// only the error number tells them apart. PostgreSQL uses SQLSTATE `55P03`
/// for both cases.
fn is_sqlite_foreign_key_restrict(db_err: &dyn sqlx::error::DatabaseError) -> bool {
    use sqlx::error::DatabaseError as _;

    // SQLite enforces RESTRICT using a trigger, which reports SQLITE_CONSTRAINT_TRIGGER.
    db_err
        .try_downcast_ref::<sqlx::sqlite::SqliteError>()
        .is_some_and(|error| {
            error.code().as_deref() == Some("1811")
                && error.message() == "FOREIGN KEY constraint failed"
        })
}

fn is_mysql_lock_not_available(db_err: &dyn sqlx::error::DatabaseError) -> bool {
    db_err
        .try_downcast_ref::<sqlx::mysql::MySqlDatabaseError>()
        .is_some_and(|err| matches!(err.number(), 3572 | 1205))
}

/// PostgreSQL reports an existing table, schema or other object through its
/// own SQLSTATEs; MySQL uses 1050 (table) and 1061 (index name) under the
/// generic `42S01`/`42000`; SQLite only says so in the message.
fn is_duplicate_object(db_err: &dyn sqlx::error::DatabaseError, state: &str) -> bool {
    if matches!(state, "42P07" | "42P06" | "42710") {
        return true;
    }
    if let Some(err) = db_err.try_downcast_ref::<sqlx::mysql::MySqlDatabaseError>() {
        return matches!(err.number(), 1050 | 1061);
    }
    db_err
        .try_downcast_ref::<sqlx::sqlite::SqliteError>()
        .is_some()
        && db_err.message().ends_with("already exists")
}

/// Error type for database connector operations.
///
/// This covers everything that can go wrong at *runtime* when talking to a
/// database. Query-building errors are represented by [`nautilus_core::Error`]
/// and can be wrapped via the [`ConnectorError::Core`] variant.
///
/// Each variant that originates from a sqlx error carries a [`SqlxErrorKind`]
/// discriminant for programmatic inspection (e.g. constraint violations vs I/O
/// errors) without storing the non-`Clone` `sqlx::Error` itself.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ConnectorError {
    /// A query was executed successfully but the database returned an error.
    #[error("Database error: {1}")]
    Database(SqlxErrorKind, String),
    /// Could not establish or acquire a database connection.
    #[error("Connection error: {1}")]
    Connection(SqlxErrorKind, String),
    /// A row could not be decoded into the expected Rust types.
    #[error("Row decode error: {1}")]
    RowDecode(SqlxErrorKind, String),
    /// A query-building error originating from `nautilus-core`.
    #[error("Core error: {0}")]
    Core(#[from] nautilus_core::Error),
}

/// The start of sqlx's message when a MySQL server asks for the password to be
/// RSA-encrypted on a plaintext connection: Nautilus builds sqlx without
/// `mysql-rsa`, whose `rsa` crate carries an unfixed advisory (RUSTSEC-2023-0071).
const MYSQL_RSA_DISABLED: &str = "RSA auth backend disabled";

/// What to tell the user instead of sqlx's advice to enable a Cargo feature.
const MYSQL_RSA_NEEDS_TLS: &str = "MySQL asked for the password to be sent RSA-encrypted, \
     which Nautilus only does over TLS: enable TLS on the server and add `ssl-mode=required` \
     to the connection URL";

/// Replace sqlx's message about the missing MySQL RSA backend with one that
/// says how to connect; any other message is returned unchanged.
pub fn explain_mysql_rsa(message: &str) -> std::borrow::Cow<'_, str> {
    match message.find(MYSQL_RSA_DISABLED) {
        Some(start) => {
            std::borrow::Cow::Owned(format!("{}{MYSQL_RSA_NEEDS_TLS}", &message[..start]))
        }
        None => std::borrow::Cow::Borrowed(message),
    }
}

/// Format an SQLx error for users, omitting PostgreSQL's server source line.
pub fn sqlx_error_message(error: &sqlx::Error) -> String {
    match error
        .as_database_error()
        .and_then(|error| error.try_downcast_ref::<sqlx::postgres::PgDatabaseError>())
    {
        Some(error) => format!("error returned from database: {}", error.message()),
        None => error.to_string(),
    }
}

impl ConnectorError {
    /// Create a `Database` error from a sqlx error with a context message.
    pub fn database(e: sqlx::Error, context: &str) -> Self {
        ConnectorError::Database(
            SqlxErrorKind::from_sqlx(&e),
            format!("{context}: {}", sqlx_error_message(&e)),
        )
    }

    /// Create a `Connection` error from a sqlx error with a context message.
    pub fn connection(e: sqlx::Error, context: &str) -> Self {
        let message = format!("{context}: {}", sqlx_error_message(&e));
        ConnectorError::Connection(
            SqlxErrorKind::from_sqlx(&e),
            explain_mysql_rsa(&message).into_owned(),
        )
    }

    /// Create a `RowDecode` error from a sqlx error with a context message.
    pub fn row_decode(e: sqlx::Error, context: &str) -> Self {
        ConnectorError::RowDecode(
            SqlxErrorKind::from_sqlx(&e),
            format!("{context}: {}", sqlx_error_message(&e)),
        )
    }

    /// Create a `Database` error from a plain message (no sqlx source).
    pub fn database_msg(msg: impl Into<String>) -> Self {
        ConnectorError::Database(SqlxErrorKind::None, msg.into())
    }

    /// Create a `Connection` error from a plain message (no sqlx source).
    pub fn connection_msg(msg: impl Into<String>) -> Self {
        ConnectorError::Connection(SqlxErrorKind::None, msg.into())
    }

    /// Create a `RowDecode` error from a plain message (no sqlx source).
    pub fn row_decode_msg(msg: impl Into<String>) -> Self {
        ConnectorError::RowDecode(SqlxErrorKind::None, msg.into())
    }

    /// Returns the [`SqlxErrorKind`] for this error, if applicable.
    pub fn sqlx_kind(&self) -> SqlxErrorKind {
        match self {
            ConnectorError::Database(k, _)
            | ConnectorError::Connection(k, _)
            | ConnectorError::RowDecode(k, _) => *k,
            ConnectorError::Core(_) => SqlxErrorKind::None,
        }
    }
}

/// Result type alias for connector operations.
pub type Result<T> = std::result::Result<T, ConnectorError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_display() {
        assert_eq!(
            ConnectorError::database_msg("query failed").to_string(),
            "Database error: query failed"
        );
        assert_eq!(
            ConnectorError::connection_msg("refused").to_string(),
            "Connection error: refused"
        );
        assert_eq!(
            ConnectorError::row_decode_msg("invalid bool").to_string(),
            "Row decode error: invalid bool"
        );
    }

    #[test]
    fn test_sqlx_kind() {
        let err = ConnectorError::database_msg("test");
        assert_eq!(err.sqlx_kind(), SqlxErrorKind::None);

        let err = ConnectorError::Database(SqlxErrorKind::PoolTimedOut, "timeout".to_string());
        assert_eq!(err.sqlx_kind(), SqlxErrorKind::PoolTimedOut);
    }

    #[test]
    fn the_missing_mysql_rsa_backend_is_explained_in_terms_of_tls() {
        let sqlx_error = sqlx::Error::Configuration(
            "RSA auth backend disabled; enable feature `mysql-rsa` (or `rsa` if using sqlx-mysql directly) or use TLS."
                .into(),
        );
        let err = ConnectorError::connection(sqlx_error, "Failed to connect to MySQL");
        let message = err.to_string();
        assert!(
            message.starts_with("Connection error: Failed to connect to MySQL: error with configuration: MySQL asked"),
            "{message}"
        );
        assert!(message.contains("ssl-mode=required"), "{message}");
        assert!(!message.contains("mysql-rsa"), "{message}");

        assert_eq!(
            explain_mysql_rsa("password authentication failed"),
            "password authentication failed"
        );
    }

    #[test]
    fn test_from_core_error() {
        let core_err = nautilus_core::Error::InvalidQuery("bad query".to_string());
        let conn_err = ConnectorError::from(core_err.clone());
        assert_eq!(conn_err, ConnectorError::Core(core_err));
        assert!(conn_err.to_string().contains("bad query"));
    }
}
