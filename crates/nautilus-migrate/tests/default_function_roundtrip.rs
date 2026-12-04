//! Real-database check of the defaults with no schema-level SQL of their own:
//! a `dbgenerated("…")` expression lands in the table and fills the row, the
//! identifiers the engine generates leave the column without a `DEFAULT`, and
//! `db pull` brings an unknown expression back as `dbgenerated` so the next
//! push changes nothing.

mod common;

use nautilus_core::TableName;
use nautilus_migrate::live::LiveSchema;
use nautilus_migrate::{
    ApplyPlan, DatabaseProvider, DdlGenerator, DiffApplier, MigrationExecutor, SchemaDiff,
    SchemaInspector, serialize_live_schema,
};
use sqlx::{AnyPool, Row};

fn unique_suffix() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "{}_{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    )
}

fn skip_missing_prerequisite(reason: &str) -> Result<(), Box<dyn std::error::Error>> {
    if std::env::var_os("NAUTILUS_REQUIRE_E2E").is_some() {
        return Err(format!("required E2E prerequisite missing: {reason}").into());
    }
    eprintln!("skipping default function E2E test: {reason}");
    Ok(())
}

/// The expressions, each written the way its database reports it back, and
/// the length of the text `token` gets.
fn expressions(provider: DatabaseProvider) -> (&'static str, &'static str, usize) {
    match provider {
        DatabaseProvider::Postgres => ("md5('seed')", "concat('a', 'b')", 32),
        DatabaseProvider::Mysql => ("lower(hex(random_bytes(8)))", "concat('a','b')", 16),
        DatabaseProvider::Sqlite => ("lower(hex(randomblob(8)))", "'a' || 'b'", 16),
    }
}

fn schema(provider: DatabaseProvider, table: &str) -> String {
    let (token, pair, _) = expressions(provider);
    format!(
        r#"model Item {{
  id    String  @id @default(cuid())
  token String  @default(dbgenerated("{token}"))
  pair  String  @default(dbgenerated("{pair}"))
  label String  @default(dbgenerated("'draft'"))
  num   Int     @default(dbgenerated("7"))
  doc   Json    @default(dbgenerated("'[1]'"))
  note  String? @default(dbgenerated())

  @@map("{table}")
}}"#
    )
}

async fn round_trip(
    provider: DatabaseProvider,
    url: String,
) -> Result<(), Box<dyn std::error::Error>> {
    sqlx::any::install_default_drivers();
    let suffix = unique_suffix();
    let table = format!("defaults_{suffix}");
    let quoted = match provider {
        DatabaseProvider::Mysql => format!("`{table}`"),
        _ => format!("\"{table}\""),
    };
    let Ok(pool) = AnyPool::connect(&url).await else {
        return skip_missing_prerequisite(&format!("cannot connect to {provider:?}"));
    };

    let result = async {
        let target = common::parse(&schema(provider, &table))?;
        let mut conn = pool.acquire().await?;
        for statement in DdlGenerator::new(provider).generate_create_tables(&target)? {
            sqlx::query(sqlx::AssertSqlSafe(statement))
                .persistent(false)
                .execute(&mut *conn)
                .await?;
        }
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "INSERT INTO {quoted} (id) VALUES ('c1')"
        )))
        .persistent(false)
        .execute(&mut *conn)
        .await?;
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT token, pair, label, num, note FROM {quoted}"
        )))
        .persistent(false)
        .fetch_one(&mut *conn)
        .await?;
        let token: String = row.try_get("token")?;
        assert_eq!(
            token.len(),
            expressions(provider).2,
            "{provider:?}: {token}"
        );
        assert!(
            token.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "{token}"
        );
        assert_eq!(row.try_get::<String, _>("pair")?, "ab");
        assert_eq!(row.try_get::<String, _>("label")?, "draft");
        let num: i64 = row
            .try_get::<i64, _>("num")
            .or_else(|_| row.try_get::<i32, _>("num").map(i64::from))?;
        assert_eq!(num, 7);
        assert_eq!(row.try_get::<Option<String>, _>("note")?, None);
        drop(conn);

        let inspected = SchemaInspector::new(provider, &url).inspect().await?;
        let key = TableName::new(table.as_str());
        let mut live = LiveSchema::default();
        live.tables
            .insert(key.clone(), inspected.tables[&key].clone());
        let id = live.tables[&key]
            .columns
            .iter()
            .find(|column| column.name == "id")
            .unwrap();
        assert_eq!(id.default_value, None, "{provider:?}");

        let drift = SchemaDiff::compute(&live, &target, provider);
        assert!(
            drift.is_empty(),
            "{provider:?}: push left a diff: {drift:?}"
        );

        let pulled_source = serialize_live_schema(&live, provider, "env(\"DATABASE_URL\")");
        let (token_sql, _, _) = expressions(provider);
        assert!(
            pulled_source.contains(&format!("@default(dbgenerated(\"{token_sql}\"))")),
            "{provider:?}:\n{pulled_source}"
        );
        let pulled = common::parse(&pulled_source)?;
        let drift = SchemaDiff::compute(&live, &pulled, provider);
        assert!(
            drift.is_empty(),
            "{provider:?}: the pulled schema differs from the database: {drift:?}\n{pulled_source}"
        );
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;

    let _ = sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP TABLE IF EXISTS {quoted}"
    )))
    .persistent(false)
    .execute(&pool)
    .await;
    pool.close().await;
    result
}

