use crate::applier::SQLITE_REBUILD_MARKER;
use crate::apply::{ApplyFailure, ApplyOutcome};
use crate::ddl::{DatabaseProvider, DdlGenerator};
use crate::diff::Change;
use crate::enum_labels::StrayEnumLabels;
use crate::error::{MigrationError, Result, sqlx_error_message};
use crate::file_store::MigrationFileStore;
use crate::live::LiveSchema;
use crate::lock::Lock;
use crate::migration::{Migration, MigrationDirection};
use crate::plan::{ApplyPlan, TransactionRequirement};
use crate::reverse::MANUAL_REVERSAL;
use crate::tracker::{MigrationDrift, MigrationTracker};
use nautilus_schema::ir::SchemaIr;
use sqlx::pool::PoolConnection;
use sqlx::{Any, AnyConnection, AnyPool, Connection, Row};
use std::sync::Arc;
use std::time::Instant;

mod sqlite_rebuild;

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
    restore_foreign_keys: bool,
    restore_legacy_alter_table: bool,
}

#[derive(Clone, Copy)]
struct HistoryUpdate<'a> {
    tracker: &'a MigrationTracker,
    migration: &'a Migration,
    direction: MigrationDirection,
    started: Instant,
    marked_in_progress: bool,
}

impl HistoryUpdate<'_> {
    async fn finish(self, conn: &mut AnyConnection) -> Result<()> {
        let name = &self.migration.name;
        match self.direction {
            MigrationDirection::Up => {
                self.tracker
                    .record_migration_on(
                        &mut *conn,
                        self.migration,
                        self.started.elapsed().as_millis() as i64,
                    )
                    .await?;
            }
            MigrationDirection::Down => {
                self.tracker.remove_migration_on(&mut *conn, name).await?;
            }
        }
        if self.marked_in_progress {
            self.tracker.clear_in_progress(conn, name).await?;
        }
        Ok(())
    }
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
            restore_foreign_keys: false,
            restore_legacy_alter_table: false,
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
    /// implicitly whatever the transaction says. A run that can commit SQL
    /// before recording history leaves a durable marker until it finishes or
    /// is reconciled with `migrate resolve`.
    ///
    /// `Err` can report a failed precondition or a separate history write.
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
        let mut session = self.lock().await?;
        session.ensure_migration_reconciled().await?;
        let mut status = Vec::with_capacity(migrations.len());
        for migration in migrations {
            let is_applied = session.is_applied(&migration.name).await?;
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

    async fn restore_sqlite_settings(&mut self) -> sqlx::Result<()> {
        if self.restore_legacy_alter_table {
            sqlite_rebuild::disable_legacy_alter_table(self.conn()).await?;
            self.restore_legacy_alter_table = false;
        }
        if self.restore_foreign_keys {
            set_sqlite_foreign_keys(self.conn(), true).await?;
            self.restore_foreign_keys = false;
        }
        Ok(())
    }

    /// Create the migration history table while holding the lock.
    pub async fn init(&mut self) -> Result<()> {
        self.restore_sqlite_settings().await?;
        self.tracker.init_on(self.conn()).await
    }

    /// Read migration files using the quoting mode of the connection that will run them.
    pub async fn load_migrations(&mut self, store: &MigrationFileStore) -> Result<Vec<Migration>> {
        let mode = self.mysql_sql_mode().await?;
        store
            .list_migration_names()?
            .iter()
            .map(|name| store.load_migration_with_sql_mode(name, mode.as_deref()))
            .collect()
    }

    /// Read one migration using the quoting mode of this session.
    pub async fn load_migration(
        &mut self,
        store: &MigrationFileStore,
        name: &str,
    ) -> Result<Migration> {
        let mode = self.mysql_sql_mode().await?;
        store.load_migration_with_sql_mode(name, mode.as_deref())
    }

    async fn mysql_sql_mode(&mut self) -> Result<Option<String>> {
        if self.provider != DatabaseProvider::Mysql {
            return Ok(None);
        }
        let mode = sqlx::query_scalar("SELECT @@SESSION.sql_mode")
            .fetch_one(self.conn())
            .await
            .map_err(|error| {
                MigrationError::Database(format!("Failed to read MySQL sql_mode: {error}"))
            })?;
        Ok(Some(mode))
    }

    /// Applied migrations whose files changed since, or no longer exist.
    pub async fn migration_drift(&mut self, migrations: &[Migration]) -> Result<MigrationDrift> {
        self.restore_sqlite_settings().await?;
        self.tracker.drift_on(self.conn(), migrations).await
    }

    /// Refuse automatic schema changes that would leave stored composites
    /// without a value for a required field in the target schema.
    pub async fn check_required_composite_fields(
        &mut self,
        live: &LiveSchema,
        target: &SchemaIr,
    ) -> Result<()> {
        self.restore_sqlite_settings().await?;
        for probe in
            crate::composite_fields::required_composite_probes(self.provider, live, target)?
        {
            let mut query = sqlx::query(sqlx::AssertSqlSafe(probe.sql)).persistent(false);
            for path in probe.json_paths {
                query = query.bind(path);
            }
            let found = query.fetch_optional(self.conn()).await?;
            if found.is_some() {
                return Err(MigrationError::ValidationError(format!(
                    "Existing composites in '{}' need values for all required fields ({}). Use a manual migration to add and backfill the fields, or make them optional.",
                    probe.location, probe.required,
                )));
            }
        }
        Ok(())
    }

    /// Labels stored in the enum columns of `target` that their enums no
    /// longer declare, read on the locked connection.
    pub async fn stray_enum_labels(
        &mut self,
        live: &LiveSchema,
        target: &SchemaIr,
    ) -> Result<Vec<StrayEnumLabels>> {
        self.restore_sqlite_settings().await?;
        let mut found = Vec::new();
        for probe in crate::enum_labels::stray_label_probes(self.provider, live, target) {
            let failed = |e: sqlx::Error| {
                MigrationError::Database(format!(
                    "Failed to read the enum labels stored in {}.{}: {e}",
                    probe.table, probe.column
                ))
            };
            let rows = sqlx::query(sqlx::AssertSqlSafe(probe.sql.as_str()))
                .persistent(false)
                .fetch_all(self.conn())
                .await
                .map_err(failed)?;
            let mut labels = rows
                .iter()
                .map(|row| row.try_get::<String, _>(0))
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(failed)?;
            if labels.is_empty() {
                continue;
            }
            labels.sort();
            found.push(StrayEnumLabels {
                table: probe.table,
                column: probe.column,
                enum_name: probe.enum_name,
                labels,
                new_labels: probe.new_labels,
            });
        }
        Ok(found)
    }

    /// Check whether a migration is recorded on the locked database.
    pub async fn is_applied(&mut self, name: &str) -> Result<bool> {
        self.restore_sqlite_settings().await?;
        self.tracker.is_applied_on(self.conn(), name).await
    }

    /// The migration whose SQL may have committed before its history update.
    pub async fn interrupted_migration(&mut self) -> Result<Option<(String, MigrationDirection)>> {
        self.restore_sqlite_settings().await?;
        self.tracker.interrupted_on(self.conn()).await
    }

    /// Stop migration execution until interrupted work has been reconciled.
    pub async fn ensure_migration_reconciled(&mut self) -> Result<()> {
        if let Some((name, direction)) = self.interrupted_migration().await? {
            let action = match direction {
                MigrationDirection::Up => "apply",
                MigrationDirection::Down => "rollback",
            };
            return Err(MigrationError::InvalidState(format!(
                "Migration '{name}' has an interrupted {action}. Verify the database state, then run `nautilus migrate resolve --applied {name}` or `nautilus migrate resolve --rolled-back {name}`."
            )));
        }
        Ok(())
    }

    /// Record a migration whose changes already exist, or accept its current checksum.
    /// This only updates migration history. The caller must verify the database state.
    pub async fn resolve_applied(&mut self, migration: &Migration) -> Result<()> {
        self.restore_sqlite_settings().await?;
        migration.validate_checksum()?;
        let tracker = self.tracker;
        let mut tx = self.begin().await?;
        match tracker.checksum_on(&mut *tx, &migration.name).await? {
            None => tracker.record_migration_on(&mut *tx, migration, 0).await?,
            Some(checksum) if checksum != migration.checksum => {
                tracker.update_checksum_on(&mut *tx, migration).await?;
            }
            Some(_) => {}
        }
        tracker.clear_in_progress(&mut tx, &migration.name).await?;
        commit(tx).await
    }

    /// Remove a migration from history after its changes have been manually undone.
    /// Returns whether a record was removed. No down SQL is executed.
    pub async fn resolve_rolled_back(&mut self, name: &str) -> Result<bool> {
        self.restore_sqlite_settings().await?;
        let tracker = self.tracker;
        let mut tx = self.begin().await?;
        let removed = tracker.remove_migration_on(&mut *tx, name).await?;
        let cleared = tracker.clear_in_progress(&mut tx, name).await?;
        commit(tx).await?;
        Ok(removed || cleared)
    }

    /// Apply a migration using the existing lock. See [`MigrationExecutor::apply_migration`].
    pub async fn apply_migration(&mut self, migration: &Migration) -> Result<()> {
        let outcome = self.apply_migration_reporting(migration).await?;
        stopped_run_error(&migration.name, migration.up_sql.len(), outcome)
    }

    async fn apply_migration_reporting(&mut self, migration: &Migration) -> Result<ApplyOutcome> {
        self.ensure_migration_reconciled().await?;
        if self.is_applied(&migration.name).await? {
            return Err(MigrationError::AlreadyApplied(migration.name.clone()));
        }

        migration.validate_checksum()?;

        self.run_migration(migration, MigrationDirection::Up).await
    }

    /// Rollback a migration (run "down" direction).
    ///
    /// The checksum must match the recorded migration before any SQL runs.
    /// Down statements are phased like up statements, so a failure part-way
    /// leaves the earlier phases committed and the migration still recorded.
    pub async fn rollback_migration(&mut self, migration: &Migration) -> Result<()> {
        self.ensure_migration_reconciled().await?;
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

        if let Some(placeholder) = migration
            .down_sql
            .iter()
            .filter(|sql| is_comment_only(sql))
            .flat_map(|sql| sql.lines().map(str::trim))
            .find_map(|line| line.strip_prefix(MANUAL_REVERSAL))
        {
            return Err(MigrationError::UnsupportedChange(format!(
                "Rollback of '{}' requires manual SQL: {}",
                migration.name,
                placeholder.trim_start_matches(':').trim(),
            )));
        }

        let outcome = self
            .run_migration(migration, MigrationDirection::Down)
            .await?;
        stopped_run_error(&migration.name, migration.down_sql.len(), outcome)
    }

    async fn run_migration(
        &mut self,
        migration: &Migration,
        direction: MigrationDirection,
    ) -> Result<ApplyOutcome> {
        let statements = match direction {
            MigrationDirection::Up => &migration.up_sql,
            MigrationDirection::Down => &migration.down_sql,
        };
        let plan = ApplyPlan::from_sql(self.provider, statements);
        // Hand-written transaction control can close the transaction SQLx
        // opened for the phase. Keep the same safeguards as for native DDL
        // that commits outside our control.
        let explicit_boundary = statements.iter().any(|sql| {
            let mut tokens = crate::inspector::sqlite_sql_tokens(sql);
            tokens.next().is_some_and(|keyword| {
                ["COMMIT", "END", "ROLLBACK", "ABORT"]
                    .iter()
                    .any(|command| keyword.eq_ignore_ascii_case(command))
                    || (keyword.eq_ignore_ascii_case("PREPARE")
                        && tokens
                            .next()
                            .is_some_and(|next| next.eq_ignore_ascii_case("TRANSACTION")))
            })
        });
        let marked_in_progress = explicit_boundary
            || plan
                .phases()
                .iter()
                .any(|phase| phase.rollback() == crate::plan::RollbackBehavior::KeepsStatements);
        let history = HistoryUpdate {
            tracker: self.tracker,
            migration,
            direction,
            started: Instant::now(),
            marked_in_progress,
        };
        if marked_in_progress {
            history
                .tracker
                .mark_in_progress(self.conn(), &migration.name, direction)
                .await?;
        }

        let final_shared_transaction = !explicit_boundary
            && self.provider.ddl_rolls_back()
            && plan
                .phases()
                .last()
                .is_some_and(|phase| phase.transaction() == TransactionRequirement::Shared);
        let outcome = self
            .apply_plan_with_history(&plan, final_shared_transaction.then_some(history))
            .await;
        if outcome.succeeded() && !final_shared_transaction {
            // MySQL DDL and standalone statements can end their transaction
            // before the history write. Finalize both history tables together.
            let mut tx = self.begin().await?;
            history.finish(&mut tx).await?;
            commit(tx).await?;
        }
        Ok(outcome)
    }

    /// Run `statements` phase by phase, stopping at the first failure.
    #[cfg(test)]
    async fn run_phases(&mut self, statements: &[String]) -> ApplyOutcome {
        let plan = ApplyPlan::from_sql(self.provider, statements);
        self.apply_plan(&plan).await
    }

    /// Execute a prepared plan without migration tracking. Generated callers
    /// retain their metadata; SQL-only migrations enter through `from_sql`.
    pub async fn apply_plan(&mut self, plan: &ApplyPlan) -> ApplyOutcome {
        self.apply_plan_with_history(plan, None).await
    }

    async fn apply_plan_with_history(
        &mut self,
        plan: &ApplyPlan,
        history: Option<HistoryUpdate<'_>>,
    ) -> ApplyOutcome {
        for phase in plan.phases() {
            let stmts = &plan.statements()[phase.statement_range()];
            if let Err(e) = self.restore_sqlite_settings().await {
                return plan.stopped(phase, 0, sqlite_setting_failure(e));
            }
            match phase.transaction() {
                TransactionRequirement::Standalone => {
                    let sql = &stmts[0];
                    if let Err(e) = execute_sql(self.conn(), sql).await {
                        return plan.stopped(
                            phase,
                            0,
                            ApplyFailure {
                                statement: sql.clone(),
                                message: sqlx_error_message(&e),
                            },
                        );
                    }
                }
                TransactionRequirement::Shared => {
                    let rebuild = self.provider == DatabaseProvider::Sqlite
                        && stmts.iter().enumerate().any(|(i, sql)| {
                            sql.starts_with(SQLITE_REBUILD_MARKER)
                                || legacy_sqlite_rebuild(&stmts[i..])
                        });
                    if rebuild && let Err(e) = self.suspend_foreign_keys().await {
                        let _ = self.restore_sqlite_settings().await;
                        return plan.stopped(phase, 0, sqlite_setting_failure(e));
                    }
                    let (conn, _) = self.lease.as_mut().expect("migration session owns a lease");
                    let history =
                        history.filter(|_| phase.statement_range().end == plan.statements().len());
                    let result = execute_transaction(
                        conn,
                        stmts,
                        rebuild,
                        &mut self.restore_legacy_alter_table,
                        history,
                    )
                    .await;
                    let restored = self.restore_sqlite_settings().await;
                    if let Err((attempted, failure)) = result {
                        return plan.stopped(phase, attempted, failure);
                    }
                    if let Err(e) = restored {
                        let committed = phase.statement_range().end;
                        return ApplyOutcome {
                            committed,
                            not_applied: plan.statements().len() - committed,
                            failure: Some(sqlite_setting_failure(e)),
                            ..ApplyOutcome::default()
                        };
                    }
                }
            }
        }

        ApplyOutcome::committed_all(plan.statements().len())
    }

    async fn suspend_foreign_keys(&mut self) -> sqlx::Result<()> {
        // SQLite ignores changes to this setting inside a transaction. Record
        // the original state before awaiting the command so cancellation is safe.
        self.restore_foreign_keys = sqlite_foreign_keys(self.conn()).await?;
        if self.restore_foreign_keys {
            set_sqlite_foreign_keys(self.conn(), false).await?;
        }
        Ok(())
    }

    async fn begin(&mut self) -> Result<sqlx::Transaction<'_, Any>> {
        self.conn().begin().await.map_err(|e| {
            MigrationError::Database(format!(
                "Failed to begin transaction: {}",
                sqlx_error_message(&e)
            ))
        })
    }
}

