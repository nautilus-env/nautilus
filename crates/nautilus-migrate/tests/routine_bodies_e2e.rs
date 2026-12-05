//! Hand-written migration files whose triggers, stored procedures and
//! `BEGIN ATOMIC` bodies hold semicolons, loaded the way `migrate apply` loads
//! them, then applied, exercised and rolled back.

use nautilus_migrate::{DatabaseProvider, Migration, MigrationExecutor, MigrationFileStore};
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
    eprintln!("skipping routine body E2E test: {reason}");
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

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn postgres_migration_errors_omit_the_server_source_line()
-> Result<(), Box<dyn std::error::Error>> {
    let Some(pool) = connect(&postgres_url()).await else {
        return skip_missing_prerequisite("PostgreSQL connection failed");
    };
    let executor = MigrationExecutor::new(pool, DatabaseProvider::Postgres);
    let mut session = executor.lock().await?;
    session.init().await?;
    let migration = Migration::new(
        format!("invalid_sql_{}", unique_suffix()),
        vec!["SELECT 1 FROM".to_string()],
        vec![],
    );
    let error = session
        .apply_migration(&migration)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("syntax error at end of input"), "{error}");
    assert!(!error.contains(" at line "), "{error}");
    Ok(())
}

async fn count(pool: &AnyPool, sql: &str) -> i64 {
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .persistent(false)
        .fetch_one(pool)
        .await
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .try_get(0)
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
}

struct Case<'a> {
    provider: DatabaseProvider,
    up: &'a str,
    down: &'a str,
    statements: usize,
    exercise: &'a str,
    check: &'a str,
    expected: i64,
}

async fn apply_exercise_and_roll_back(
    pool: &AnyPool,
    case: Case<'_>,
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let name = format!("20261205000000_routines_{}", unique_suffix());
    let folder = dir.path().join(&name);
    std::fs::create_dir_all(&folder)?;
    std::fs::write(folder.join("up.sql"), case.up)?;
    std::fs::write(folder.join("down.sql"), case.down)?;

    let executor = MigrationExecutor::new(pool.clone(), case.provider);
    executor.init().await?;
    let mut session = executor.lock().await?;
    let store = MigrationFileStore::new(dir.path());
    let migration = session.load_migration(&store, &name).await?;
    assert_eq!(
        migration.up_sql.len(),
        case.statements,
        "{:#?}",
        migration.up_sql
    );

    session.apply_migration(&migration).await?;
    sqlx::query(sqlx::AssertSqlSafe(case.exercise))
        .persistent(false)
        .execute(pool)
        .await?;
    assert_eq!(count(pool, case.check).await, case.expected);
    session.rollback_migration(&migration).await?;
    Ok(())
}

#[tokio::test]
async fn sqlite_applies_and_rolls_back_a_trigger_body() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let url = format!(
        "sqlite:{}?mode=rwc",
        dir.path()
            .join("routines.db")
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/")
    );
    let pool = connect(&url).await.expect("SQLite opens a file database");

    apply_exercise_and_roll_back(
        &pool,
        Case {
            provider: DatabaseProvider::Sqlite,
            up: r#"CREATE TABLE note (id INTEGER PRIMARY KEY, body TEXT NOT NULL);
CREATE TABLE audit (body TEXT NOT NULL);

CREATE TRIGGER note_audit AFTER INSERT ON note
WHEN CASE WHEN NEW.body = '' THEN 0 ELSE 1 END
BEGIN
  INSERT INTO audit VALUES (NEW.body);
  INSERT INTO audit VALUES (CASE WHEN NEW.body LIKE '%;%' THEN 'semi' ELSE 'plain' END);
END;
"#,
            down: "DROP TRIGGER note_audit;\nDROP TABLE audit;\nDROP TABLE note;\n",
            statements: 3,
            exercise: "INSERT INTO note (body) VALUES ('a;b'), ('')",
            check: "SELECT COUNT(*) FROM audit",
            expected: 2,
        },
    )
    .await?;

    let left = count(
        &pool,
        "SELECT COUNT(*) FROM sqlite_master WHERE name IN ('note', 'audit', 'note_audit')",
    )
    .await;
    assert_eq!(left, 0, "down.sql removed the trigger and both tables");
    pool.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a running PostgreSQL instance (run `docker compose up -d` first)"]
