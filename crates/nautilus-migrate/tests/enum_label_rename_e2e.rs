//! An enum variant whose `@map` changes, against live databases: the rows
//! still holding the old label are found, `--rename-enum-label` rewrites them
//! in scalar columns and lists, the next diff is empty, and the down migration
//! restores the old label. Without rows holding it, the change applies with no
//! rename on PostgreSQL too, whose default names a label only the new type has.

mod common;

use nautilus_core::TableName;
use nautilus_migrate::live::LiveSchema;
use nautilus_migrate::{
    ApplyPlan, DatabaseProvider, DdlGenerator, DiffApplier, EnumLabelRename, Migration,
    MigrationExecutor, MigrationSession, RenameDestination, SchemaDiff, SchemaInspector,
    plan_enum_label_renames,
};
use nautilus_schema::ir::SchemaIr;
use sqlx::{AnyPool, Row};

fn postgres_url() -> String {
    std::env::var("NAUTILUS_TEST_POSTGRES_URL")
        .unwrap_or_else(|_| "postgres://nautilus:nautilus@127.0.0.1:5432/nautilus_test".to_string())
}

fn mysql_url() -> String {
    std::env::var("NAUTILUS_TEST_MYSQL_URL")
        .unwrap_or_else(|_| "mysql://nautilus:nautilus@127.0.0.1:3306/nautilus_test".to_string())
}