impl Drop for MigrationSession<'_> {
    fn drop(&mut self) {
        if self.provider == DatabaseProvider::Sqlite
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
            && let Some((mut conn, lock)) = self.lease.take()
        {
            // A cancelled query can still have work queued on SQLite's worker thread.
            let restore_foreign_keys = self.restore_foreign_keys;
            let restore_legacy_alter_table = self.restore_legacy_alter_table;
            runtime.spawn(async move {
                let ready = async {
                    if restore_legacy_alter_table {
                        sqlite_rebuild::disable_legacy_alter_table(&mut conn).await?;
                    }
                    if restore_foreign_keys {
                        set_sqlite_foreign_keys(&mut conn, true).await?;
                    }
                    conn.ping().await
                }
                .await;
                if ready.is_err() {
                    let _ = conn.close().await;
                }
                drop(lock);
            });
        } else if (self.restore_foreign_keys || self.restore_legacy_alter_table)
            && let Some((conn, _)) = self.lease.as_mut()
        {
            conn.close_on_drop();
        }
    }
}

fn legacy_sqlite_rebuild(stmts: &[String]) -> bool {
    let [drop_tmp, create, copy, drop_old, rename, ..] = stmts else {
        return false;
    };
    let Some(table) = drop_old.strip_prefix("DROP TABLE \"") else {
        return false;
    };
    let tmp = format!("\"__tmp_{table}");
    *drop_tmp == format!("DROP TABLE IF EXISTS {tmp}")
        && create.starts_with(&format!("CREATE TABLE IF NOT EXISTS {tmp} ("))
        && copy.starts_with(&format!("INSERT INTO {tmp} ("))
        && copy.ends_with(&format!(" FROM \"{table}"))
        && *rename == format!("ALTER TABLE {tmp} RENAME TO \"{table}")
}