#[tokio::test]
async fn sqlite_adds_expression_defaults_to_existing_rows() -> Result<(), Box<dyn std::error::Error>>
{
    let dir = tempfile::tempdir()?;
    let url = format!(
        "sqlite:{}?mode=rwc",
        dir.path()
            .join("add.db")
            .display()
            .to_string()
            .replace('\\', "/")
    );
    let provider = DatabaseProvider::Sqlite;
    sqlx::any::install_default_drivers();
    let pool = AnyPool::connect(&url).await?;
    sqlx::query("CREATE TABLE Item (id INTEGER NOT NULL PRIMARY KEY)")
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO Item (id) VALUES (17)")
        .execute(&pool)
        .await?;

    let target = common::parse(
        r#"model Item {
            id        Int      @id
            createdAt DateTime @default(now())
            updatedAt DateTime @updatedAt
            token     String   @default(dbgenerated("hex(randomblob(8))"))
            label     String   @default("existing")
        }"#,
    )?;
    let inspector = SchemaInspector::new(provider, &url);
    let live = inspector.inspect().await?;
    let ddl = DdlGenerator::new(provider);
    let applier = DiffApplier::new(provider, &ddl, &target, &live);
    let changes = SchemaDiff::compute(&live, &target, provider);
    let plan = ApplyPlan::for_changes(provider, &applier, &live, &changes)?;
    let outcome = MigrationExecutor::new(pool.clone(), provider)
        .apply_plan(&plan)
        .await?;
    assert!(outcome.succeeded(), "{outcome:?}");

    let row = sqlx::query(
        "SELECT CAST(createdAt AS TEXT) AS createdAt, CAST(updatedAt AS TEXT) AS updatedAt, \
         token, label FROM Item WHERE id = 17",
    )
    .fetch_one(&pool)
    .await?;
    assert!(row.try_get::<String, _>("createdAt")?.contains('T'));
    assert!(row.try_get::<String, _>("updatedAt")?.contains('T'));
    assert_eq!(row.try_get::<String, _>("token")?.len(), 16);
    assert_eq!(row.try_get::<String, _>("label")?, "existing");
    let remaining = SchemaDiff::compute(&inspector.inspect().await?, &target, provider);
    assert!(remaining.is_empty(), "{remaining:?}");
    Ok(())
}

#[tokio::test]
async fn sqlite_dbgenerated_defaults_fill_rows_and_survive_a_pull()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let url = format!(
        "sqlite:{}?mode=rwc",
        dir.path()
            .join("defaults.db")
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/")
    );
    round_trip(DatabaseProvider::Sqlite, url).await
}

