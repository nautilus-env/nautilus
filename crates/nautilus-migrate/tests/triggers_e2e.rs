//! `@@trigger` against a live PostgreSQL database: the inspector reads the
//! triggers but not the internal ones of foreign keys, PostgreSQL rewrites the
//! declared conditions so that an unchanged schema shows no diff, the triggers
//! fire, `manage_triggers` drops the undeclared ones, a change and its
//! reversal round-trip, a trigger turned off by hand is turned back on, and
//! `db pull` writes the triggers back.

mod common;

use nautilus_core::TableName;
use nautilus_migrate::live::LiveSchema;
use nautilus_migrate::{
    ApplyPlan, Change, ChangeRisk, DatabaseProvider, DdlGenerator, DiffApplier, SchemaDiff,
    SchemaInspector, TriggerMode,
};
use nautilus_schema::ir::SchemaIr;
use sqlx::AnyPool;

fn schema(datasource: &str, triggers: &str) -> String {
    format!(
        r#"
datasource db {{
  provider = "postgresql"
  url      = env("DATABASE_URL")
  {datasource}
}}

model Post {{
  id        Int      @id
  status    String
  updatedAt DateTime @map("updated_at")
  noteId    Int?     @map("note_id")
  note      Note?    @relation(fields: [noteId], references: [id])
  @@map("posts")
{triggers}
}}

model Note {{
  id    Int    @id
  posts Post[]
  @@map("notes")
}}

model Change {{
  id   Int    @id @default(autoincrement())
  what String
  @@map("changes")
}}

#[language(plpgsql)]
function touch_updated_at() Trigger {{
  """
  BEGIN
    NEW.updated_at := now();
    RETURN NEW;
  END;
  """
}}

#[language(plpgsql)]
function log_change() Trigger {{
  """
  BEGIN
    INSERT INTO changes (what) VALUES (TG_ARGV[0]);
    RETURN NULL;
  END;
  """
}}
"#
    )
}

const FIRST: &str = r#"  @@trigger("touch", before: [Insert, Update], execute: touch_updated_at)
  @@trigger("status", after: [Update], of: [status], when: "OLD.status IS DISTINCT FROM NEW.status", execute: log_change, args: ["status"])
  @@trigger("wipe", after: [Truncate], each: Statement, execute: log_change, args: ["truncate"])"#;

const SECOND: &str = r#"  @@trigger("touch", before: [Insert, Update], execute: touch_updated_at, enabled: false)
  @@trigger("status", after: [Update], of: [status], when: "NEW.status = 'published'", execute: log_change, args: ["status"])
  @@trigger("audit", after: [Delete], execute: log_change, args: ["delete"])"#;

async fn execute(pool: &AnyPool, statements: &[String]) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    for statement in statements {
        sqlx::query(sqlx::AssertSqlSafe(statement.clone()))
            .persistent(false)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await
}

async fn run(pool: &AnyPool, statement: &str) -> Result<(), sqlx::Error> {
    execute(pool, &[statement.to_string()]).await
}

async fn changes_logged(pool: &AnyPool) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT what FROM changes ORDER BY id")
        .persistent(false)
        .fetch_all(pool)
        .await
}

async fn inspect(url: &str, target: &SchemaIr) -> Result<LiveSchema, Box<dyn std::error::Error>> {
    Ok(SchemaInspector::new(DatabaseProvider::Postgres, url)
        .with_target_functions(target)
        .with_target_triggers(target)
        .inspect()
        .await?)
}

fn trigger_names(live: &LiveSchema, table: &str) -> Vec<String> {
    live.triggers
        .get(&TableName::new(table))
        .map(|triggers| {
            triggers
                .iter()
                .map(|current| current.trigger.name.clone())
                .collect()
        })
        .unwrap_or_default()
}

fn plan_for(target: &SchemaIr, live: &LiveSchema) -> Result<ApplyPlan, Box<dyn std::error::Error>> {
    let provider = DatabaseProvider::Postgres;
    let changes = SchemaDiff::compute(live, target, provider);
    let ddl = DdlGenerator::new(provider);
    let applier = DiffApplier::new(provider, &ddl, target, live);
    Ok(ApplyPlan::for_changes(provider, &applier, live, &changes)?)
}