async fn execute_transaction(
    conn: &mut AnyConnection,
    stmts: &[String],
    sqlite_rebuild: bool,
    restore_legacy_alter_table: &mut bool,
    history: Option<HistoryUpdate<'_>>,
) -> std::result::Result<(), (usize, ApplyFailure)> {
    let mut tx = conn.begin().await.map_err(|e| {
        (
            0,
            ApplyFailure {
                statement: stmts[0].clone(),
                message: format!("begin transaction: {}", sqlx_error_message(&e)),
            },
        )
    })?;
    let valid_triggers = if sqlite_rebuild {
        sqlite_rebuild::valid_triggers(&mut tx)
            .await
            .map_err(|error| {
                (
                    0,
                    ApplyFailure {
                        statement: "Read SQLite triggers before table rebuild".to_string(),
                        message: sqlx_error_message(&error),
                    },
                )
            })?
    } else {
        Vec::new()
    };
    let mut saved_objects = None;
    let mut rebuilt_table = false;
    for (attempted, sql) in stmts.iter().enumerate() {
        let result = async {
            if sqlite_rebuild {
                if legacy_sqlite_rebuild(&stmts[attempted..]) {
                    // Legacy files used DROP IF EXISTS before creating the copy.
                    // Let the strict CREATE fail if that name is occupied.
                    return Ok(());
                }
                if attempted > 0 && legacy_sqlite_rebuild(&stmts[attempted - 1..]) {
                    let strict = sql.replacen("CREATE TABLE IF NOT EXISTS ", "CREATE TABLE ", 1);
                    if let Some(swap) = sqlite_rebuild::TableSwap::at_drop(stmts, attempted + 2) {
                        return swap.create_replacement(&mut tx, &strict).await;
                    }
                    return execute_sql(&mut tx, &strict).await;
                }
                if let Some(objects) = saved_objects.take() {
                    sqlite_rebuild::rename_replacement(&mut tx, sql, restore_legacy_alter_table)
                        .await?;
                    sqlite_rebuild::restore_objects(&mut tx, objects).await?;
                    rebuilt_table = true;
                    return Ok(());
                }
                if sql.starts_with(SQLITE_REBUILD_MARKER)
                    && let Some(swap) = sqlite_rebuild::TableSwap::at_drop(stmts, attempted + 2)
                {
                    return swap.create_replacement(&mut tx, sql).await;
                }
                if attempted > 0
                    && sql.starts_with("INSERT INTO ")
                    && sqlite_rebuild::TableSwap::at_drop(stmts, attempted + 1).is_some()
                {
                    // Copy every row or abort the rebuild. The table's conflict
                    // policies apply to application writes after the swap.
                    let copy = sql.replacen("INSERT INTO ", "INSERT OR ABORT INTO ", 1);
                    return execute_sql(&mut tx, &copy).await;
                }
                if let Some(swap) = sqlite_rebuild::TableSwap::at_drop(stmts, attempted) {
                    saved_objects = Some(swap.prepare(&mut tx).await?);
                }
            }
            execute_sql(&mut tx, sql).await
        }
        .await;
        if let Err(e) = result {
            let _ = tx.rollback().await;
            return Err((
                attempted,
                ApplyFailure {
                    statement: sql.clone(),
                    message: sqlx_error_message(&e),
                },
            ));
        }
    }
    if rebuilt_table && let Err(e) = sqlite_rebuild::check_views(&mut tx).await {
        let _ = tx.rollback().await;
        return Err((
            stmts.len(),
            ApplyFailure {
                statement: "SQLite view validation after table rebuild".to_string(),
                message: sqlx_error_message(&e),
            },
        ));
    }
    if rebuilt_table && let Err(e) = sqlite_rebuild::check_triggers(&mut tx, valid_triggers).await {
        let _ = tx.rollback().await;
        return Err((
            stmts.len(),
            ApplyFailure {
                statement: "SQLite trigger validation after table rebuild".to_string(),
                message: sqlx_error_message(&e),
            },
        ));
    }
    if sqlite_rebuild && let Err(e) = check_sqlite_foreign_keys(&mut tx).await {
        let _ = tx.rollback().await;
        return Err((
            stmts.len(),
            ApplyFailure {
                statement: "PRAGMA main.foreign_key_check".to_string(),
                message: e.to_string(),
            },
        ));
    }
    if let Some(history) = history
        && let Err(error) = history.finish(&mut tx).await
    {
        let _ = tx.rollback().await;
        return Err((
            stmts.len(),
            ApplyFailure {
                statement: "Update migration history".to_string(),
                message: error.to_string(),
            },
        ));
    }
    tx.commit().await.map_err(|e| {
        (
            stmts.len(),
            ApplyFailure {
                statement: stmts[stmts.len() - 1].clone(),
                message: format!("commit transaction: {}", sqlx_error_message(&e)),
            },
        )
    })
}