#[tokio::test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
async fn postgres_dbgenerated_defaults_fill_rows_and_survive_a_pull()
-> Result<(), Box<dyn std::error::Error>> {
    let url = std::env::var("NAUTILUS_TEST_POSTGRES_URL")
        .unwrap_or_else(|_| "postgres://nautilus:nautilus@localhost/nautilus_test".to_string());
    round_trip(DatabaseProvider::Postgres, url).await
}

#[tokio::test]
#[ignore = "requires MySQL; set NAUTILUS_TEST_MYSQL_URL"]
async fn mysql_preserves_backslashes_in_defaults_checks_and_enums()
-> Result<(), Box<dyn std::error::Error>> {
    let url = std::env::var("NAUTILUS_TEST_MYSQL_URL")
        .unwrap_or_else(|_| "mysql://nautilus:nautilus@localhost:3306/nautilus_test".to_string());
    let Ok(pool) = sqlx::MySqlPool::connect(&url).await else {
        return skip_missing_prerequisite("cannot connect to MySQL");
    };
    let provider = DatabaseProvider::Mysql;
    let table = format!("escaped_{}", unique_suffix());
    let quoted = provider.quote_identifier(&table);
    let target = common::parse(&format!(
        r#"datasource db {{ provider = "mysql" url = env("DATABASE_URL") }}
            enum Drive {{ Plain Win @map("C:\\dir") }}
            model Item {{
                id    Int    @id
                path  String @default("C:\\temp")
                tail  String @default("a\\")
                label String @check(label <> 'C:\\x')
                kind  Drive  @default(Win)
                @@map("{table}")
            }}"#,
    ))?;

    let result = async {
        for statement in DdlGenerator::new(provider).generate_create_tables(&target)? {
            sqlx::query(sqlx::AssertSqlSafe(statement))
                .execute(&pool)
                .await?;
        }
        let insert = format!("INSERT INTO {quoted} (id, label) VALUES (?, ?)");
        sqlx::query(sqlx::AssertSqlSafe(insert.as_str()))
            .bind(1)
            .bind("C:x")
            .execute(&pool)
            .await?;
        let error = sqlx::query(sqlx::AssertSqlSafe(insert.as_str()))
            .bind(2)
            .bind(r"C:\x")
            .execute(&pool)
            .await
            .expect_err("the check must reject the string with a backslash");
        assert_eq!(
            error.as_database_error().and_then(|e| e.code()).as_deref(),
            Some("HY000")
        );
        let row: (String, String, String) = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT path, tail, kind FROM {quoted} WHERE id = 1"
        )))
        .fetch_one(&pool)
        .await?;
        assert_eq!(row, (r"C:\temp".into(), "a\\".into(), r"C:\dir".into()));

        let mut inspected = SchemaInspector::new(provider, &url).inspect().await?;
        inspected.tables.retain(|name, _| name.name == table);
        let drift = SchemaDiff::compute(&inspected, &target, provider);
        assert!(drift.is_empty(), "{drift:?}");
        let pulled = serialize_live_schema(&inspected, provider, "env(\"DATABASE_URL\")");
        let drift = SchemaDiff::compute(&inspected, &common::parse(&pulled)?, provider);
        assert!(drift.is_empty(), "{drift:?}\n{pulled}");
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP TABLE IF EXISTS {quoted}"
    )))
    .execute(&pool)
    .await?;
    result
}

#[tokio::test]
#[ignore = "requires MySQL; set NAUTILUS_TEST_MYSQL_URL"]
async fn mysql_dbgenerated_defaults_fill_rows_and_survive_a_pull()
-> Result<(), Box<dyn std::error::Error>> {
    let url = std::env::var("NAUTILUS_TEST_MYSQL_URL")
        .unwrap_or_else(|_| "mysql://nautilus:nautilus@localhost:3306/nautilus_test".to_string());
    round_trip(DatabaseProvider::Mysql, url).await
}