#[tokio::test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
async fn postgres_triggers_round_trip() -> Result<(), Box<dyn std::error::Error>> {
    sqlx::any::install_default_drivers();
    let url = std::env::var("NAUTILUS_TEST_POSTGRES_URL")
        .unwrap_or_else(|_| "postgres://nautilus:nautilus@localhost/nautilus_test".to_string());
    let namespace = format!("nautilus_trigger_{}", std::process::id());
    let admin = match AnyPool::connect(&url).await {
        Ok(admin) => admin,
        Err(error) if std::env::var_os("NAUTILUS_REQUIRE_E2E").is_some() => {
            return Err(error.into());
        }
        Err(_) => {
            eprintln!("skipping trigger E2E test: cannot connect to PostgreSQL");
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
        let first: SchemaIr = common::parse(&schema("", FIRST))?;
        let created =
            DdlGenerator::new(DatabaseProvider::Postgres).generate_create_tables(&first)?;
        execute(&pool, &created).await?;
        run(
            &pool,
            r#"CREATE CONSTRAINT TRIGGER "checked" AFTER INSERT ON "posts" DEFERRABLE FOR EACH ROW EXECUTE FUNCTION log_change('checked')"#,
        )
        .await?;
        run(
            &pool,
            r#"CREATE TRIGGER "by hand" AFTER DELETE ON "notes" FOR EACH ROW EXECUTE FUNCTION log_change('note')"#,
        )
        .await?;

        let live = inspect(&url, &first).await?;
        assert_eq!(
            trigger_names(&live, "posts"),
            ["checked", "status", "touch", "wipe"]
        );
        assert_eq!(trigger_names(&live, "notes"), ["by hand"]);
        let drift = SchemaDiff::compute(&live, &first, DatabaseProvider::Postgres);
        assert!(drift.is_empty(), "a fresh push left a diff: {drift:?}");

        let unrewritten = SchemaInspector::new(DatabaseProvider::Postgres, &url)
            .with_target_functions(&first)
            .inspect()
            .await?;
        assert!(
            !SchemaDiff::compute(&unrewritten, &first, DatabaseProvider::Postgres).is_empty(),
            "the declared condition alone should differ from what PostgreSQL stores"
        );

        run(&pool, "INSERT INTO notes (id) VALUES (1)").await?;
        run(
            &pool,
            "INSERT INTO posts (id, status, note_id) VALUES (1, 'draft', 1)",
        )
        .await?;
        let touched: bool =
            sqlx::query_scalar("SELECT updated_at IS NOT NULL FROM posts WHERE id = 1")
                .persistent(false)
                .fetch_one(&pool)
                .await?;
        assert!(touched);
        run(&pool, "UPDATE posts SET status = 'draft'").await?;
        run(&pool, "UPDATE posts SET status = 'published'").await?;
        run(&pool, "TRUNCATE posts").await?;
        assert_eq!(
            changes_logged(&pool).await?,
            ["checked", "status", "truncate"]
        );

        let second: SchemaIr = common::parse(&schema("manage_triggers = true", SECOND))?;
        let live = inspect(&url, &second).await?;
        let plan = plan_for(&second, &live)?;
        let mut described: Vec<String> = plan
            .changes()
            .iter()
            .map(|change| change.change().describe().annotation)
            .collect();
        described.sort();
        assert_eq!(
            described,
            [
                r#"CREATE TRIGGER "audit" (safe)"#,
                r#"DISABLE TRIGGER "touch" (destructive — the trigger stops firing)"#,
                r#"DROP + CREATE TRIGGER "status" (safe)"#,
                r#"DROP TRIGGER "by hand" (destructive — the schema does not declare it and manage_triggers is on)"#,
                r#"DROP TRIGGER "checked" (destructive — the schema does not declare it and manage_triggers is on)"#,
                r#"DROP TRIGGER "wipe" (destructive — the schema does not declare it and manage_triggers is on)"#,
            ]
        );
        assert!(plan.changes().iter().all(|change| {
            !matches!(change.change(), Change::NewTable(_))
                && (change.change().risk() == ChangeRisk::Destructive)
                    == change.change().describe().annotation.contains("destructive")
        }));
        execute(&pool, plan.statements()).await?;

        let after = inspect(&url, &second).await?;
        assert_eq!(
            trigger_names(&after, "posts"),
            ["audit", "status", "touch"]
        );
        assert!(trigger_names(&after, "notes").is_empty());
        let touch = &after.triggers[&TableName::new("posts")][2];
        assert_eq!(touch.mode, TriggerMode::Disabled);
        let drift = SchemaDiff::compute(&after, &second, DatabaseProvider::Postgres);
        assert!(drift.is_empty(), "push left a diff: {drift:?}");

        run(&pool, "COMMENT ON TRIGGER status ON posts IS 'keep this'").await?;
        run(&pool, "INSERT INTO posts (id, status, updated_at) VALUES (2, 'draft', now())").await?;
        let trigger_metadata = async || {
            sqlx::query_as::<_, (i64, String)>(
                "SELECT oid::bigint, obj_description(oid, 'pg_trigger') FROM pg_trigger \
                 WHERE tgrelid = 'posts'::regclass AND tgname = 'status'",
            )
            .persistent(false)
            .fetch_one(&pool)
            .await
        };
        let original_trigger = trigger_metadata().await?;
        let retyped = common::parse(
            &schema("manage_triggers = true", SECOND)
                .replace("status    String", "status    VarChar(20)"),
        )?;
        let live = inspect(&url, &retyped).await?;
        let type_plan = plan_for(&retyped, &live)?;
        assert!(matches!(
            type_plan.changes(),
            [change] if matches!(change.change(), Change::TypeChanged { column, .. } if column == "status")
        ));
        execute(&pool, type_plan.statements()).await?;
        assert_eq!(trigger_metadata().await?, original_trigger);
        let live = inspect(&url, &retyped).await?;
        assert!(SchemaDiff::compute(&live, &retyped, DatabaseProvider::Postgres).is_empty());
        run(&pool, "UPDATE posts SET status = 'published' WHERE id = 2").await?;
        assert_eq!(changes_logged(&pool).await?.last().map(String::as_str), Some("status"));

        let type_down = type_plan.changes()[0].reversal();
        assert!(type_down.is_automatic());
        execute(&pool, type_down.statements()).await?;
        assert_eq!(trigger_metadata().await?, original_trigger);
        let live = inspect(&url, &second).await?;
        assert!(SchemaDiff::compute(&live, &second, DatabaseProvider::Postgres).is_empty());

        let down: Vec<String> = plan
            .changes()
            .iter()
            .rev()
            .flat_map(|change| change.reversal().statements().to_vec())
            .collect();
        execute(&pool, &down).await?;
        let restored = inspect(&url, &first).await?;
        assert_eq!(
            trigger_names(&restored, "posts"),
            ["checked", "status", "touch", "wipe"]
        );
        assert_eq!(trigger_names(&restored, "notes"), ["by hand"]);
        let drift = SchemaDiff::compute(&restored, &first, DatabaseProvider::Postgres);
        assert!(
            drift.is_empty(),
            "the down migration left a diff: {drift:?}"
        );

        run(&pool, r#"ALTER TABLE "posts" DISABLE TRIGGER "touch""#).await?;
        let live = inspect(&url, &first).await?;
        let plan = plan_for(&first, &live)?;
        let described: Vec<String> = plan
            .changes()
            .iter()
            .map(|change| change.change().describe().annotation)
            .collect();
        assert_eq!(described, [r#"ENABLE TRIGGER "touch" (safe)"#]);
        execute(&pool, plan.statements()).await?;
        let live = inspect(&url, &first).await?;
        let drift = SchemaDiff::compute(&live, &first, DatabaseProvider::Postgres);
        assert!(drift.is_empty(), "turning on left a diff: {drift:?}");

        let pulled_source = nautilus_migrate::serialize_live_schema(
            &live,
            DatabaseProvider::Postgres,
            "env(\"DATABASE_URL\")",
        );
        for line in [
            r#"  @@trigger("status", after: [Update], of: [status], when: "old.status IS DISTINCT FROM new.status", execute: log_change, args: ["status"])"#,
            r#"  @@trigger("touch", before: [Insert, Update], execute: touch_updated_at)"#,
            r#"  @@trigger("wipe", after: [Truncate], each: Statement, execute: log_change, args: ["truncate"])"#,
            r#"  // @@trigger("checked") is not written: it is a constraint trigger"#,
            r#"  @@trigger("by hand", after: [Delete], execute: log_change, args: ["note"])"#,
        ] {
            assert!(pulled_source.contains(line), "{line}\n{pulled_source}");
        }
        let pulled = common::parse(&pulled_source)?;
        let live = inspect(&url, &pulled).await?;
        let drift = SchemaDiff::compute(&live, &pulled, DatabaseProvider::Postgres);
        assert!(
            drift.is_empty(),
            "the pulled schema differs from the database: {drift:?}\n{pulled_source}"
        );

        pool.close().await;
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
