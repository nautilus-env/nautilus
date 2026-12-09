//! Real-database checks that a failure after a committed statement is reported
//! as a part-way stop, not as a full rollback, and that a failure which kept
//! nothing is not reported as a part-way stop.
//!
//! The two providers reach the part-way state differently: PostgreSQL needs a
//! phase boundary, because `ALTER TYPE ... ADD VALUE` cannot share a
//! transaction, while MySQL commits implicitly around DDL so the very first
//! statement of a transaction is already durable.

mod common;

use nautilus_core::TableName;
use nautilus_migrate::{
    ApplyPlan, Change, DatabaseProvider, DdlGenerator, DiffApplier, LiveSchema, Migration,
    MigrationDirection, MigrationError, MigrationExecutor, MigrationFileStore,
};
use sqlx::{AnyPool, Row};

fn postgres_url() -> String {
    std::env::var("NAUTILUS_TEST_POSTGRES_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .unwrap_or_else(|_| "postgres://nautilus:nautilus@localhost/nautilus_test".to_string())
}

fn mysql_url() -> String {
    std::env::var("NAUTILUS_TEST_MYSQL_URL")
        .unwrap_or_else(|_| "mysql://nautilus:nautilus@localhost:3306/nautilus_test".to_string())
}

fn skip_missing_prerequisite(reason: &str) -> Result<(), Box<dyn std::error::Error>> {
    if std::env::var_os("NAUTILUS_REQUIRE_E2E").is_some() {
        return Err(format!("required E2E prerequisite missing: {reason}").into());
    }
    eprintln!("skipping apply-phase E2E test: {reason}");
    Ok(())
}

fn unique_suffix() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "{}_{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    )
}

async fn connect(url: &str) -> Option<AnyPool> {
    sqlx::any::install_default_drivers();
    AnyPool::connect(url).await.ok()
}

async fn drop_quietly(pool: &AnyPool, statements: &[String]) {
    for sql in statements {
        let _ = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
            .persistent(false)
            .execute(pool)
            .await;
    }
}

async fn table_exists(pool: &AnyPool, provider: DatabaseProvider, name: &str) -> bool {
    let sql = match provider {
        DatabaseProvider::Postgres => "SELECT to_regclass($1) IS NOT NULL AS present",
        _ => {
            "SELECT COUNT(*) > 0 AS present FROM information_schema.tables \
             WHERE table_schema = DATABASE() AND table_name = ?"
        }
    };
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(name)
        .persistent(false)
        .fetch_one(pool)
        .await
        .expect("existence probe");
    row.try_get::<bool, _>("present")
        .or_else(|_| row.try_get::<i32, _>("present").map(|v| v != 0))
        .expect("existence probe returns a boolean")
}

fn generated_failure_plan(
    provider: DatabaseProvider,
    table: &str,
    enum_name: Option<&str>,
) -> ApplyPlan {
    let schema = common::parse(&format!("model Kept {{ id Int @id @@map(\"{table}\") }}")).unwrap();
    let live = LiveSchema::default();
    let ddl = DdlGenerator::new(provider);
    let applier = DiffApplier::new(provider, &ddl, &schema, &live);
    let mut changes = Vec::new();
    if let Some(name) = enum_name {
        changes.push(Change::AlterEnum {
            name: name.into(),
            added_variants: vec!["blue".into()],
            removed_variants: vec![],
            reordered: false,
        });
    }
    changes.push(Change::NewTable(schema.models["Kept"].clone()));
    changes.push(Change::IndexAdded {
        table: TableName::new(format!("{table}_missing")),
        columns: vec!["id".into()],
        orders: Vec::new(),
        unique: false,
        kind: nautilus_schema::ir::IndexKind::Default,
        index_name: None,
        predicate: None,
    });
    ApplyPlan::from_changes(
        provider,
        changes
            .iter()
            .map(|c| applier.plan_for(c).unwrap())
            .collect(),
    )
}

