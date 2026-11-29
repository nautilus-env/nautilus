use std::{error::Error, sync::Arc};

use nautilus_migrate::{
    DatabaseProvider, Migration, MigrationError, MigrationExecutor, MigrationTracker,
};
use sqlx::any::AnyPoolOptions;

async fn check_resolve(url: &str, provider: DatabaseProvider) -> Result<(), Box<dyn Error>> {
    sqlx::any::install_default_drivers();
    let pool = AnyPoolOptions::new()
        .max_connections(1)
        .connect(url)
        .await?;
    let executor = MigrationExecutor::new(pool.clone(), provider);
    let tracker = MigrationTracker::new(Arc::new(pool.clone()), provider);
    let name = format!("migration_resolve_{}", std::process::id());
    let migration = Migration::new(
        name.clone(),
        vec![format!("CREATE TABLE {name} (id INTEGER PRIMARY KEY)")],
        vec![format!("DROP TABLE {name}")],
    );
    executor.init().await?;
    executor.apply_migration(&migration).await?;
    let initial = tracker
        .get_applied_migrations()
        .await?
        .into_iter()
        .find(|record| record.name == name)
        .unwrap();

    let edited = Migration::new(
        name.clone(),
        vec![format!(
            "CREATE TABLE {name} (id INTEGER NOT NULL PRIMARY KEY)"
        )],
        migration.down_sql.clone(),
    );
    assert!(matches!(
        executor.rollback_migration(&edited).await,
        Err(MigrationError::ChecksumMismatch { .. })
    ));
    let mut invalid = edited.clone();
    invalid.up_sql.clear();
    assert!(matches!(
        executor.lock().await?.resolve_applied(&invalid).await,
        Err(MigrationError::InvalidState(_))
    ));
    assert_eq!(
        executor
            .migration_drift(std::slice::from_ref(&edited))
            .await?
            .modified,
        std::slice::from_ref(&name)
    );

    let mut session = executor.lock().await?;
    session.resolve_applied(&edited).await?;
    session.resolve_applied(&edited).await?;
    drop(session);
    let updated = tracker
        .get_applied_migrations()
        .await?
        .into_iter()
        .find(|record| record.name == name)
        .unwrap();
    assert_eq!(updated.checksum, edited.checksum);
    assert_eq!(updated.applied_at, initial.applied_at);
    assert_eq!(updated.execution_time_ms, initial.execution_time_ms);

    let mut session = executor.lock().await?;
    assert!(session.resolve_rolled_back(&name).await?);
    assert!(!session.resolve_rolled_back(&name).await?);
    assert!(!session.is_applied(&name).await?);
    session.resolve_applied(&migration).await?;
    drop(session);
    let baselined = tracker
        .get_applied_migrations()
        .await?
        .into_iter()
        .find(|record| record.name == name)
        .unwrap();
    assert_eq!(baselined.checksum, migration.checksum);
    assert_eq!(baselined.execution_time_ms, 0);
    executor.rollback_migration(&migration).await?;
    Ok(())
}

#[tokio::test]
async fn sqlite_resolves_migrations_without_running_their_sql() -> Result<(), Box<dyn Error>> {
    check_resolve("sqlite::memory:", DatabaseProvider::Sqlite).await
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn postgres_resolves_migrations_without_running_their_sql() -> Result<(), Box<dyn Error>> {
    let url = std::env::var("NAUTILUS_TEST_POSTGRES_URL")?;
    check_resolve(&url, DatabaseProvider::Postgres).await
}

#[tokio::test]
#[ignore = "requires MySQL"]
async fn mysql_resolves_migrations_without_running_their_sql() -> Result<(), Box<dyn Error>> {
    let url = std::env::var("NAUTILUS_TEST_MYSQL_URL")?;
    check_resolve(&url, DatabaseProvider::Mysql).await
}
