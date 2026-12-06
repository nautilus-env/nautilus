use crate::ddl::DatabaseProvider;
use crate::error::{MigrationError, Result};
use crate::migration::{Migration, MigrationDirection, MigrationRecord};
use sqlx::{Any, AnyPool, Executor, Row};
use std::sync::Arc;

/// The current UTC time in the RFC-3339 spelling earlier releases stored, so
/// the history column reads the same across versions.
fn applied_at_now() -> String {
    let now = time::OffsetDateTime::now_utc();
    format!(
        "{}+00:00",
        nautilus_core::IsoDateTime(time::PrimitiveDateTime::new(now.date(), now.time()))
    )
}

/// Tracks applied migrations in the database
pub struct MigrationTracker {
    pool: Arc<AnyPool>,
    provider: DatabaseProvider,
}

impl MigrationTracker {
    /// Create a new migration tracker
    pub fn new(pool: Arc<AnyPool>, provider: DatabaseProvider) -> Self {
        Self { pool, provider }
    }

    /// Initialize the migration tracking table
    pub async fn init(&self) -> Result<()> {
        self.init_on(&mut *self.pool.acquire().await?).await
    }

    pub(crate) async fn init_on(&self, conn: &mut sqlx::AnyConnection) -> Result<()> {
        let create_table_sql = self.create_migrations_table_sql();

        sqlx::query(sqlx::AssertSqlSafe(create_table_sql.as_str()))
            .persistent(false)
            .execute(&mut *conn)
            .await?;

        let statement = if self.provider == DatabaseProvider::Mysql {
            "CREATE TABLE IF NOT EXISTS _nautilus_migration_in_progress (
                slot INTEGER PRIMARY KEY, name TEXT NOT NULL, direction VARCHAR(4) NOT NULL
            ) ENGINE=InnoDB"
        } else {
            "CREATE TABLE IF NOT EXISTS _nautilus_migration_in_progress (
                slot INTEGER PRIMARY KEY, name TEXT NOT NULL, direction VARCHAR(4) NOT NULL
            )"
        };
        sqlx::query(statement)
            .persistent(false)
            .execute(conn)
            .await?;
        Ok(())
    }

    pub(crate) async fn interrupted_on<'e>(
        &self,
        conn: impl Executor<'e, Database = Any>,
    ) -> Result<Option<(String, MigrationDirection)>> {
        let pending: Option<(String, String)> = sqlx::query_as(
            "SELECT name, direction FROM _nautilus_migration_in_progress WHERE slot = 1",
        )
        .persistent(false)
        .fetch_optional(conn)
        .await?;
        pending
            .map(|(name, direction)| match direction.as_str() {
                "up" => Ok((name, MigrationDirection::Up)),
                "down" => Ok((name, MigrationDirection::Down)),
                _ => Err(MigrationError::InvalidState(format!(
                    "Unknown migration direction '{direction}' for '{name}'"
                ))),
            })
            .transpose()
    }

    pub(crate) async fn mark_in_progress(
        &self,
        conn: &mut sqlx::AnyConnection,
        name: &str,
        direction: MigrationDirection,
    ) -> Result<()> {
        let sql = format!(
            "INSERT INTO _nautilus_migration_in_progress (slot, name, direction) VALUES (1, {})",
            self.provider.placeholders(2)
        );
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .persistent(false)
            .bind(name)
            .bind(match direction {
                MigrationDirection::Up => "up",
                MigrationDirection::Down => "down",
            })
            .execute(conn)
            .await?;
        Ok(())
    }

    pub(crate) async fn clear_in_progress(
        &self,
        conn: &mut sqlx::AnyConnection,
        name: &str,
    ) -> Result<bool> {
        let sql = format!(
            "DELETE FROM _nautilus_migration_in_progress WHERE slot = 1 AND name = {}",
            self.provider.placeholder(1)
        );
        let result = sqlx::query(sqlx::AssertSqlSafe(sql))
            .persistent(false)
            .bind(name)
            .execute(conn)
            .await?;
        Ok(result.rows_affected() != 0)
    }

    /// Generate SQL to create the migrations tracking table
    fn create_migrations_table_sql(&self) -> String {
        match self.provider {
            DatabaseProvider::Postgres => r#"
CREATE TABLE IF NOT EXISTS _nautilus_migrations (
    id SERIAL PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    checksum TEXT NOT NULL,
    applied_at TEXT NOT NULL,
    execution_time_ms BIGINT NOT NULL
)
            "#
            .trim()
            .to_string(),
            DatabaseProvider::Mysql => r#"
CREATE TABLE IF NOT EXISTS _nautilus_migrations (
    id INT AUTO_INCREMENT PRIMARY KEY,
    name VARCHAR(500) NOT NULL UNIQUE,
    checksum VARCHAR(500) NOT NULL,
    applied_at VARCHAR(100) NOT NULL,
    execution_time_ms BIGINT NOT NULL
)
            "#
            .trim()
            .to_string(),
            DatabaseProvider::Sqlite => r#"
CREATE TABLE IF NOT EXISTS _nautilus_migrations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE,
    checksum TEXT NOT NULL,
    applied_at TEXT NOT NULL,
    execution_time_ms INTEGER NOT NULL
)
            "#
            .trim()
            .to_string(),
        }
    }

    /// Get all applied migrations
    pub async fn get_applied_migrations(&self) -> Result<Vec<MigrationRecord>> {
        self.get_applied_on(self.pool.as_ref()).await
    }

    async fn get_applied_on<'e>(
        &self,
        conn: impl Executor<'e, Database = Any>,
    ) -> Result<Vec<MigrationRecord>> {
        let rows = sqlx::query(
            "SELECT name, checksum, applied_at, execution_time_ms FROM _nautilus_migrations ORDER BY id"
        )
        .persistent(false)
        .fetch_all(conn)
        .await?;

        let mut records = Vec::new();
        for row in rows {
            let name: String = row.try_get("name")?;
            let checksum: String = row.try_get("checksum")?;
            let applied_at_str: String = row.try_get("applied_at")?;
            let execution_time_ms: i64 = row.try_get("execution_time_ms")?;

            let applied_at = nautilus_core::parse_datetime(&applied_at_str)
                .ok_or_else(|| {
                    MigrationError::Other(format!("Invalid timestamp: {applied_at_str}"))
                })?
                .assume_utc();

            records.push(MigrationRecord {
                name,
                checksum,
                applied_at,
                execution_time_ms,
            });
        }

        Ok(records)
    }

    /// Check if a migration has been applied
    pub async fn is_applied(&self, name: &str) -> Result<bool> {
        self.is_applied_on(self.pool.as_ref(), name).await
    }

    pub(crate) async fn is_applied_on<'e>(
        &self,
        conn: impl Executor<'e, Database = Any>,
        name: &str,
    ) -> Result<bool> {
        Ok(self.checksum_on(conn, name).await?.is_some())
    }

    pub(crate) async fn checksum_on<'e>(
        &self,
        conn: impl Executor<'e, Database = Any>,
        name: &str,
    ) -> Result<Option<String>> {
        let sql = format!(
            "SELECT checksum FROM _nautilus_migrations WHERE name = {}",
            self.provider.placeholder(1)
        );
        Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(sql.as_str()))
            .persistent(false)
            .bind(name)
            .fetch_optional(conn)
            .await?)
    }

    /// Record that a migration was applied
    pub async fn record_migration(
        &self,
        migration: &Migration,
        execution_time_ms: i64,
    ) -> Result<()> {
        self.record_migration_on(self.pool.as_ref(), migration, execution_time_ms)
            .await
    }

    pub(crate) async fn record_migration_on<'e>(
        &self,
        conn: impl Executor<'e, Database = Any>,
        migration: &Migration,
        execution_time_ms: i64,
    ) -> Result<()> {
        let applied_at = applied_at_now();

        let sql = format!(
            "INSERT INTO _nautilus_migrations (name, checksum, applied_at, execution_time_ms) VALUES ({})",
            self.provider.placeholders(4)
        );
        sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
            .persistent(false)
            .bind(&migration.name)
            .bind(&migration.checksum)
            .bind(&applied_at)
            .bind(execution_time_ms)
            .execute(conn)
            .await?;

        Ok(())
    }

    /// Record that a migration was applied (within a transaction)
    pub async fn record_migration_in_tx(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Any>,
        migration: &Migration,
        execution_time_ms: i64,
    ) -> Result<()> {
        self.record_migration_on(&mut **tx, migration, execution_time_ms)
            .await
    }

    pub(crate) async fn update_checksum_on<'e>(
        &self,
        conn: impl Executor<'e, Database = Any>,
        migration: &Migration,
    ) -> Result<()> {
        let sql = format!(
            "UPDATE _nautilus_migrations SET checksum = {} WHERE name = {}",
            self.provider.placeholder(1),
            self.provider.placeholder(2),
        );
        sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
            .persistent(false)
            .bind(&migration.checksum)
            .bind(&migration.name)
            .execute(conn)
            .await?;

        Ok(())
    }

    /// Remove a migration record (for rollback)
    pub async fn remove_migration(&self, name: &str) -> Result<()> {
        self.remove_migration_on(self.pool.as_ref(), name).await?;
        Ok(())
    }

    pub(crate) async fn remove_migration_on<'e>(
        &self,
        conn: impl Executor<'e, Database = Any>,
        name: &str,
    ) -> Result<bool> {
        let sql = format!(
            "DELETE FROM _nautilus_migrations WHERE name = {}",
            self.provider.placeholder(1)
        );
        let result = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
            .persistent(false)
            .bind(name)
            .execute(conn)
            .await?;

        Ok(result.rows_affected() > 0)
    }

    /// Remove a migration record (within a transaction)
    pub async fn remove_migration_in_tx(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Any>,
        name: &str,
    ) -> Result<()> {
        self.remove_migration_on(&mut **tx, name).await?;
        Ok(())
    }

    /// Applied migrations whose files changed since, or no longer exist.
    pub async fn drift(&self, migrations: &[Migration]) -> Result<MigrationDrift> {
        self.drift_on(self.pool.as_ref(), migrations).await
    }

    pub(crate) async fn drift_on<'e>(
        &self,
        conn: impl Executor<'e, Database = Any>,
        migrations: &[Migration],
    ) -> Result<MigrationDrift> {
        let mut drift = MigrationDrift::default();
        for record in self.get_applied_on(conn).await? {
            match migrations.iter().find(|m| m.name == record.name) {
                Some(migration) if migration.checksum != record.checksum => {
                    drift.modified.push(record.name)
                }
                Some(_) => {}
                None => drift.missing.push(record.name),
            }
        }
        Ok(drift)
    }

    /// Verify that all applied migrations match their checksums
    pub async fn verify_migrations(&self, migrations: &[Migration]) -> Result<()> {
        let applied = self.get_applied_migrations().await?;

        for record in applied {
            if let Some(migration) = migrations.iter().find(|m| m.name == record.name) {
                if migration.checksum != record.checksum {
                    return Err(MigrationError::ChecksumMismatch {
                        name: record.name,
                        expected: record.checksum,
                        found: migration.checksum.clone(),
                    });
                }
            } else {
                return Err(MigrationError::NotFound(format!(
                    "Applied migration '{}' not found in migration files",
                    record.name
                )));
            }
        }

        Ok(())
    }
}

/// How the applied migrations differ from the migration files.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MigrationDrift {
    /// Applied migrations whose `up.sql` or `down.sql` changed after applying.
    pub modified: Vec<String>,
    /// Applied migrations with no file left.
    pub missing: Vec<String>,
}

impl MigrationDrift {
    /// Whether the files still match everything that was applied.
    pub fn is_empty(&self) -> bool {
        self.modified.is_empty() && self.missing.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_migrations_table_sql() {
        sqlx::any::install_default_drivers();
        let pool = sqlx::any::AnyPoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();

        let tracker = MigrationTracker::new(Arc::new(pool), DatabaseProvider::Sqlite);
        tracker.init().await.unwrap();

        let applied = tracker.get_applied_migrations().await.unwrap();
        assert_eq!(applied.len(), 0);
    }
}
