use std::fs::{File, OpenOptions, TryLockError};
use std::time::Duration;

use sqlx::{AnyConnection, query_scalar};
use tokio::sync::{Mutex, MutexGuard};
use tokio::time::{sleep, timeout};

use crate::{DatabaseProvider, MigrationError, Result};

const LOCK_TIMEOUT: Duration = Duration::from_secs(10);
const RETRY_INTERVAL: Duration = Duration::from_millis(100);
const POSTGRES_KEY: i64 = i64::from_be_bytes(*b"nautilus");
static SQLITE_MEMORY_LOCK: Mutex<()> = Mutex::const_new(());

pub(crate) enum Lock {
    Session,
    SqliteFile { _file: File },
    SqliteMemory { _guard: MutexGuard<'static, ()> },
}

impl Lock {
    pub(crate) async fn acquire(
        conn: &mut AnyConnection,
        provider: DatabaseProvider,
    ) -> Result<Self> {
        timeout(LOCK_TIMEOUT, async {
            match provider {
                DatabaseProvider::Postgres => loop {
                    if query_scalar::<_, bool>("SELECT pg_try_advisory_lock($1)")
                        .bind(POSTGRES_KEY)
                        .persistent(false)
                        .fetch_one(&mut *conn)
                        .await?
                    {
                        break Ok(Self::Session);
                    }
                    sleep(RETRY_INTERVAL).await;
                },
                DatabaseProvider::Mysql => loop {
                    let acquired: Option<i64> = query_scalar(
                        "SELECT CAST(GET_LOCK(SHA2(CONCAT('nautilus:migrate:', \
                         IF(@@lower_case_table_names = 0, DATABASE(), LOWER(DATABASE()))), 256), 0) AS SIGNED)",
                    )
                    .persistent(false)
                    .fetch_one(&mut *conn)
                    .await?;
                    match acquired {
                        Some(1) => break Ok(Self::Session),
                        Some(0) => sleep(RETRY_INTERVAL).await,
                        _ => break Err(MigrationError::Database(
                            "MySQL could not obtain the migration lock; check that a database is selected"
                                .to_string(),
                        )),
                    }
                },
                DatabaseProvider::Sqlite => Self::sqlite(conn).await,
            }
        })
        .await
        .map_err(|_| {
            MigrationError::Database(format!(
                "Timed out after {}s waiting for the migration lock; retry when the other schema operation finishes",
                LOCK_TIMEOUT.as_secs()
            ))
        })?
    }

    async fn sqlite(conn: &mut AnyConnection) -> Result<Self> {
        let path: String =
            query_scalar("SELECT file FROM pragma_database_list WHERE name = 'main'")
                .fetch_one(conn)
                .await?;
        if path.is_empty() {
            return Ok(Self::SqliteMemory {
                _guard: SQLITE_MEMORY_LOCK.lock().await,
            });
        }

        let mut path = std::fs::canonicalize(path)?.into_os_string();
        path.push("-nautilus.lock");
        // Keep the file in place so existing waiters and new callers lock the same inode.
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self::SqliteFile { _file: file }),
                Err(TryLockError::WouldBlock) => sleep(RETRY_INTERVAL).await,
                Err(TryLockError::Error(e)) => return Err(e.into()),
            }
        }
    }
}