async fn sqlite_foreign_keys(conn: &mut AnyConnection) -> sqlx::Result<bool> {
    sqlx::query_scalar::<_, i64>("PRAGMA foreign_keys")
        .persistent(false)
        .fetch_one(conn)
        .await
        .map(|enabled| enabled != 0)
}

async fn set_sqlite_foreign_keys(conn: &mut AnyConnection, enabled: bool) -> sqlx::Result<()> {
    let sql = if enabled {
        "PRAGMA foreign_keys = ON"
    } else {
        "PRAGMA foreign_keys = OFF"
    };
    execute_sql(conn, sql).await?;
    if sqlite_foreign_keys(conn).await? != enabled {
        return Err(sqlx::Error::Protocol(format!("{sql} did not take effect")));
    }
    Ok(())
}

async fn check_sqlite_foreign_keys(conn: &mut AnyConnection) -> sqlx::Result<()> {
    let violation = sqlx::query("PRAGMA main.foreign_key_check")
        .persistent(false)
        .fetch_optional(conn)
        .await?;
    if let Some(row) = violation {
        let child: String = row.try_get(0)?;
        let parent: String = row.try_get(2)?;
        return Err(sqlx::Error::Protocol(format!(
            "foreign key check failed: table {child:?} has a missing reference to {parent:?}"
        )));
    }
    Ok(())
}