#[tokio::test]
async fn sqlite_reports_a_rolled_back_failure_as_a_database_error() {
    let dir = tempfile::tempdir().unwrap();
    let url = format!(
        "sqlite:{}?mode=rwc",
        dir.path()
            .join("phases.db")
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/")
    );
    let pool = connect(&url).await.expect("SQLite opens a file database");
    let executor = MigrationExecutor::new(pool.clone(), DatabaseProvider::Sqlite);
    executor.init().await.unwrap();

    let failing_up = Migration::new(
        "001_failing_up".to_string(),
        vec![
            "CREATE TABLE \"kept\" (id INTEGER PRIMARY KEY)".to_string(),
            "INSERT INTO \"missing\" VALUES (1)".to_string(),
        ],
        vec![],
    );
    match executor.apply_migration(&failing_up).await {
        Err(error @ MigrationError::Database(_)) => {
            let message = error.to_string();
            assert!(
                message.starts_with("Database error: Migration '001_failing_up' stopped on `INSERT INTO \"missing\" VALUES (1)`: error returned from database: ")
                    && message.ends_with(". No statement was committed"),
                "{message}"
            );
        }
        other => panic!("nothing was kept, so this is not a part-way stop: {other:?}"),
    }
    let recorded = executor
        .migration_status(std::slice::from_ref(&failing_up))
        .await
        .unwrap();
    assert!(!recorded[0].1, "a failed migration is not recorded");
    assert!(!sqlite_table_exists(&pool, "kept").await);

    let failing_down = Migration::new(
        "002_failing_down".to_string(),
        vec!["CREATE TABLE \"kept\" (id INTEGER PRIMARY KEY)".to_string()],
        vec![
            "DROP TABLE \"kept\"".to_string(),
            "DROP TABLE \"missing\"".to_string(),
        ],
    );
    executor.apply_migration(&failing_down).await.unwrap();
    assert!(matches!(
        executor.rollback_migration(&failing_down).await,
        Err(MigrationError::Database(_))
    ));
    let recorded = executor
        .migration_status(std::slice::from_ref(&failing_down))
        .await
        .unwrap();
    assert!(
        recorded[0].1,
        "a failed rollback leaves the migration recorded"
    );
    assert!(sqlite_table_exists(&pool, "kept").await);

    pool.close().await;
}

async fn sqlite_table_exists(pool: &AnyPool, name: &str) -> bool {
    let count: i64 = sqlx::query("SELECT COUNT(*) AS n FROM sqlite_master WHERE name = ?")
        .bind(name)
        .persistent(false)
        .fetch_one(pool)
        .await
        .expect("existence probe")
        .try_get("n")
        .expect("existence probe returns a count");
    count > 0
}

#[tokio::test]
#[ignore = "requires a running PostgreSQL instance (run `docker compose up -d` first)"]
async fn postgres_reports_a_committed_phase_before_the_failure()
-> Result<(), Box<dyn std::error::Error>> {
    postgres_failure(false).await?;
    postgres_failure(true).await
}

#[tokio::test]
#[ignore = "requires a running PostgreSQL instance (run `docker compose up -d` first)"]
async fn postgres_uses_an_enum_value_added_by_a_statement_with_a_comment()
-> Result<(), Box<dyn std::error::Error>> {
    let Some(pool) = connect(&postgres_url()).await else {
        return skip_missing_prerequisite("cannot connect to PostgreSQL");
    };
    let suffix = unique_suffix();
    let stage = format!("stage_{suffix}");
    let table = format!("item_{suffix}");
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE TYPE {stage} AS ENUM ('old')"
    )))
    .execute(&pool)
    .await?;

    let project = tempfile::tempdir()?;
    let store = MigrationFileStore::new(project.path().join("migrations"));
    store.write_migration(
        &format!("enum_{suffix}"),
        &[
            format!("-- Add the value before using it\nALTER TYPE {stage} ADD VALUE 'new'"),
            format!("CREATE TABLE {table} (stage {stage} NOT NULL DEFAULT 'new')"),
        ],
        &[],
    )?;
    let executor = MigrationExecutor::new(pool.clone(), DatabaseProvider::Postgres);
    executor.init().await?;
    let result = executor
        .apply_migration(&store.load_migration(&format!("enum_{suffix}"))?)
        .await;
    let value = sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(format!(
        "INSERT INTO {table} DEFAULT VALUES RETURNING stage::text"
    )))
    .fetch_one(&pool)
    .await;
    drop_quietly(
        &pool,
        &[
            format!("DROP TABLE IF EXISTS {table}"),
            format!("DROP TYPE IF EXISTS {stage}"),
        ],
    )
    .await;
    result?;
    assert_eq!(value?, "new");
    Ok(())
}

