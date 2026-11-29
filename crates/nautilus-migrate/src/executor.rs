use crate::apply::{ApplyFailure, ApplyOutcome};
use crate::ddl::{DatabaseProvider, DdlGenerator};
use crate::diff::Change;
use crate::error::{MigrationError, Result};
use crate::live::LiveSchema;
use crate::lock::Lock;
use crate::migration::Migration;
use crate::plan::{ApplyPlan, TransactionRequirement};
use crate::tracker::{MigrationDrift, MigrationTracker};
use nautilus_schema::ir::SchemaIr;
use sqlx::pool::PoolConnection;
use sqlx::{Any, AnyConnection, AnyPool, Connection};
use std::sync::Arc;
use std::time::Instant;

/// Executes schema migrations
pub struct MigrationExecutor {
    pool: Arc<AnyPool>,
    tracker: MigrationTracker,
    generator: DdlGenerator,
}

/// Holds the migration lock and pins schema writes to its database session.
///
/// Acquire it before inspecting the database if the result will be used to
/// decide what to write. Dropping the session releases the lock.
pub struct MigrationSession<'a> {
    lease: Option<(PoolConnection<Any>, Lock)>,
    tracker: &'a MigrationTracker,
    provider: DatabaseProvider,
}

impl MigrationExecutor {
    /// Create a new migration executor
    pub fn new(pool: AnyPool, provider: DatabaseProvider) -> Self {
        let pool_arc = Arc::new(pool);
        Self {
            pool: pool_arc.clone(),
            tracker: MigrationTracker::new(pool_arc, provider),
            generator: DdlGenerator::new(provider),
        }
    }

    /// Initialize migration tracking (create _nautilus_migrations table)
    pub async fn init(&self) -> Result<()> {
        self.lock().await?.init().await
    }

    /// Wait for exclusive access to Nautilus migration operations on this database.
    pub async fn lock(&self) -> Result<MigrationSession<'_>> {
        let provider = self.generator.provider();
        let mut conn = self.pool.acquire().await?;
        if provider != DatabaseProvider::Sqlite {
            conn.close_on_drop();
        }
        let lock = Lock::acquire(&mut conn, provider).await?;
        Ok(MigrationSession {
            lease: Some((conn, lock)),
            tracker: &self.tracker,
            provider,
        })
    }

    /// Generate a migration from a schema
    pub fn generate_migration_from_schema(
        &self,
        name: String,
        schema: &SchemaIr,
    ) -> Result<Migration> {
        let up_sql = self.generator.generate_create_tables(schema)?;
        let down_sql = self.generator.generate_drop_tables(schema)?;

        Ok(Migration::new(name, up_sql, down_sql))
    }

    /// Generate a migration from a pre-computed list of [`Change`]s.
    ///
    /// Up SQL is derived by running each change through [`crate::DiffApplier`].
    /// Down SQL reverses the change groups in dependency order, reconstructing
    /// dropped objects from the live snapshot where supported. Unsupported
    /// reversals emit comment placeholders for manual completion.
    pub fn generate_migration_from_diff(
        &self,
        name: String,
        changes: &[Change],
        schema: &SchemaIr,
        live: &LiveSchema,
    ) -> Result<Migration> {
        Migration::from_diff(name, changes, schema, live, self.generator.provider())
    }

    /// Apply a migration (run "up" direction).
    ///
    /// A failure is a [`MigrationError::Database`] naming the statement that
    /// stopped the run. When earlier phases stayed committed, the message says
    /// how many statements the database kept, since it then holds neither the
    /// old schema nor the new one. Use [`Self::apply_migration_reporting`] to
    /// inspect the same run as an [`ApplyOutcome`].
    pub async fn apply_migration(&self, migration: &Migration) -> Result<()> {
        let outcome = self.apply_migration_reporting(migration).await?;
        stopped_run_error(&migration.name, migration.up_sql.len(), outcome)
    }

    /// Apply a migration and report what the database kept.
    ///
    /// The statements run in the order the migration lists them, grouped into
    /// as few transactions as the provider allows: a statement that cannot run
    /// inside a transaction block commits on its own, and on MySQL DDL commits
    /// implicitly whatever the transaction says. The migration is recorded only
    /// once every statement succeeded, so a stopped run stays unrecorded while
    /// its committed statements remain in the database.
    ///
    /// `Err` is reserved for the checks that run before any statement does.
    pub async fn apply_migration_reporting(&self, migration: &Migration) -> Result<ApplyOutcome> {
        self.lock()
            .await?
            .apply_migration_reporting(migration)
            .await
    }

    /// Roll back a migration with the same lock used for applying migrations.
    pub async fn rollback_migration(&self, migration: &Migration) -> Result<()> {
        self.lock().await?.rollback_migration(migration).await
    }

    /// Execute a prepared plan without migration tracking.
    pub async fn apply_plan(&self, plan: &ApplyPlan) -> Result<ApplyOutcome> {
        Ok(self.lock().await?.apply_plan(plan).await)
    }

    /// Apply all pending migrations while holding the same migration lock.
    pub async fn apply_pending(&self, migrations: &[Migration]) -> Result<usize> {
        let mut session = self.lock().await?;
        let mut applied_count = 0;

        for migration in migrations {
            match session.apply_migration(migration).await {
                Ok(()) => applied_count += 1,
                Err(MigrationError::AlreadyApplied(_)) => {}
                Err(err) => return Err(err),
            }
        }

        Ok(applied_count)
    }

    /// Applied migrations whose files changed since, or no longer exist.
    pub async fn migration_drift(&self, migrations: &[Migration]) -> Result<MigrationDrift> {
        self.tracker.drift(migrations).await
    }

    /// Get the status of all migrations
    pub async fn migration_status(&self, migrations: &[Migration]) -> Result<Vec<(String, bool)>> {
        let mut status = Vec::with_capacity(migrations.len());
        for migration in migrations {
            let is_applied = self.tracker.is_applied(&migration.name).await?;
            status.push((migration.name.clone(), is_applied));
        }
        Ok(status)
    }
}