fn skip_missing_prerequisite(reason: &str) -> Result<(), Box<dyn std::error::Error>> {
    if std::env::var_os("NAUTILUS_REQUIRE_E2E").is_some() {
        return Err(format!("required E2E prerequisite missing: {reason}").into());
    }
    eprintln!("skipping enum label rename E2E test: {reason}");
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

struct Sandbox {
    provider: DatabaseProvider,
    url: String,
    table: String,
    pool: AnyPool,
    executor: MigrationExecutor,
    cleanup: String,
    _dir: Option<tempfile::TempDir>,
}

impl Sandbox {
    async fn open(provider: DatabaseProvider) -> Result<Option<Self>, Box<dyn std::error::Error>> {
        sqlx::any::install_default_drivers();
        let suffix = unique_suffix();
        let table = format!("relabel_{suffix}");
        let mut dir = None;
        let (url, cleanup) = match provider {
            DatabaseProvider::Postgres => {
                let base = postgres_url();
                let namespace = format!("nautilus_relabel_{suffix}");
                let Ok(admin) = AnyPool::connect(&base).await else {
                    skip_missing_prerequisite("cannot connect to PostgreSQL")?;
                    return Ok(None);
                };
                sqlx::query(sqlx::AssertSqlSafe(format!(
                    "CREATE SCHEMA \"{namespace}\""
                )))
                .persistent(false)
                .execute(&admin)
                .await?;
                admin.close().await;
                let sep = if base.contains('?') { '&' } else { '?' };
                (
                    format!("{base}{sep}options=-c%20search_path%3D{namespace}"),
                    format!("DROP SCHEMA IF EXISTS \"{namespace}\" CASCADE"),
                )
            }
            DatabaseProvider::Mysql => (mysql_url(), format!("DROP TABLE IF EXISTS `{table}`")),
            DatabaseProvider::Sqlite => {
                let temp = tempfile::tempdir()?;
                let path = temp.path().join("relabel.db");
                dir = Some(temp);
                (
                    format!(
                        "sqlite:{}?mode=rwc",
                        path.display().to_string().replace('\\', "/")
                    ),
                    String::new(),
                )
            }
        };
        let Ok(pool) = AnyPool::connect(&url).await else {
            skip_missing_prerequisite(&format!("cannot connect to {provider:?}"))?;
            return Ok(None);
        };
        let executor = MigrationExecutor::new(pool.clone(), provider);
        Ok(Some(Self {
            provider,
            url,
            table,
            pool,
            executor,
            cleanup,
            _dir: dir,
        }))
    }

    fn schema(&self, label: &str) -> SchemaIr {
        let (provider, tags) = match self.provider {
            DatabaseProvider::Postgres => ("postgresql", "Status[]"),
            DatabaseProvider::Mysql => ("mysql", "Status[] @store(json)"),
            DatabaseProvider::Sqlite => ("sqlite", "Status[] @store(json)"),
        };
        common::parse(&format!(
            r#"datasource db {{
  provider = "{provider}"
  url      = env("DATABASE_URL")
}}

enum Status {{
  ACTIVE @map("{label}")
  DONE
}}

model T {{
  id   Int    @id
  s    Status @default(ACTIVE)
  tags {tags}
  @@map("{table}")
}}
"#,
            table = self.table
        ))
        .expect("schema")
    }

    /// The live schema reduced to the sandbox table, so tables of other tests
    /// sharing a MySQL database do not show up as drops.
    async fn inspect(&self) -> Result<LiveSchema, Box<dyn std::error::Error>> {
        let inspected = SchemaInspector::new(self.provider, &self.url)
            .inspect()
            .await?;
        let key = TableName::new(self.table.as_str());
        let mut live = LiveSchema {
            enums: inspected.enums.clone(),
            ..LiveSchema::default()
        };
        if let Some(table) = inspected.tables.get(&key) {
            live.tables.insert(key, table.clone());
        }
        Ok(live)
    }

    async fn push(
        &self,
        session: &mut MigrationSession<'_>,
        target: &SchemaIr,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let live = self.inspect().await?;
        let changes = SchemaDiff::compute(&live, target, self.provider);
        let ddl = DdlGenerator::new(self.provider);
        let applier = DiffApplier::new(self.provider, &ddl, target, &live);
        let plan = ApplyPlan::for_changes(self.provider, &applier, &live, &changes)?;
        let outcome = session.apply_plan(&plan).await;
        if let Some(failure) = outcome.failure {
            return Err(format!("{}: {}", failure.statement, failure.message).into());
        }
        Ok(())
    }

    async fn execute(&self, sql: &str) -> Result<(), sqlx::Error> {
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .persistent(false)
            .execute(&self.pool)
            .await
            .map(|_| ())
    }

    fn insert_rows(&self, rows: &[(i32, &str, Option<&[&str]>)]) -> String {
        let quote = |name: &str| self.provider.quote_identifier(name);
        let enum_type = quote(&self.schema("active").enums["Status"].db_name);
        let values = rows
            .iter()
            .map(|(id, s, tags)| {
                let tags = match (self.provider, tags) {
                    (_, None) => "NULL".to_owned(),
                    (DatabaseProvider::Postgres, Some(tags)) => format!(
                        "ARRAY[{}]::{enum_type}[]",
                        tags.iter()
                            .map(|t| format!("'{t}'"))
                            .collect::<Vec<_>>()
                            .join(",")
                    ),
                    (_, Some(tags)) => format!(
                        "'[{}]'",
                        tags.iter()
                            .map(|t| format!("\"{t}\""))
                            .collect::<Vec<_>>()
                            .join(",")
                    ),
                };
                format!("({id}, '{s}', {tags})")
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "INSERT INTO {} ({}, {}, {}) VALUES {values}",
            quote(&self.table),
            quote("id"),
            quote("s"),
            quote("tags")
        )
    }

    /// `(id, s, tags)` with the list as its labels.
    async fn rows(&self) -> Result<Vec<(i32, String, Option<Vec<String>>)>, sqlx::Error> {
        let text = if self.provider == DatabaseProvider::Mysql {
            "CHAR"
        } else {
            "TEXT"
        };
        let quote = |name: &str| self.provider.quote_identifier(name);
        let sql = format!(
            "SELECT {id}, CAST({s} AS {text}) AS s, CAST({tags} AS {text}) AS tags FROM {table} ORDER BY {id}",
            id = quote("id"),
            s = quote("s"),
            tags = quote("tags"),
            table = quote(&self.table),
        );
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
            .persistent(false)
            .fetch_all(&self.pool)
            .await?;
        rows.iter()
            .map(|row| {
                let tags: Option<String> = row.try_get("tags")?;
                Ok((
                    row.try_get::<i32, _>(0)?,
                    row.try_get("s")?,
                    tags.map(|text| {
                        text.trim_matches(['[', ']', '{', '}'])
                            .split(',')
                            .map(|label| label.trim().trim_matches('"').to_owned())
                            .filter(|label| !label.is_empty())
                            .collect()
                    }),
                ))
            })
            .collect()
    }

    async fn close(self) {
        if !self.cleanup.is_empty() {
            let _ = self.execute(&self.cleanup).await;
        }
        self.pool.close().await;
    }
}

fn labels(list: &[&str]) -> Option<Vec<String>> {
    Some(list.iter().map(|l| (*l).to_owned()).collect())
}