async fn postgres_applies_and_rolls_back_begin_atomic_bodies()
-> Result<(), Box<dyn std::error::Error>> {
    let Some(pool) = connect(&postgres_url()).await else {
        return skip_missing_prerequisite("cannot connect to PostgreSQL");
    };
    let suffix = unique_suffix();
    let up = format!(
        r#"CREATE TABLE "note_{suffix}" (id SERIAL PRIMARY KEY, body TEXT NOT NULL);

CREATE FUNCTION "note_count_{suffix}"() RETURNS bigint LANGUAGE SQL
BEGIN ATOMIC
  SELECT CASE WHEN count(*) > 0 THEN count(*) ELSE 0 END FROM "note_{suffix}";
END;

CREATE PROCEDURE "add_note_{suffix}"(b text) LANGUAGE SQL
BEGIN ATOMIC
  INSERT INTO "note_{suffix}" (body) VALUES (b);
  INSERT INTO "note_{suffix}" (body) VALUES (b || ';');
END;
"#
    );
    let down = format!(
        "DROP PROCEDURE \"add_note_{suffix}\"(text);\nDROP FUNCTION \"note_count_{suffix}\"();\nDROP TABLE \"note_{suffix}\";\n"
    );
    let exercise = format!("CALL \"add_note_{suffix}\"('a')");
    let check = format!("SELECT \"note_count_{suffix}\"()");

    apply_exercise_and_roll_back(
        &pool,
        Case {
            provider: DatabaseProvider::Postgres,
            up: &up,
            down: &down,
            statements: 3,
            exercise: &exercise,
            check: &check,
            expected: 2,
        },
    )
    .await?;

    let left = count(
        &pool,
        &format!("SELECT COUNT(*) FROM pg_proc WHERE proname LIKE '%_{suffix}'"),
    )
    .await;
    assert_eq!(left, 0, "down.sql removed the function and the procedure");
    pool.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a running MySQL instance (run `docker compose up -d` first)"]
async fn mysql_applies_and_rolls_back_a_stored_procedure_body()
-> Result<(), Box<dyn std::error::Error>> {
    let Some(pool) = connect(&mysql_url()).await else {
        return skip_missing_prerequisite("cannot connect to MySQL");
    };
    let suffix = unique_suffix();
    let up = format!(
        r#"CREATE TABLE `note_{suffix}` (id INT AUTO_INCREMENT PRIMARY KEY, body VARCHAR(50) NOT NULL);

CREATE PROCEDURE `fill_{suffix}`(IN n INT)
fill_block: BEGIN
  DECLARE i INT DEFAULT 0;
  DECLARE EXIT HANDLER FOR SQLEXCEPTION BEGIN ROLLBACK; RESIGNAL; END;
  IF n < 0 THEN LEAVE fill_block; END IF;
  fill_loop: LOOP
    SET i = i + 1;
    IF i > n THEN LEAVE fill_loop; END IF;
    INSERT INTO `note_{suffix}` (body)
      VALUES (CONCAT(CASE WHEN i > 1 THEN 'n;' ELSE 'n' END, REPEAT('x', i)));
  END LOOP fill_loop;
  CASE n
    WHEN 0 THEN SET i = 0;
    ELSE INSERT INTO `note_{suffix}` (body) VALUES ('done');
  END CASE;
END fill_block;
"#
    );
    let down = format!("DROP PROCEDURE `fill_{suffix}`;\nDROP TABLE `note_{suffix}`;\n");
    let exercise = format!("CALL `fill_{suffix}`(2)");
    let check = format!("SELECT COUNT(*) FROM `note_{suffix}`");

    apply_exercise_and_roll_back(
        &pool,
        Case {
            provider: DatabaseProvider::Mysql,
            up: &up,
            down: &down,
            statements: 2,
            exercise: &exercise,
            check: &check,
            expected: 3,
        },
    )
    .await?;

    let left = count(
        &pool,
        &format!(
            "SELECT COUNT(*) FROM information_schema.routines \
             WHERE routine_schema = DATABASE() AND routine_name = 'fill_{suffix}'"
        ),
    )
    .await;
    assert_eq!(left, 0, "down.sql removed the procedure");
    pool.close().await;
    Ok(())
}