impl MigrationSession<'_> {
    fn conn(&mut self) -> &mut AnyConnection {
        &mut self
            .lease
            .as_mut()
            .expect("migration session owns a lease")
            .0
    }

    /// Create the migration history table while holding the lock.
    pub async fn init(&mut self) -> Result<()> {
        self.tracker.init_on(self.conn()).await
    }

    /// Applied migrations whose files changed since, or no longer exist.
    pub async fn migration_drift(&mut self, migrations: &[Migration]) -> Result<MigrationDrift> {
        self.tracker.drift_on(self.conn(), migrations).await
    }

    /// Check whether a migration is recorded on the locked database.
    pub async fn is_applied(&mut self, name: &str) -> Result<bool> {
        self.tracker.is_applied_on(self.conn(), name).await
    }

    /// Record a migration whose changes already exist, or accept its current checksum.
    /// This only updates migration history. The caller must verify the database state.
    pub async fn resolve_applied(&mut self, migration: &Migration) -> Result<()> {
        migration.validate_checksum()?;
        let tracker = self.tracker;
        match tracker.checksum_on(self.conn(), &migration.name).await? {
            None => tracker.record_migration_on(self.conn(), migration, 0).await,
            Some(checksum) if checksum != migration.checksum => {
                tracker.update_checksum_on(self.conn(), migration).await
            }
            Some(_) => Ok(()),
        }
    }

    /// Remove a migration from history after its changes have been manually undone.
    /// Returns whether a record was removed. No down SQL is executed.
    pub async fn resolve_rolled_back(&mut self, name: &str) -> Result<bool> {
        self.tracker.remove_migration_on(self.conn(), name).await
    }

    /// Apply a migration using the existing lock. See [`MigrationExecutor::apply_migration`].
    pub async fn apply_migration(&mut self, migration: &Migration) -> Result<()> {
        let outcome = self.apply_migration_reporting(migration).await?;
        stopped_run_error(&migration.name, migration.up_sql.len(), outcome)
    }

    async fn apply_migration_reporting(&mut self, migration: &Migration) -> Result<ApplyOutcome> {
        if self.is_applied(&migration.name).await? {
            return Err(MigrationError::AlreadyApplied(migration.name.clone()));
        }

        migration.validate_checksum()?;

        let start = Instant::now();
        let outcome = self.run_phases(&migration.up_sql).await;
        if !outcome.succeeded() {
            return Ok(outcome);
        }

        let execution_time = start.elapsed().as_millis() as i64;
        let tracker = self.tracker;
        let mut tx = self.begin().await?;
        tracker
            .record_migration_in_tx(&mut tx, migration, execution_time)
            .await?;
        commit(tx).await?;

        Ok(outcome)
    }

    /// Rollback a migration (run "down" direction).
    ///
    /// The checksum must match the recorded migration before any SQL runs.
    /// Down statements are phased like up statements, so a failure part-way
    /// leaves the earlier phases committed and the migration still recorded.
    pub async fn rollback_migration(&mut self, migration: &Migration) -> Result<()> {
        let Some(expected) = self
            .tracker
            .checksum_on(self.conn(), &migration.name)
            .await?
        else {
            return Err(MigrationError::NotFound(format!(
                "Migration '{}' is not applied",
                migration.name
            )));
        };
        migration.validate_checksum()?;
        if expected != migration.checksum {
            return Err(MigrationError::ChecksumMismatch {
                name: migration.name.clone(),
                expected,
                found: migration.checksum.clone(),
            });
        }

        let outcome = self.run_phases(&migration.down_sql).await;
        stopped_run_error(&migration.name, migration.down_sql.len(), outcome)?;

        let tracker = self.tracker;
        let mut tx = self.begin().await?;
        tracker
            .remove_migration_in_tx(&mut tx, &migration.name)
            .await?;
        commit(tx).await?;

        Ok(())
    }

    /// Run `statements` phase by phase, stopping at the first failure.
    async fn run_phases(&mut self, statements: &[String]) -> ApplyOutcome {
        let plan = ApplyPlan::from_sql(self.provider, statements);
        self.apply_plan(&plan).await
    }

    /// Execute a prepared plan without migration tracking. Generated callers
    /// retain their metadata; SQL-only migrations enter through `from_sql`.
    pub async fn apply_plan(&mut self, plan: &ApplyPlan) -> ApplyOutcome {
        for phase in plan.phases() {
            let stmts = &plan.statements()[phase.statement_range()];
            match phase.transaction() {
                TransactionRequirement::Standalone => {
                    let sql = &stmts[0];
                    if let Err(e) = execute_sql(self.conn(), sql).await {
                        return plan.stopped(
                            phase,
                            0,
                            ApplyFailure {
                                statement: sql.clone(),
                                message: e.to_string(),
                            },
                        );
                    }
                }
                TransactionRequirement::Shared => {
                    let mut tx = match self.conn().begin().await {
                        Ok(tx) => tx,
                        Err(e) => {
                            return plan.stopped(
                                phase,
                                0,
                                ApplyFailure {
                                    statement: stmts[0].clone(),
                                    message: format!("begin transaction: {e}"),
                                },
                            );
                        }
                    };
                    for (attempted, sql) in stmts.iter().enumerate() {
                        if let Err(e) = execute_sql(&mut tx, sql).await {
                            let _ = tx.rollback().await;
                            return plan.stopped(
                                phase,
                                attempted,
                                ApplyFailure {
                                    statement: sql.clone(),
                                    message: e.to_string(),
                                },
                            );
                        }
                    }
                    if let Err(e) = tx.commit().await {
                        return plan.stopped(
                            phase,
                            stmts.len(),
                            ApplyFailure {
                                statement: stmts[stmts.len() - 1].clone(),
                                message: format!("commit transaction: {e}"),
                            },
                        );
                    }
                }
            }
        }

        ApplyOutcome::committed_all(plan.statements().len())
    }

    async fn begin(&mut self) -> Result<sqlx::Transaction<'_, Any>> {
        self.conn()
            .begin()
            .await
            .map_err(|e| MigrationError::Database(format!("Failed to begin transaction: {}", e)))
    }
}