fn sqlite_setting_failure(error: sqlx::Error) -> ApplyFailure {
    ApplyFailure {
        statement: "Configure SQLite connection for migration".to_string(),
        message: error.to_string(),
    }
}

async fn execute_sql(conn: &mut AnyConnection, sql: &str) -> sqlx::Result<()> {
    if is_comment_only(sql) {
        return Ok(());
    }
    // MySQL cannot prepare CREATE TRIGGER, PROCEDURE, FUNCTION or EVENT.
    if conn.backend_name() == "MySQL" {
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
            .execute(conn)
            .await?;
    } else {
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
    tx.commit().await.map_err(|e| {
        MigrationError::Database(format!(
            "Failed to commit transaction: {}",
            sqlx_error_message(&e)
        ))
    })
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

    async fn sqlite_test_pool() -> sqlx::Result<AnyPool> {
        sqlx::any::install_default_drivers();
        sqlx::any::AnyPoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
    }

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
        let pool = sqlite_test_pool().await.unwrap();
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
    async fn sqlite_rebuild_rolls_back_invalid_references_and_restores_enforcement() -> Result<()> {
        let pool = sqlite_test_pool().await?;
        let executor = MigrationExecutor::new(pool, DatabaseProvider::Sqlite);
        let mut session = executor.lock().await?;
        for sql in [
            "CREATE TABLE parent (id INTEGER PRIMARY KEY)",
            "CREATE TABLE child (parent_id INTEGER REFERENCES parent(id) ON DELETE CASCADE)",
            "INSERT INTO parent VALUES (1)",
            "INSERT INTO child VALUES (1)",
        ] {
            execute_sql(session.conn(), sql).await?;
        }

        let faulty_rebuild = [
            format!("{SQLITE_REBUILD_MARKER}\nCREATE TABLE replacement (id INTEGER PRIMARY KEY)"),
            "DROP TABLE parent".into(),
            "ALTER TABLE replacement RENAME TO parent".into(),
        ];
        let outcome = session.run_phases(&faulty_rebuild).await;
        assert_eq!(outcome.committed, 0);
        assert_eq!(outcome.rolled_back, faulty_rebuild.len());
        assert_eq!(
            outcome.failure.unwrap().statement,
            "PRAGMA main.foreign_key_check",
        );
        assert!(sqlite_foreign_keys(session.conn()).await?);
        for table in ["parent", "child"] {
            let statement = format!("SELECT count(*) FROM {table}");
            let count: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(statement))
                .fetch_one(session.conn())
                .await?;
            assert_eq!(count, 1, "{table} lost a row");
        }
        assert!(
            execute_sql(session.conn(), "INSERT INTO child VALUES (2)")
                .await
                .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    async fn sqlite_legacy_rebuild_preserves_children_and_refuses_a_name_collision() -> Result<()> {
        let pool = sqlite_test_pool().await?;
        let executor = MigrationExecutor::new(pool, DatabaseProvider::Sqlite);
        let mut session = executor.lock().await?;
        for sql in [
            "CREATE TABLE parent (id INTEGER PRIMARY KEY)",
            "CREATE TABLE child (parent_id INTEGER REFERENCES parent(id) ON DELETE CASCADE)",
            "CREATE TABLE __tmp_parent (marker INTEGER)",
            "INSERT INTO parent VALUES (1)",
            "INSERT INTO child VALUES (1)",
            "INSERT INTO __tmp_parent VALUES (42)",
        ] {
            execute_sql(session.conn(), sql).await?;
        }
        let legacy = [
            r#"DROP TABLE IF EXISTS "__tmp_parent""#,
            r#"CREATE TABLE IF NOT EXISTS "__tmp_parent" (id INTEGER PRIMARY KEY)"#,
            r#"INSERT INTO "__tmp_parent" ("id") SELECT "id" FROM "parent""#,
            r#"DROP TABLE "parent""#,
            r#"ALTER TABLE "__tmp_parent" RENAME TO "parent""#,
        ]
        .map(str::to_owned);
        let outcome = session.run_phases(&legacy).await;
        assert!(!outcome.succeeded());
        let marker: i64 = sqlx::query_scalar("SELECT marker FROM __tmp_parent")
            .fetch_one(session.conn())
            .await?;
        assert_eq!(marker, 42);

        execute_sql(session.conn(), "DROP TABLE __tmp_parent").await?;
        let outcome = session.run_phases(&legacy).await;
        assert!(outcome.succeeded(), "{outcome:?}");
        let parent: i64 = sqlx::query_scalar("SELECT parent_id FROM child")
            .fetch_one(session.conn())
            .await?;
        assert_eq!(parent, 1);
        Ok(())
    }

    #[tokio::test]
    async fn sqlite_rebuild_rolls_back_if_it_invalidates_a_view() -> Result<()> {
        let pool = sqlite_test_pool().await?;
        let executor = MigrationExecutor::new(pool, DatabaseProvider::Sqlite);
        let mut session = executor.lock().await?;
        for sql in [
            "CREATE TABLE article (id INTEGER PRIMARY KEY, title TEXT)",
            "INSERT INTO article VALUES (1, 'original')",
            "CREATE VIEW article_view AS SELECT title FROM article",
        ] {
            execute_sql(session.conn(), sql).await?;
        }

        let rebuild = [
            format!(
                r#"{SQLITE_REBUILD_MARKER}
CREATE TABLE "replacement" (id INTEGER PRIMARY KEY)"#
            ),
            r#"INSERT INTO "replacement" ("id") SELECT "id" FROM "article""#.into(),
            r#"DROP TABLE "article""#.into(),
            r#"ALTER TABLE "replacement" RENAME TO "article""#.into(),
        ];
        let outcome = session.run_phases(&rebuild).await;
        assert_eq!(outcome.committed, 0);
        assert_eq!(outcome.rolled_back, rebuild.len());
        let failure = outcome.failure.unwrap();
        assert!(
            failure.message.contains("no such column: title"),
            "{failure:?}"
        );
        let title: String = sqlx::query_scalar("SELECT title FROM article_view")
            .fetch_one(session.conn())
            .await?;
        assert_eq!(title, "original");
        assert!(sqlite_foreign_keys(session.conn()).await?);
        let legacy: i64 = sqlx::query_scalar("PRAGMA legacy_alter_table")
            .fetch_one(session.conn())
            .await?;
        assert_eq!(legacy, 0);
        Ok(())
    }

    #[tokio::test]
    async fn sqlite_rebuild_retains_table_options_and_expression_indexes() -> Result<()> {
        let pool = sqlite_test_pool().await?;
        let executor = MigrationExecutor::new(pool, DatabaseProvider::Sqlite);
        let mut session = executor.lock().await?;
        for sql in [
            "CREATE TABLE item (id INTEGER PRIMARY KEY, label TEXT) WITHOUT ROWID, STRICT",
            "INSERT INTO item VALUES (1, 'kept')",
            "CREATE UNIQUE INDEX item_label ON item (lower(label))",
            "CREATE TRIGGER item_update AFTER UPDATE OF [label] ON item BEGIN SELECT 1; END",
        ] {
            execute_sql(session.conn(), sql).await?;
        }

        let replacement = |columns: &str, copy_columns: &str| {
            [
                format!("{SQLITE_REBUILD_MARKER}\nCREATE TABLE \"replacement\" ({columns})"),
                format!(
                    "INSERT INTO \"replacement\" ({copy_columns}) SELECT {copy_columns} FROM \"item\""
                ),
                r#"DROP TABLE "item""#.to_string(),
                r#"ALTER TABLE "replacement" RENAME TO "item""#.to_string(),
            ]
        };
        let outcome = session
            .run_phases(&replacement(
                "id INTEGER PRIMARY KEY, label TEXT DEFAULT 'new'",
                "id, label",
            ))
            .await;
        assert!(outcome.succeeded(), "{outcome:?}");
        for sql in [
            "SELECT rowid FROM item",
            "INSERT INTO item VALUES ('invalid', 'new')",
            "INSERT INTO item VALUES (2, 'KEPT')",
        ] {
            assert!(execute_sql(session.conn(), sql).await.is_err(), "{sql}");
        }

        execute_sql(session.conn(), "DROP INDEX item_label").await?;
        let outcome = session
            .run_phases(&replacement("id INTEGER PRIMARY KEY", "id"))
            .await;
        assert_eq!(outcome.committed, 0);
        assert!(
            outcome
                .failure
                .unwrap()
                .message
                .contains("missing column \"label\"")
        );
        let label: String = sqlx::query_scalar("SELECT label FROM item WHERE id = 1")
            .fetch_one(session.conn())
            .await?;
        assert_eq!(label, "kept");
        Ok(())
    }

    #[tokio::test]
    async fn a_manual_down_step_stops_rollback_before_any_sql_or_history_changes() -> Result<()> {
        let pool = sqlite_test_pool().await?;
        let executor = MigrationExecutor::new(pool, DatabaseProvider::Sqlite);
        let mut session = executor.lock().await?;
        session.init().await?;
        let migration = Migration::new(
            "manual_down".into(),
            vec!["CREATE TABLE still_applied (id INTEGER)".into()],
            vec![
                "DROP TABLE still_applied".into(),
                format!("{MANUAL_REVERSAL} CHECK constraint change on still_applied.id"),
            ],
        );
        session.apply_migration(&migration).await?;
        assert!(matches!(
            session.rollback_migration(&migration).await,
            Err(MigrationError::UnsupportedChange(_))
        ));
        assert!(session.is_applied(&migration.name).await?);
        execute_sql(session.conn(), "INSERT INTO still_applied VALUES (1)").await?;
        Ok(())
    }

    #[tokio::test]
    async fn test_migration_lifecycle() {
        let source = r#"
model User {
  id Int @id
  name String
}
"#;
        let schema = parse(source).unwrap();

        let pool = sqlite_test_pool().await.unwrap();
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
    async fn sqlite_history_failure_rolls_back_the_migration_sql() -> Result<()> {
        let pool = sqlite_test_pool().await?;
        let executor = MigrationExecutor::new(pool, DatabaseProvider::Sqlite);
        let mut session = executor.lock().await?;
        session.init().await?;
        let migration = Migration::new(
            "history_failure".into(),
            vec![
                "CREATE TABLE item (id INTEGER PRIMARY KEY)".into(),
                "INSERT INTO item VALUES (42)".into(),
            ],
            vec!["DROP TABLE item".into()],
        );
        execute_sql(
            session.conn(),
            "CREATE TRIGGER reject_insert BEFORE INSERT ON _nautilus_migrations
             BEGIN SELECT RAISE(ABORT, 'history write refused'); END",
        )
        .await?;
        let error = session.apply_migration(&migration).await.unwrap_err();
        assert!(error.to_string().contains("No statement was committed"));
        assert!(!session.is_applied(&migration.name).await?);
        assert!(session.interrupted_migration().await?.is_none());
        execute_sql(session.conn(), "DROP TRIGGER reject_insert").await?;
        session.apply_migration(&migration).await?;

        execute_sql(
            session.conn(),
            "CREATE TRIGGER reject_delete BEFORE DELETE ON _nautilus_migrations
             BEGIN SELECT RAISE(ABORT, 'history write refused'); END",
        )
        .await?;
        let error = session.rollback_migration(&migration).await.unwrap_err();
        assert!(error.to_string().contains("No statement was committed"));
        assert!(session.is_applied(&migration.name).await?);
        let id: i64 = sqlx::query_scalar("SELECT id FROM item")
            .fetch_one(session.conn())
            .await?;
        assert_eq!(id, 42);
        Ok(())
    }

    #[tokio::test]
    async fn drift_names_applied_migrations_that_changed_or_disappeared() {
        let pool = sqlite_test_pool().await.unwrap();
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
