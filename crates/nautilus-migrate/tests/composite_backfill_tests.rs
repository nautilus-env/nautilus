use nautilus_migrate::{DatabaseProvider, MigrationExecutor, SchemaInspector};
use sqlx::AnyPool;

mod common;

#[tokio::test]
async fn required_composite_fields_need_values_before_automatic_migration() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("customers.db");
    std::fs::File::create(&file).unwrap();
    let url = format!("sqlite:{}", file.to_string_lossy().replace('\\', "/"));
    let target = common::parse(
        r#"
datasource db { provider = "sqlite" url = "sqlite:customers.db" }
type Address { city String zipCode String }
model Customer { id Int @id addresses Address[] @store(json) }
"#,
    )
    .unwrap();

    sqlx::any::install_default_drivers();
    let pool = AnyPool::connect(&url).await.unwrap();
    sqlx::query("CREATE TABLE Customer (id INTEGER PRIMARY KEY, addresses TEXT)")
        .execute(&pool)
        .await
        .unwrap();
    let saved = r#"[null,{"city":"Rome","zipCode":null}]"#;
    sqlx::query("INSERT INTO Customer VALUES (1, ?)")
        .bind(saved)
        .execute(&pool)
        .await
        .unwrap();

    let live = SchemaInspector::new(DatabaseProvider::Sqlite, &url)
        .inspect()
        .await
        .unwrap();
    let executor = MigrationExecutor::new(pool.clone(), DatabaseProvider::Sqlite);
    let mut session = executor.lock().await.unwrap();
    let error = session
        .check_required_composite_fields(&live, &target)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("Customer.addresses"), "{error}");
    let after: String = sqlx::query_scalar("SELECT addresses FROM Customer WHERE id = 1")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(after, saved);

    sqlx::query("UPDATE Customer SET addresses = ? WHERE id = 1")
        .bind(r#"[null,{"city":"Rome","zipCode":"00100"}]"#)
        .execute(&pool)
        .await
        .unwrap();
    session
        .check_required_composite_fields(&live, &target)
        .await
        .unwrap();
}