impl Drop for MigrationSession<'_> {
    fn drop(&mut self) {
        if self.provider == DatabaseProvider::Sqlite
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
            && let Some((mut conn, lock)) = self.lease.take()
        {
            // A cancelled query can still have work queued on SQLite's worker thread.
            runtime.spawn(async move {
                let _ = conn.ping().await;
                drop(lock);
            });
        }
    }
}

async fn execute_sql(conn: &mut AnyConnection, sql: &str) -> sqlx::Result<()> {
    if !is_comment_only(sql) {
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .persistent(false)
            .execute(conn)
            .await?;
    }
    Ok(())
}

/// The error for a run of `total` statements that stopped, or `Ok` when it
/// ran to the end.
///
/// The message tells a run that left statements committed, which has to be
/// reconciled before it is retried, from one that left the database as it
/// found it.
fn stopped_run_error(name: &str, total: usize, outcome: ApplyOutcome) -> Result<()> {
    let partial = outcome.left_partial_state();
    let Some(failure) = outcome.failure else {
        return Ok(());
    };
    let kept = if partial {
        format!(
            "{} of {total} statement(s) are committed and were not rolled back; \
             reconcile the database before retrying",
            outcome.committed
        )
    } else {
        "No statement was committed".to_string()
    };
    Err(MigrationError::Database(format!(
        "Migration '{name}' stopped on `{}`: {}. {kept}",
        failure.statement, failure.message
    )))
}