async fn postgres_failure(generated: bool) -> Result<(), Box<dyn std::error::Error>> {
    let Some(pool) = connect(&postgres_url()).await else {
        return skip_missing_prerequisite("cannot connect to PostgreSQL");
    };

    let suffix = unique_suffix();
    let enum_name = format!("shade_{suffix}");
    let table = format!("box_{suffix}");
    drop_quietly(
        &pool,
        &[
            format!("DROP TABLE IF EXISTS \"{table}\""),
            format!("DROP TYPE IF EXISTS \"{enum_name}\""),
        ],
    )
    .await;

    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE TYPE \"{enum_name}\" AS ENUM ('red')"
    )))
    .persistent(false)
    .execute(&pool)
    .await?;

    let executor = MigrationExecutor::new(pool.clone(), DatabaseProvider::Postgres);
    executor.init().await?;

    // The ADD VALUE commits on its own; the table then fails on an unknown type.
    let migration = Migration::new(
        format!("partial_{suffix}"),
        vec![
            format!("ALTER TYPE \"{enum_name}\" ADD VALUE IF NOT EXISTS 'blue'"),
            format!("CREATE TABLE \"{table}\" (id INT PRIMARY KEY)"),
            format!("CREATE TABLE \"{table}_2\" (id no_such_type)"),
        ],
        vec![],
    );

    let outcome = if generated {
        executor
            .apply_plan(&generated_failure_plan(
                DatabaseProvider::Postgres,
                &table,
                Some(&enum_name),
            ))
            .await?
    } else {
        executor.apply_migration_reporting(&migration).await?
    };

    assert!(outcome.failure.is_some(), "the third statement must fail");
    assert_eq!(outcome.committed, 1, "the ADD VALUE phase is durable");
    assert_eq!(outcome.rolled_back, 1, "the CREATE TABLE phase is undone");
    assert_eq!(outcome.not_applied, 1);
    assert!(
        outcome.left_partial_state(),
        "reporting this as a full rollback would be wrong"
    );

    let variants: i64 = sqlx::query(
        "SELECT COUNT(*) AS n FROM pg_enum e \
         JOIN pg_type t ON t.oid = e.enumtypid WHERE t.typname = $1",
    )
    .bind(&enum_name)
    .persistent(false)
    .fetch_one(&pool)
    .await?
    .try_get("n")?;
    assert_eq!(variants, 2, "the committed ADD VALUE survived the failure");

    assert!(
        !table_exists(&pool, DatabaseProvider::Postgres, &table).await,
        "the transactional phase really did roll back"
    );

    drop_quietly(
        &pool,
        &[
            format!("DROP TABLE IF EXISTS \"{table}\""),
            format!("DROP TYPE IF EXISTS \"{enum_name}\""),
        ],
    )
    .await;
    check_recovery(&executor, &migration, generated).await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a running MySQL instance (run `docker compose up -d` first)"]
async fn mysql_reports_ddl_that_implicitly_committed_before_the_failure()
-> Result<(), Box<dyn std::error::Error>> {
    mysql_failure(false).await?;
    mysql_failure(true).await
}

async fn mysql_failure(generated: bool) -> Result<(), Box<dyn std::error::Error>> {
    let Some(pool) = connect(&mysql_url()).await else {
        return skip_missing_prerequisite("cannot connect to MySQL");
    };

    let suffix = unique_suffix();
    let kept = format!("kept_{suffix}");
    let broken = format!("broken_{suffix}");
    drop_quietly(
        &pool,
        &[
            format!("DROP TABLE IF EXISTS `{kept}`"),
            format!("DROP TABLE IF EXISTS `{broken}`"),
        ],
    )
    .await;

    let executor = MigrationExecutor::new(pool.clone(), DatabaseProvider::Mysql);
    executor.init().await?;

    let migration = Migration::new(
        format!("partial_{suffix}"),
        vec![
            format!("CREATE TABLE `{kept}` (id INT PRIMARY KEY)"),
            format!("CREATE TABLE `{broken}` (id no_such_type)"),
        ],
        vec![],
    );

    let outcome = if generated {
        executor
            .apply_plan(&generated_failure_plan(
                DatabaseProvider::Mysql,
                &kept,
                None,
            ))
            .await?
    } else {
        executor.apply_migration_reporting(&migration).await?
    };

    assert!(outcome.failure.is_some(), "the second statement must fail");
    assert_eq!(
        outcome.committed, 1,
        "MySQL committed the first CREATE TABLE implicitly"
    );
    assert_eq!(
        outcome.rolled_back, 0,
        "there is nothing a MySQL rollback can undo here"
    );
    assert!(outcome.left_partial_state());

    assert!(
        table_exists(&pool, DatabaseProvider::Mysql, &kept).await,
        "the first table is still there, so this was not a full rollback"
    );

    drop_quietly(
        &pool,
        &[
            format!("DROP TABLE IF EXISTS `{kept}`"),
            format!("DROP TABLE IF EXISTS `{broken}`"),
        ],
    )
    .await;
    check_recovery(&executor, &migration, generated).await?;
    Ok(())
}

async fn check_recovery(
    executor: &MigrationExecutor,
    migration: &Migration,
    generated: bool,
) -> nautilus_migrate::Result<()> {
    let mut session = executor.lock().await?;
    if generated {
        assert!(session.interrupted_migration().await?.is_none());
    } else {
        assert_eq!(
            session.interrupted_migration().await?,
            Some((migration.name.clone(), MigrationDirection::Up)),
        );
        assert!(matches!(
            session.apply_migration(migration).await,
            Err(MigrationError::InvalidState(_)),
        ));
        assert!(session.resolve_rolled_back(&migration.name).await?);
        assert!(session.interrupted_migration().await?.is_none());
    }
    Ok(())
}
