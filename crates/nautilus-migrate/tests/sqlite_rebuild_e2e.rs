mod common;

use nautilus_migrate::{
    ApplyPlan, DatabaseProvider, DdlGenerator, DiffApplier, MigrationExecutor, MigrationFileStore,
    SchemaDiff, SchemaInspector,
};
use sqlx::{AnyPool, SqlitePool};

const SCHEMA: &str = r#"
datasource db { provider = "sqlite" url = "sqlite:example.db" }
model Item {
  id Int @id @default(autoincrement())
  label String @default("after")
  @@map("we\"ird")
}
model Audit { id Int @id }
"#;

#[tokio::test]
async fn sqlite_rebuild_preserves_sequence_triggers_and_dependent_views()
-> Result<(), Box<dyn std::error::Error>> {
    for from_file in [false, true] {
        let project = tempfile::tempdir()?;
        let path = project.path().join("test.db");
        std::fs::File::create(&path)?;
        let url = format!("sqlite:{}", path.to_string_lossy().replace('\\', "/"));
        let database = SqlitePool::connect(&url).await?;
        sqlx::raw_sql(
            r#"
            CREATE TABLE "we""ird" (id INTEGER PRIMARY KEY AUTOINCREMENT, label TEXT NOT NULL DEFAULT 'before');
            CREATE TABLE Audit (id INTEGER PRIMARY KEY);
            CREATE VIEW ItemView AS SELECT id, label FROM "we""ird";
            INSERT INTO "we""ird" (id) VALUES (10), (99);
            DELETE FROM "we""ird" WHERE id = 99;
            "#,
        )
        .execute(&database)
        .await?;

        let provider = DatabaseProvider::Sqlite;
        let schema = common::parse(SCHEMA)?;
        let live = SchemaInspector::new(provider, &url).inspect().await?;
        let changes = SchemaDiff::compute(&live, &schema, provider);
        assert_eq!(changes.len(), 1, "{changes:?}");
        let ddl = DdlGenerator::new(provider);
        let applier = DiffApplier::new(provider, &ddl, &schema, &live);
        let plan = ApplyPlan::for_changes(provider, &applier, &live, &changes)?;
        let store = MigrationFileStore::new(project.path().join("migrations"));
        if from_file {
            store.write_migration("001_rebuild", plan.statements(), &[])?;
        }

        // A trigger installed after generating the file must survive apply too.
        sqlx::query(
            r#"CREATE TRIGGER item_insert AFTER INSERT ON "we""ird"
               BEGIN INSERT INTO Audit VALUES (new.id); END"#,
        )
        .execute(&database)
        .await?;

        sqlx::any::install_default_drivers();
        let executor = MigrationExecutor::new(AnyPool::connect(&url).await?, provider);
        if from_file {
            executor.init().await?;
            executor
                .apply_migration(&store.load_migration("001_rebuild")?)
                .await?;
        } else {
            let outcome = executor.apply_plan(&plan).await?;
            assert!(outcome.succeeded(), "{outcome:?}");
        }

        let id: i64 = sqlx::query_scalar(r#"INSERT INTO "we""ird" DEFAULT VALUES RETURNING id"#)
            .fetch_one(&database)
            .await?;
        assert_eq!(id, 100);
        let audited: Vec<i64> = sqlx::query_scalar("SELECT id FROM Audit")
            .fetch_all(&database)
            .await?;
        assert_eq!(audited, vec![100]);
        let rows: Vec<(i64, String)> = sqlx::query_as("SELECT id, label FROM ItemView ORDER BY id")
            .fetch_all(&database)
            .await?;
        assert_eq!(rows, vec![(10, "before".into()), (100, "after".into())]);
    }
    Ok(())
}
