use std::error::Error;
use std::time::Duration;

use nautilus_migrate::{DatabaseProvider, Migration, MigrationError, MigrationExecutor};
use sqlx::AnyPool;
use tokio::time::timeout;

async fn check_migration_lock(
    url: &str,
    contender_url: &str,
    provider: DatabaseProvider,
) -> Result<(), Box<dyn Error>> {
    sqlx::any::install_default_drivers();
    let first = MigrationExecutor::new(AnyPool::connect(url).await?, provider);
    let second = MigrationExecutor::new(AnyPool::connect(contender_url).await?, provider);

    let name = format!("migration_lock_{}", std::process::id());
    let migration = Migration::new(
        name.clone(),
        vec![format!("CREATE TABLE {name} (id INTEGER PRIMARY KEY)")],
        vec![format!("DROP TABLE {name}")],
    );
    let mut session = first.lock().await?;
    session.init().await?;

    let contender = second.apply_migration(&migration);
    tokio::pin!(contender);
    assert!(
        timeout(Duration::from_millis(300), &mut contender)
            .await
            .is_err()
    );

    session.apply_migration(&migration).await?;
    drop(session);
    assert!(matches!(
        timeout(Duration::from_secs(5), contender).await?,
        Err(MigrationError::AlreadyApplied(applied)) if applied == name
    ));

    let failing = Migration::new(
        format!("{name}_retry"),
        migration.up_sql.clone(),
        migration.down_sql.clone(),
    );
    assert!(matches!(
        second.apply_migration(&failing).await,
        Err(MigrationError::Database(_))
    ));
    if provider == DatabaseProvider::Mysql {
        let mut session = timeout(Duration::from_secs(5), first.lock()).await??;
        // The original table is still present and none of the retry's SQL
        // took effect. Reconcile the conservative marker before retrying.
        assert!(session.resolve_rolled_back(&failing.name).await?);
    }
    timeout(Duration::from_secs(5), first.rollback_migration(&migration)).await??;
    first.apply_migration(&failing).await?;
    first.rollback_migration(&failing).await?;
    Ok(())
}

#[tokio::test]
async fn sqlite_serializes_two_connections_using_the_same_file() -> Result<(), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("migration lock.db");
    let path = path
        .to_string_lossy()
        .replace('\\', "/")
        .replace(' ', "%20");
    check_migration_lock(
        &format!("sqlite:{path}?mode=rwc"),
        &format!("sqlite:{path}?mode=rw"),
        DatabaseProvider::Sqlite,
    )
    .await
}

#[tokio::test]
#[ignore = "requires PostgreSQL"]
async fn postgres_serializes_two_sessions() -> Result<(), Box<dyn Error>> {
    let url = std::env::var("NAUTILUS_TEST_POSTGRES_URL")?;
    check_migration_lock(&url, &url, DatabaseProvider::Postgres).await
}

#[tokio::test]
#[ignore = "requires MySQL"]
async fn mysql_serializes_two_sessions() -> Result<(), Box<dyn Error>> {
    let url = std::env::var("NAUTILUS_TEST_MYSQL_URL")?;
    check_migration_lock(&url, &url, DatabaseProvider::Mysql).await
}
