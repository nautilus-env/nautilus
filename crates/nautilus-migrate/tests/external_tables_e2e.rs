//! Foreign keys into an `@@external` table of another schema against a live
//! PostgreSQL database, in single-schema mode: the inspector keeps the schema of
//! the target, so the FK is not mistaken for one into the same-named table of
//! the inspected schema, the next diff is empty, and `db pull` writes the
//! external model back.

mod common;

use nautilus_core::TableName;
use nautilus_migrate::{DatabaseProvider, DdlGenerator, SchemaDiff, SchemaInspector};
use sqlx::AnyPool;

fn schema(outer: &str) -> String {
    format!(
        r#"
datasource db {{
  provider = "postgresql"
  url      = env("DATABASE_URL")
}}

model AuthUser {{
  id Uuid @id
  @@map("users")
  @@schema("{outer}")
  @@external
}}

model User {{
  id Int @id
  @@map("users")
}}

model Profile {{
  id    Uuid     @id
  owner AuthUser @relation(fields: [id], references: [id], onDelete: Cascade)
  @@map("profiles")
}}
"#
    )
}

#[tokio::test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
async fn postgres_foreign_keys_into_another_schema_keep_it()
-> Result<(), Box<dyn std::error::Error>> {
    sqlx::any::install_default_drivers();
    let url = std::env::var("NAUTILUS_TEST_POSTGRES_URL")
        .unwrap_or_else(|_| "postgres://nautilus:nautilus@localhost/nautilus_test".to_string());
    let namespace = format!("nautilus_external_{}", std::process::id());
    let outer = format!("{namespace}_auth");
    let admin = match AnyPool::connect(&url).await {
        Ok(admin) => admin,
        Err(error) if std::env::var_os("NAUTILUS_REQUIRE_E2E").is_some() => {
            return Err(error.into());
        }
        Err(_) => {
            eprintln!("skipping external table E2E test: cannot connect to PostgreSQL");
            return Ok(());
        }
    };
    for statement in [
        format!("CREATE SCHEMA \"{namespace}\""),
        format!("CREATE SCHEMA \"{outer}\""),
        format!("CREATE TABLE \"{outer}\".\"users\" (\"id\" uuid PRIMARY KEY)"),
        format!("CREATE TABLE \"{outer}\".\"sessions\" (\"id\" uuid PRIMARY KEY)"),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(statement))
            .persistent(false)
            .execute(&admin)
            .await?;
    }
    let sep = if url.contains('?') { '&' } else { '?' };
    let url = format!("{url}{sep}options=-c%20search_path%3D{namespace}");

    let result = async {
        let target = common::parse(&schema(&outer))?;
        let pool = AnyPool::connect(&url).await?;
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

        let live = SchemaInspector::new(DatabaseProvider::Postgres, &url)
            .inspect()
            .await?;
        let mut tables: Vec<_> = live.tables.keys().cloned().collect();
        tables.sort();
        assert_eq!(
            tables,
            [TableName::new("profiles"), TableName::new("users")]
        );
        let foreign_keys = &live.tables[&TableName::new("profiles")].foreign_keys;
        assert_eq!(foreign_keys.len(), 1, "{foreign_keys:?}");
        assert_eq!(
            foreign_keys[0].referenced_table,
            TableName::qualified(outer.as_str(), "users")
        );

        let drift = SchemaDiff::compute(&live, &target, DatabaseProvider::Postgres);
        assert!(drift.is_empty(), "push left a diff: {drift:?}");

        let local = common::parse(&format!(
            r#"
datasource db {{
  provider = "postgresql"
  url      = env("DATABASE_URL")
}}
model Profile {{
  id Uuid @id
  @@map("profiles")
  @@external
}}
model Account {{
  id Int @id
  @@map("users")
  @@schema("{namespace}")
  @@external
}}
model Entry {{
  id Int @id
  account Account @relation(fields: [id], references: [id])
  @@map("entries")
}}
"#
        ))?;
        sqlx::query("CREATE TABLE entries (id integer PRIMARY KEY REFERENCES users(id))")
            .execute(&pool)
            .await?;
        pool.close().await;
        let local_live = SchemaInspector::new(DatabaseProvider::Postgres, &url)
            .inspect()
            .await?;
        let drift = SchemaDiff::compute(&local_live, &local, DatabaseProvider::Postgres);
        assert!(
            drift.is_empty(),
            "qualified reference to local table: {drift:?}"
        );
        let inspector = SchemaInspector::new(DatabaseProvider::Postgres, &url);
        let reset = inspector.inspect_for_reset(&local).await?;
        assert_eq!(reset.tables.len(), 1);
        assert!(reset.tables.contains_key(&TableName::new("entries")));
        sqlx::query(sqlx::AssertSqlSafe(format!(
            r#"CREATE TABLE "{outer}".audit (entry INT REFERENCES "{namespace}".entries(id))"#
        )))
        .execute(&admin)
        .await?;
        let error = inspector.inspect_for_reset(&local).await.unwrap_err();
        assert!(error.to_string().contains("audit"), "{error}");

        let pulled_source = nautilus_migrate::serialize_live_schema(
            &live,
            DatabaseProvider::Postgres,
            "env(\"DATABASE_URL\")",
        );
        assert!(
            pulled_source.contains(&format!("  @@schema(\"{outer}\")\n  @@external\n")),
            "{pulled_source}"
        );
        let pulled = common::parse(&pulled_source)?;
        let drift = SchemaDiff::compute(&live, &pulled, DatabaseProvider::Postgres);
        assert!(
            drift.is_empty(),
            "the pulled schema differs from the database: {drift:?}\n{pulled_source}"
        );
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;

    for schema in [&namespace, &outer] {
        let _ = sqlx::query(sqlx::AssertSqlSafe(format!(
            "DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"
        )))
        .persistent(false)
        .execute(&admin)
        .await;
    }
    admin.close().await;
    result
}