async fn rename_round_trip(provider: DatabaseProvider) -> Result<(), Box<dyn std::error::Error>> {
    let Some(sandbox) = Sandbox::open(provider).await? else {
        return Ok(());
    };
    let result = async {
        let before = sandbox.schema("active");
        let after = sandbox.schema("is_active");
        let mut session = sandbox.executor.lock().await?;
        session.init().await?;
        sandbox.push(&mut session, &before).await?;
        sandbox
            .execute(&sandbox.insert_rows(&[
                (1, "active", Some(&["active", "DONE"])),
                (2, "DONE", None),
                (3, "active", Some(&[])),
            ]))
            .await?;

        let live = sandbox.inspect().await?;
        let stray = session.stray_enum_labels(&live, &after).await?;
        let found: Vec<(&str, &[String])> = stray
            .iter()
            .map(|s| (s.column.as_str(), s.labels.as_slice()))
            .collect();
        assert_eq!(
            found,
            [
                ("s", &["active".to_owned()][..]),
                ("tags", &["active".to_owned()][..])
            ],
            "{provider:?}"
        );
        let new_labels: Vec<&[String]> = stray.iter().map(|s| s.new_labels.as_slice()).collect();
        let renamed = ["is_active".to_owned()];
        let expected: [&[String]; 2] = match provider {
            DatabaseProvider::Postgres => [&renamed, &renamed],
            DatabaseProvider::Mysql => [&renamed, &[]],
            DatabaseProvider::Sqlite => [&[], &[]],
        };
        assert_eq!(new_labels, expected, "{provider:?}");

        let renames: [EnumLabelRename; 1] = ["Status.active=is_active".parse()?];
        let plan = plan_enum_label_renames(
            &live,
            &after,
            provider,
            &renames,
            &stray,
            RenameDestination::InspectedDatabase,
        );
        let mut changes = plan.changes;
        changes.extend(SchemaDiff::compute(&plan.live, &after, provider));
        let migration = Migration::from_diff(
            format!("relabel_{}", sandbox.table),
            &changes,
            &after,
            &plan.live,
            provider,
        )?;
        session.apply_migration(&migration).await?;

        sandbox
            .execute(&format!(
                "INSERT INTO {} ({}) VALUES (4)",
                provider.quote_identifier(&sandbox.table),
                provider.quote_identifier("id")
            ))
            .await?;
        assert_eq!(
            sandbox.rows().await?,
            [
                (1, "is_active".to_owned(), labels(&["is_active", "DONE"])),
                (2, "DONE".to_owned(), None),
                (3, "is_active".to_owned(), labels(&[])),
                (4, "is_active".to_owned(), None),
            ],
            "{provider:?}"
        );

        let live = sandbox.inspect().await?;
        assert!(session.stray_enum_labels(&live, &after).await?.is_empty());
        let again = plan_enum_label_renames(
            &live,
            &after,
            provider,
            &renames,
            &[],
            RenameDestination::InspectedDatabase,
        );
        assert!(
            again.changes.is_empty(),
            "{provider:?}: {:?}",
            again.changes
        );
        let drift = SchemaDiff::compute(&live, &after, provider);
        assert!(drift.is_empty(), "{provider:?}: {drift:?}");

        // SQLite rebuilds the table to change a default and cannot undo that.
        if provider != DatabaseProvider::Sqlite {
            session.rollback_migration(&migration).await?;
            let rows = sandbox.rows().await?;
            assert_eq!(
                rows[0],
                (1, "active".to_owned(), labels(&["active", "DONE"]))
            );
            assert_eq!(rows[2], (3, "active".to_owned(), labels(&[])));
            assert!(
                SchemaDiff::compute(&sandbox.inspect().await?, &before, provider).is_empty(),
                "{provider:?}"
            );
        }
        Ok::<_, Box<dyn std::error::Error>>(())
    }
    .await;
    sandbox.close().await;
    result
}

#[tokio::test]
async fn sqlite_renames_a_stored_enum_label() -> Result<(), Box<dyn std::error::Error>> {
    rename_round_trip(DatabaseProvider::Sqlite).await
}

#[tokio::test]
#[ignore = "requires a running PostgreSQL instance (run `docker compose up -d` first)"]
async fn postgres_renames_a_stored_enum_label() -> Result<(), Box<dyn std::error::Error>> {
    rename_round_trip(DatabaseProvider::Postgres).await
}

#[tokio::test]
#[ignore = "requires a running MySQL instance (run `docker compose up -d` first)"]
async fn mysql_renames_a_stored_enum_label() -> Result<(), Box<dyn std::error::Error>> {
    rename_round_trip(DatabaseProvider::Mysql).await
}

#[tokio::test]
#[ignore = "requires a running PostgreSQL instance (run `docker compose up -d` first)"]
async fn postgres_moves_an_unused_label_and_the_default_naming_it()
-> Result<(), Box<dyn std::error::Error>> {
    let Some(sandbox) = Sandbox::open(DatabaseProvider::Postgres).await? else {
        return Ok(());
    };
    let result = async {
        let mut session = sandbox.executor.lock().await?;
        sandbox
            .push(&mut session, &sandbox.schema("active"))
            .await?;
        sandbox
            .execute(&sandbox.insert_rows(&[(1, "DONE", Some(&["DONE"]))]))
            .await?;

        let after = sandbox.schema("is_active");
        assert!(
            session
                .stray_enum_labels(&sandbox.inspect().await?, &after)
                .await?
                .is_empty()
        );
        sandbox.push(&mut session, &after).await?;
        sandbox
            .execute(&format!(
                "INSERT INTO \"{}\" (id) VALUES (2)",
                sandbox.table
            ))
            .await?;
        assert_eq!(
            sandbox.rows().await?,
            [
                (1, "DONE".to_owned(), labels(&["DONE"])),
                (2, "is_active".to_owned(), None),
            ]
        );
        let drift = SchemaDiff::compute(
            &sandbox.inspect().await?,
            &after,
            DatabaseProvider::Postgres,
        );
        assert!(drift.is_empty(), "{drift:?}");
        Ok::<_, Box<dyn std::error::Error>>(())
    }
    .await;
    sandbox.close().await;
    result
}
