//! The date, time, interval, network and narrow numeric scalars against a live
//! database: the columns `db push` creates are introspected as the types they
//! were declared with, so the next diff is empty, and `db pull` spells them
//! back as the same schema types.

mod common;

use nautilus_core::TableName;
use nautilus_migrate::live::LiveSchema;
use nautilus_migrate::{DatabaseProvider, DdlGenerator, SchemaDiff, SchemaInspector};
use sqlx::AnyPool;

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
    eprintln!("skipping scalar types E2E test: {reason}");
    Ok(())
}

fn schema(provider: DatabaseProvider, table: &str, composite: &str) -> String {
    let postgres_only = if provider == DatabaseProvider::Postgres {
        format!(
            r#"
  address Inet
  network Cidr?
  uptime  Interval
  windows Interval[]
  ratios  Float4[]
  days    Date[]
  seen    DateTimeTz[]
  slot    {composite}?
}}

type {composite} {{
  day   Date
  at    DateTimeTz
  clock Time
  ratio Float4
  seats SmallInt
}}"#
        )
    } else {
        "\n}".to_string()
    };
    format!(
        r#"model Shift {{
  id        Int        @id
  day       Date       @default("2026-01-01")
  starts    Time       @default("08:30:00")
  startsAt  DateTimeTz @default(now())
  touchedAt DateTimeTz @updatedAt
  seats     SmallInt   @default(2)
  ratio     Float4     @default(0.5)
  @@map("{table}"){postgres_only}"#
    )
}

async fn round_trip(
    provider: DatabaseProvider,
    url: String,
) -> Result<(), Box<dyn std::error::Error>> {
    sqlx::any::install_default_drivers();
    let suffix = unique_suffix();
    let table = format!("shifts_{suffix}");
    let composite = format!("Slot{suffix}");
    let (url, cleanup) = match provider {
        DatabaseProvider::Postgres => {
            let namespace = format!("nautilus_scalars_{suffix}");
            let Ok(admin) = AnyPool::connect(&url).await else {
                return skip_missing_prerequisite("cannot connect to PostgreSQL");
            };
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "CREATE SCHEMA \"{namespace}\""
            )))
            .persistent(false)
            .execute(&admin)
            .await?;
            admin.close().await;
            let sep = if url.contains('?') { '&' } else { '?' };
            (
                format!("{url}{sep}options=-c%20search_path%3D{namespace}"),
                format!("DROP SCHEMA IF EXISTS \"{namespace}\" CASCADE"),
            )
        }
        DatabaseProvider::Mysql => (url, format!("DROP TABLE IF EXISTS `{table}`")),
        DatabaseProvider::Sqlite => (url, String::new()),
    };
    let Ok(pool) = AnyPool::connect(&url).await else {
        return skip_missing_prerequisite(&format!("cannot connect to {provider:?}"));
    };

    let result = async {
        let target = common::parse(&schema(provider, &table, &composite))?;
        let mut conn = pool.acquire().await?;
        for statement in DdlGenerator::new(provider).generate_create_tables(&target)? {
            sqlx::query(sqlx::AssertSqlSafe(statement))
                .persistent(false)
                .execute(&mut *conn)
                .await?;
        }
        drop(conn);

        let inspected = SchemaInspector::new(provider, &url).inspect().await?;
        let key = TableName::new(table.as_str());
        let mut live = LiveSchema {
            composite_types: inspected.composite_types.clone(),
            ..LiveSchema::default()
        };
        live.tables
            .insert(key.clone(), inspected.tables[&key].clone());

        let drift = SchemaDiff::compute(&live, &target, provider);
        assert!(
            drift.is_empty(),
            "{provider:?}: push left a diff: {drift:?}"
        );

        let pulled_source =
            nautilus_migrate::serialize_live_schema(&live, provider, "env(\"DATABASE_URL\")");
        let mut expected = vec![
            "day       Date",
            "starts    Time",
            "seats     SmallInt",
            "ratio     Float4",
        ];
        // MySQL has no zoned timestamp: a `DateTimeTz` is a `DATETIME(6)`
        // holding UTC, which reads back as the `DateTime` it cannot be told from.
        expected.push(if provider == DatabaseProvider::Mysql {
            "startsAt  DateTime   @default(now())"
        } else {
            "startsAt  DateTimeTz @default(now())"
        });
        if provider == DatabaseProvider::Postgres {
            expected.extend([
                "address   Inet",
                "network   Cidr?",
                "uptime    Interval",
                "windows   Interval[]",
                "ratios    Float4[]",
                "days      Date[]",
                "seen      DateTimeTz[]",
            ]);
        }
        let collapse = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
        let pulled_flat = collapse(&pulled_source);
        for line in expected {
            assert!(
                pulled_flat.contains(&collapse(line)),
                "{provider:?}: pull should declare `{line}`:\n{pulled_source}"
            );
        }
        let pulled = common::parse(&pulled_source)?;
        let drift = SchemaDiff::compute(&live, &pulled, provider);
        assert!(
            drift.is_empty(),
            "{provider:?}: the pulled schema differs from the database: {drift:?}\n{pulled_source}"
        );
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;

    if !cleanup.is_empty() {
        let _ = sqlx::query(sqlx::AssertSqlSafe(cleanup))
            .persistent(false)
            .execute(&pool)
            .await;
    }
    pool.close().await;
    result
}

#[tokio::test]
async fn sqlite_push_and_pull_keep_the_new_scalar_types() -> Result<(), Box<dyn std::error::Error>>
{
    let dir = tempfile::tempdir()?;
    let url = format!(
        "sqlite:{}?mode=rwc",
        dir.path()
            .join("scalars.db")
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/")
    );
    round_trip(DatabaseProvider::Sqlite, url).await
}

#[tokio::test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
async fn postgres_push_and_pull_keep_the_new_scalar_types() -> Result<(), Box<dyn std::error::Error>>
{
    let url = std::env::var("NAUTILUS_TEST_POSTGRES_URL")
        .unwrap_or_else(|_| "postgres://nautilus:nautilus@localhost/nautilus_test".to_string());
    round_trip(DatabaseProvider::Postgres, url).await
}

#[tokio::test]
#[ignore = "requires MySQL; set NAUTILUS_TEST_MYSQL_URL"]
async fn mysql_push_and_pull_keep_the_new_scalar_types() -> Result<(), Box<dyn std::error::Error>> {
    let url = std::env::var("NAUTILUS_TEST_MYSQL_URL")
        .unwrap_or_else(|_| "mysql://nautilus:nautilus@localhost:3306/nautilus_test".to_string());
    round_trip(DatabaseProvider::Mysql, url).await
}
