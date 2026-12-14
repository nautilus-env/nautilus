//! Real-database check that a name carrying the identifier delimiter survives
//! `db pull`: SQLite introspection quotes it into every `PRAGMA`, and the
//! serializer escapes it back into a schema that reparses.

mod common;

use nautilus_core::TableName;
use nautilus_migrate::{
    DatabaseProvider, DdlGenerator, SchemaDiff, SchemaInspector, serialize_live_schema,
};

const SOURCE: &str = r#"
model Weird {
  id    Int    @id
  label String @map("we\"ird`(, col") @check(label <> 'a)b,c(')

  @@map("we\"ird`table")
}
"#;

#[tokio::test]
async fn a_delimiter_in_a_name_survives_creation_and_introspection() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("roundtrip.db");
    let url = format!(
        "sqlite://{}?mode=rwc",
        path.to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/")
    );

    let pool = sqlx::SqlitePool::connect(&url).await.unwrap();
    let ir = common::parse(SOURCE).unwrap();
    for statement in DdlGenerator::new(DatabaseProvider::Sqlite)
        .generate_create_tables(&ir)
        .unwrap()
    {
        sqlx::query(sqlx::AssertSqlSafe(statement.as_str()))
            .execute(&pool)
            .await
            .unwrap();
    }
    pool.close().await;

    let live = SchemaInspector::new(DatabaseProvider::Sqlite, &url)
        .inspect()
        .await
        .unwrap();

    let table = live
        .tables
        .get(&TableName::new("we\"ird`table"))
        .expect("introspection should find the table under its exact name");
    assert!(
        table
            .columns
            .iter()
            .any(|c| c.name == "we\"ird`(, col" && c.check_expr.is_some()),
        "the quoted column and its CHECK must survive introspection: {:?}",
        table.columns
    );
    assert_eq!(table.primary_key, vec!["id".to_string()]);

    let pulled = serialize_live_schema(&live, DatabaseProvider::Sqlite, &url);
    let reparsed = common::parse(&pulled).expect("pulled schema should reparse");
    assert!(
        reparsed
            .models
            .values()
            .any(|m| m.db_name == "we\"ird`table")
    );
    assert!(SchemaDiff::compute(&live, &reparsed, DatabaseProvider::Sqlite).is_empty());
}

#[tokio::test]
async fn sqlite_resolves_implicit_keys_and_keeps_default_literals() -> Result<(), sqlx::Error> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("relations.db");
    let url = format!(
        "sqlite://{}?mode=rwc",
        path.to_string_lossy().replace('\\', "/")
    );
    let pool = sqlx::SqlitePool::connect(&url).await?;
    sqlx::raw_sql(
        "CREATE TABLE ZChild (
            id INTEGER PRIMARY KEY /* AUTOINCREMENT */,
            label TEXT NOT NULL DEFAULT 'AUTOINCREMENT',
            code TEXT NOT NULL DEFAULT 'nextval',
            owner INTEGER NOT NULL REFERENCES account ON DELETE CASCADE,
            tenant INTEGER NOT NULL,
            FOREIGN KEY (tenant, owner) REFERENCES parent
         );
         CREATE TABLE Account (id INTEGER PRIMARY KEY AUTOINCREMENT);
         CREATE TABLE Parent (
            id INTEGER NOT NULL REFERENCES ACCOUNT(ID),
            tenant INTEGER NOT NULL, PRIMARY KEY (tenant, id)
         );
         INSERT INTO Account DEFAULT VALUES;
         INSERT INTO Parent VALUES (1, 2);
         INSERT INTO ZChild (id, owner, tenant) VALUES (10, 1, 2);",
    )
    .execute(&pool)
    .await?;
    let provider = DatabaseProvider::Sqlite;
    let live = SchemaInspector::new(provider, &url)
        .inspect()
        .await
        .unwrap();
    let pulled = serialize_live_schema(&live, provider, &url);
    assert_eq!(
        pulled.matches("@default(autoincrement())").count(),
        1,
        "{pulled}"
    );
    assert!(pulled.contains(r#"@default("AUTOINCREMENT")"#), "{pulled}");
    assert!(pulled.contains(r#"@default("nextval")"#), "{pulled}");
    let reparsed = common::parse(&pulled).unwrap();
    assert!(
        SchemaDiff::compute(&live, &reparsed, provider).is_empty(),
        "{pulled}"
    );

    let mut tx = pool.begin().await?;
    for sql in DdlGenerator::new(provider).generate_drop_live_tables(&live) {
        sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    assert!(
        SchemaInspector::new(provider, &url)
            .inspect()
            .await
            .unwrap()
            .tables
            .is_empty()
    );
    Ok(())
}

#[tokio::test]
async fn sqlite_catalog_filters_only_literal_internal_prefixes() -> Result<(), sqlx::Error> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("catalog.db");
    let url = format!(
        "sqlite://{}?mode=rwc",
        path.to_string_lossy().replace('\\', "/")
    );
    let pool = sqlx::SqlitePool::connect(&url).await?;
    sqlx::raw_sql(
        "CREATE TABLE AnautilusLog (id INTEGER PRIMARY KEY AUTOINCREMENT);
         CREATE TABLE SQLiteArchive (id INTEGER PRIMARY KEY);
         CREATE TABLE _nautilus_migrations (id INTEGER PRIMARY KEY);
         CREATE VIEW AnautilusProjection AS SELECT id FROM AnautilusLog;
         CREATE VIEW SQLiteProjection AS SELECT id FROM SQLiteArchive;
         CREATE VIEW _nautilus_projection AS SELECT id FROM SQLiteArchive;",
    )
    .execute(&pool)
    .await?;

    let live = SchemaInspector::new(DatabaseProvider::Sqlite, &url)
        .inspect()
        .await
        .unwrap();
    for name in ["AnautilusLog", "SQLiteArchive"] {
        assert!(live.tables.contains_key(&TableName::new(name)), "{name}");
    }
    for name in ["AnautilusProjection", "SQLiteProjection"] {
        assert!(live.views.contains_key(&TableName::new(name)), "{name}");
    }
    assert_eq!(live.tables.len(), 2);
    assert_eq!(live.views.len(), 2);
    assert!(live.has_sqlite_sequence);
    Ok(())
}