/// Commit `tx`, turning a driver failure into a [`MigrationError`].
async fn commit(tx: sqlx::Transaction<'_, sqlx::Any>) -> Result<()> {
    tx.commit()
        .await
        .map_err(|e| MigrationError::Database(format!("Failed to commit transaction: {}", e)))
}

/// Whether a statement is nothing but SQL comments or whitespace.
///
/// Down-migration files carry such statements where a change cannot be
/// automatically reversed.
fn is_comment_only(sql: &str) -> bool {
    sql.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .all(|line| line.starts_with("--"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nautilus_schema::{Lexer, Parser, validate_schema};

    fn parse(source: &str) -> crate::Result<nautilus_schema::ir::SchemaIr> {
        let mut lexer = Lexer::new(source);
        let mut tokens = Vec::new();
        loop {
            let token = lexer.next_token().map_err(crate::MigrationError::Schema)?;
            let is_eof = matches!(token.kind, nautilus_schema::TokenKind::Eof);
            tokens.push(token);
            if is_eof {
                break;
            }
        }
        let ast = Parser::new(&tokens, source)
            .parse_schema()
            .map_err(crate::MigrationError::Schema)?;
        validate_schema(ast).map_err(crate::MigrationError::Schema)
    }

    #[tokio::test]
    async fn diff_down_sql_drops_child_table_before_parent() {
        let source = r#"
datasource db {
  provider = "postgresql"
  url      = "postgresql://localhost/test"
}

model User {
  id    Int    @id
  posts Post[]
}

model Post {
  id       Int  @id
  authorId Int
  author   User @relation(fields: [authorId], references: [id])
}
"#;
        let schema = parse(source).unwrap();
        let live = LiveSchema::default();
        let changes = crate::diff::SchemaDiff::compute(&live, &schema, DatabaseProvider::Postgres);
        sqlx::any::install_default_drivers();
        let pool = AnyPool::connect("sqlite::memory:").await.unwrap();
        let executor = MigrationExecutor::new(pool, DatabaseProvider::Postgres);

        let migration = executor
            .generate_migration_from_diff("init".to_string(), &changes, &schema, &live)
            .unwrap();

        let up_user = migration
            .up_sql
            .iter()
            .position(|s| s.contains("CREATE TABLE") && s.contains("\"User\""))
            .expect("up should create User");
        let up_post = migration
            .up_sql
            .iter()
            .position(|s| s.contains("CREATE TABLE") && s.contains("\"Post\""))
            .expect("up should create Post");
        assert!(up_user < up_post, "up must create User before Post");

        let down_post = migration
            .down_sql
            .iter()
            .position(|s| s.contains("DROP TABLE") && s.contains("\"Post\""))
            .expect("down should drop Post");
        let down_user = migration
            .down_sql
            .iter()
            .position(|s| s.contains("DROP TABLE") && s.contains("\"User\""))
            .expect("down should drop User");
        assert!(
            down_post < down_user,
            "down must drop the child Post before the parent User: {:?}",
            migration.down_sql
        );

        assert!(
            migration
                .down_sql
                .iter()
                .all(|s| s.contains("DROP TABLE") && s.contains("CASCADE")),
            "Postgres down drops should use CASCADE: {:?}",
            migration.down_sql
        );
    }

    #[test]
    fn a_stopped_run_says_whether_the_database_kept_part_of_it() {
        let failure = || ApplyFailure {
            statement: "CREATE TABLE \"b\" (id no_such_type)".to_string(),
            message: "type \"no_such_type\" does not exist".to_string(),
        };
        let message = |outcome| match stopped_run_error("m", 3, outcome) {
            Err(MigrationError::Database(message)) => message,
            other => panic!("a stopped run is a database error: {other:?}"),
        };

        assert!(stopped_run_error("m", 3, ApplyOutcome::committed_all(3)).is_ok());

        let rolled_back = ApplyOutcome::stopped(3, 0, 1, DatabaseProvider::Postgres, failure());
        assert_eq!(
            message(rolled_back),
            "Migration 'm' stopped on `CREATE TABLE \"b\" (id no_such_type)`: \
             type \"no_such_type\" does not exist. No statement was committed"
        );

        let after_phase = ApplyOutcome::stopped(3, 1, 1, DatabaseProvider::Postgres, failure());
        let implicit_commit = ApplyOutcome::stopped(3, 0, 1, DatabaseProvider::Mysql, failure());
        for outcome in [after_phase, implicit_commit] {
            assert_eq!(
                message(outcome),
                "Migration 'm' stopped on `CREATE TABLE \"b\" (id no_such_type)`: \
                 type \"no_such_type\" does not exist. 1 of 3 statement(s) are committed \
                 and were not rolled back; reconcile the database before retrying"
            );
        }
    }

    #[tokio::test]
    #[ignore = "Requires database connection"]
    async fn test_migration_lifecycle() {
        let source = r#"
model User {
  id Int @id
  name String
}
"#;
        let schema = parse(source).unwrap();

        let pool = AnyPool::connect("sqlite::memory:").await.unwrap();
        let executor = MigrationExecutor::new(pool, DatabaseProvider::Sqlite);

        executor.init().await.unwrap();

        let migration = executor
            .generate_migration_from_schema("001_initial".to_string(), &schema)
            .unwrap();

        executor.apply_migration(&migration).await.unwrap();

        let status = executor
            .migration_status(std::slice::from_ref(&migration))
            .await
            .unwrap();
        assert_eq!(status.len(), 1);
        assert!(status[0].1);
    }

    #[tokio::test]
    async fn drift_names_applied_migrations_that_changed_or_disappeared() {
        sqlx::any::install_default_drivers();
        let pool = sqlx::any::AnyPoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        let executor = MigrationExecutor::new(pool, DatabaseProvider::Sqlite);
        executor.init().await.unwrap();

        let first = Migration::new(
            "001_first".into(),
            vec!["CREATE TABLE a (id INTEGER PRIMARY KEY)".into()],
            vec!["DROP TABLE a".into()],
        );
        let second = Migration::new(
            "002_second".into(),
            vec!["CREATE TABLE b (id INTEGER PRIMARY KEY)".into()],
            vec!["DROP TABLE b".into()],
        );
        executor.apply_migration(&first).await.unwrap();
        executor.apply_migration(&second).await.unwrap();

        let unchanged = executor
            .migration_drift(&[first.clone(), second.clone()])
            .await
            .unwrap();
        assert!(unchanged.is_empty(), "{unchanged:?}");

        let edited = Migration::new(
            first.name.clone(),
            vec!["CREATE TABLE a (id INTEGER PRIMARY KEY, extra TEXT)".into()],
            first.down_sql.clone(),
        );
        let drift = executor.migration_drift(&[edited]).await.unwrap();
        assert_eq!(drift.modified, vec!["001_first".to_string()]);
        assert_eq!(drift.missing, vec!["002_second".to_string()]);
    }
}
