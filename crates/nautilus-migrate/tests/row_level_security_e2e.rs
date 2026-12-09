//! `@@rls` against a live PostgreSQL database: new tables get row-level
//! security right after `CREATE TABLE`, the inspector reads both flags, a
//! table without the attribute keeps what was set by hand, weakening is
//! destructive and its reversal restores the setting, and `db pull` writes it
//! back.

mod common;

use nautilus_core::TableName;
use nautilus_migrate::live::LiveSchema;
use nautilus_migrate::{
    ApplyPlan, Change, ChangeRisk, DatabaseProvider, DdlGenerator, DiffApplier, SchemaDiff,
    SchemaInspector, order_changes_for_apply,
};
use nautilus_schema::ir::{RowLevelSecurity, SchemaIr};
use sqlx::AnyPool;

const ON: RowLevelSecurity = RowLevelSecurity {
    enabled: true,
    force: false,
};
const FORCED: RowLevelSecurity = RowLevelSecurity {
    enabled: true,
    force: true,
};

fn schema(posts: &str, docs: &str) -> String {
    format!(
        r#"
datasource db {{
  provider = "postgresql"
  url      = env("DATABASE_URL")
}}

model Post {{
  id Int @id
  {posts}
  @@map("posts")
}}

model Doc {{
  id Int @id
  {docs}
  @@map("docs")
}}

model Note {{
  id Int @id
  @@map("notes")
}}
"#
    )
}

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

async fn inspect(url: &str) -> Result<LiveSchema, Box<dyn std::error::Error>> {
    Ok(SchemaInspector::new(DatabaseProvider::Postgres, url)
        .inspect()
        .await?)
}

fn rls(live: &LiveSchema, table: &str) -> RowLevelSecurity {
    live.row_level_security
        .get(&TableName::new(table))
        .copied()
        .unwrap_or_default()
}

#[tokio::test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
async fn postgres_row_level_security_round_trips() -> Result<(), Box<dyn std::error::Error>> {
    sqlx::any::install_default_drivers();
    let url = std::env::var("NAUTILUS_TEST_POSTGRES_URL")
        .unwrap_or_else(|_| "postgres://nautilus:nautilus@localhost/nautilus_test".to_string());
    let namespace = format!("nautilus_rls_{}", std::process::id());
    let admin = match AnyPool::connect(&url).await {
        Ok(admin) => admin,
        Err(error) if std::env::var_os("NAUTILUS_REQUIRE_E2E").is_some() => {
            return Err(error.into());
        }
        Err(_) => {
            eprintln!("skipping row-level security E2E test: cannot connect to PostgreSQL");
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

        let first: SchemaIr = common::parse(&schema("@@rls(force: true)", "@@rls"))?;
        let created =
            DdlGenerator::new(DatabaseProvider::Postgres).generate_create_tables(&first)?;
        execute(&pool, &created).await?;
        execute(
            &pool,
            &[r#"ALTER TABLE "notes" ENABLE ROW LEVEL SECURITY"#.to_string()],
        )
        .await?;

        let live = inspect(&url).await?;
        assert_eq!(rls(&live, "posts"), FORCED);
        assert_eq!(rls(&live, "docs"), ON);
        assert_eq!(rls(&live, "notes"), ON);
        let drift = SchemaDiff::compute(&live, &first, DatabaseProvider::Postgres);
        assert!(
            drift.is_empty(),
            "the hand-set notes RLS must stay: {drift:?}"
        );

        let second: SchemaIr = common::parse(&schema("@@rls", "@@rls(false)"))?;
        let changes = order_changes_for_apply(
            &SchemaDiff::compute(&live, &second, DatabaseProvider::Postgres),
            &live,
        );
        assert_eq!(changes.len(), 2, "{changes:?}");
        for change in &changes {
            assert!(
                matches!(change, Change::RowLevelSecurityChanged { .. }),
                "{change:?}"
            );
            assert_eq!(change.risk(), ChangeRisk::Destructive, "{change:?}");
        }
        let ddl = DdlGenerator::new(DatabaseProvider::Postgres);
        let applier = DiffApplier::new(DatabaseProvider::Postgres, &ddl, &second, &live);
        let plan = ApplyPlan::from_changes(
            DatabaseProvider::Postgres,
            changes
                .iter()
                .map(|change| applier.plan_for(change))
                .collect::<Result<Vec<_>, _>>()?,
        );
        execute(&pool, plan.statements()).await?;

        let after = inspect(&url).await?;
        assert_eq!(rls(&after, "posts"), ON);
        assert_eq!(rls(&after, "docs"), RowLevelSecurity::default());
        assert_eq!(rls(&after, "notes"), ON);
        let drift = SchemaDiff::compute(&after, &second, DatabaseProvider::Postgres);
        assert!(drift.is_empty(), "push left a diff: {drift:?}");

        let down: Vec<String> = plan
            .changes()
            .iter()
            .rev()
            .flat_map(|change| change.reversal().statements().to_vec())
            .collect();
        execute(&pool, &down).await?;
        let restored = inspect(&url).await?;
        assert_eq!(rls(&restored, "posts"), FORCED);
        assert_eq!(rls(&restored, "docs"), ON);

        let pulled_source = nautilus_migrate::serialize_live_schema(
            &restored,
            DatabaseProvider::Postgres,
            "env(\"DATABASE_URL\")",
        );
        assert!(
            pulled_source.contains("  @@rls(force: true)\n"),
            "{pulled_source}"
        );
        let pulled = common::parse(&pulled_source)?;
        for model in ["posts", "docs", "notes"] {
            let declared = pulled
                .models
                .values()
                .find(|m| m.db_name == model)
                .and_then(|m| m.rls);
            assert_eq!(declared, Some(rls(&restored, model)), "{model}");
        }
        let drift = SchemaDiff::compute(&restored, &pulled, DatabaseProvider::Postgres);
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
