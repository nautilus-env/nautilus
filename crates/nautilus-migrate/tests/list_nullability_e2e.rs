//! Lists against a live PostgreSQL database: `db push` makes only `[]!` lists
//! NOT NULL, the next diff is empty, and `db pull` spells them back as `[]!`.

mod common;

use nautilus_core::TableName;
use nautilus_migrate::live::LiveSchema;
use nautilus_migrate::{DatabaseProvider, DdlGenerator, SchemaDiff, SchemaInspector};
use sqlx::AnyPool;

const SCHEMA: &str = r#"
enum Kind {
  A
  B
}

model Item {
  id     Int      @id
  tags   String[]
  maybe  String[]?
  labels String[]!
  scores Int[]!   @default([])
  kinds  Kind[]!
  @@map("items")
}
"#;

#[tokio::test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
async fn postgres_push_and_pull_keep_not_null_lists() -> Result<(), Box<dyn std::error::Error>> {
    sqlx::any::install_default_drivers();
    let url = std::env::var("NAUTILUS_TEST_POSTGRES_URL")
        .unwrap_or_else(|_| "postgres://nautilus:nautilus@localhost/nautilus_test".to_string());
    let namespace = format!("nautilus_lists_{}", std::process::id());
    let admin = match AnyPool::connect(&url).await {
        Ok(admin) => admin,
        Err(error) if std::env::var_os("NAUTILUS_REQUIRE_E2E").is_some() => {
            return Err(error.into());
        }
        Err(_) => {
            eprintln!("skipping list nullability E2E test: cannot connect to PostgreSQL");
            return Ok(());
        }
    };
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE SCHEMA \"{namespace}\""
    )))
    .persistent(false)
    .execute(&admin)
    .await?;
    let sep = if url.contains('?') { '&' } else { '?' };
    let url = format!("{url}{sep}options=-c%20search_path%3D{namespace}");

    let result = async {
        let pool = AnyPool::connect(&url).await?;
        let target = common::parse(SCHEMA)?;
        let mut conn = pool.acquire().await?;
        for statement in
            DdlGenerator::new(DatabaseProvider::Postgres).generate_create_tables(&target)?
        {
            sqlx::query(sqlx::AssertSqlSafe(statement))
                .persistent(false)
                .execute(&mut *conn)
                .await?;
        }
        drop(conn);
        pool.close().await;

        let inspected = SchemaInspector::new(DatabaseProvider::Postgres, &url)
            .inspect()
            .await?;
        let key = TableName::new("items");
        let table = &inspected.tables[&key];
        let nullable: Vec<_> = table
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.nullable))
            .collect();
        assert_eq!(
            nullable,
            [
                ("id", false),
                ("tags", true),
                ("maybe", true),
                ("labels", false),
                ("scores", false),
                ("kinds", false),
            ]
        );

        let mut live = LiveSchema {
            enums: inspected.enums.clone(),
            ..LiveSchema::default()
        };
        live.tables.insert(key, table.clone());
        let drift = SchemaDiff::compute(&live, &target, DatabaseProvider::Postgres);
        assert!(drift.is_empty(), "push left a diff: {drift:?}");

        let pulled_source = nautilus_migrate::serialize_live_schema(
            &live,
            DatabaseProvider::Postgres,
            "env(\"DATABASE_URL\")",
        );
        for (field, declared) in [
            ("tags", "String[]"),
            ("maybe", "String[]"),
            ("labels", "String[]!"),
            ("scores", "Int[]!"),
            ("kinds", "Kind[]!"),
        ] {
            let pulled_type = pulled_source
                .lines()
                .map(|line| line.split_whitespace().collect::<Vec<_>>())
                .find(|words| words.first() == Some(&field))
                .and_then(|words| words.get(1).copied());
            assert_eq!(
                pulled_type,
                Some(declared),
                "pull should declare `{field} {declared}`:\n{pulled_source}"
            );
        }
        let pulled = common::parse(&pulled_source)?;
        let drift = SchemaDiff::compute(&live, &pulled, DatabaseProvider::Postgres);
        assert!(
            drift.is_empty(),
            "the pulled schema differs from the database: {drift:?}\n{pulled_source}"
        );
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;

    let _ = sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP SCHEMA IF EXISTS \"{namespace}\" CASCADE"
    )))
    .persistent(false)
    .execute(&admin)
    .await;
    admin.close().await;
    result
}
