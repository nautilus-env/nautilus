//! `@@policy` against a live PostgreSQL database: the inspector reads the
//! policies, PostgreSQL rewrites the declared expressions so that an
//! unchanged schema shows no diff, a table without `@@rls` keeps the policies
//! made by hand, a change and its reversal round-trip, and `db pull` writes
//! the policies back.

mod common;

use nautilus_core::TableName;
use nautilus_migrate::live::LiveSchema;
use nautilus_migrate::{
    ApplyPlan, Change, ChangeRisk, DatabaseProvider, DdlGenerator, DiffApplier, SchemaDiff,
    SchemaInspector, order_changes_for_apply,
};
use nautilus_schema::ir::SchemaIr;
use sqlx::AnyPool;

fn schema(role: &str, policies: &str) -> String {
    format!(
        r#"
datasource db {{
  provider = "postgresql"
  url      = env("DATABASE_URL")
}}

model Member {{
  id     Int    @id
  userId String @map("user_id")
  @@map("members")
}}

model Post {{
  id     Int    @id
  userId String @map("user_id")
  status String
  @@map("posts")
  @@rls
  @@policy("owner reads", for: Select, to: [{role}], using: "user_id = current_member()")
  @@policy("member", as: Restrictive, using: "exists (select 1 from members m where m.user_id = posts.user_id)")
{policies}
}}

model Note {{
  id Int @id
  @@map("notes")
}}
"#
    )
}

const FIRST: &str = r#"  @@policy("pick", using: "(select current_member()) = user_id or status = 'featured'", check: "status in ('a', 'b')")
  @@policy("writers", for: Insert, check: "user_id <> ''")"#;

const SECOND: &str = r#"  @@policy("pick", for: Update, using: "(select current_member()) = user_id")
  @@policy("added", for: Delete, using: "status = 'a'")"#;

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

async fn inspect(url: &str, target: &SchemaIr) -> Result<LiveSchema, Box<dyn std::error::Error>> {
    Ok(SchemaInspector::new(DatabaseProvider::Postgres, url)
        .with_target_policies(target)
        .inspect()
        .await?)
}

fn policy_names(live: &LiveSchema, table: &str) -> Vec<String> {
    live.policies
        .get(&TableName::new(table))
        .map(|policies| policies.iter().map(|p| p.name.clone()).collect())
        .unwrap_or_default()
}

#[tokio::test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
async fn postgres_policies_round_trip() -> Result<(), Box<dyn std::error::Error>> {
    sqlx::any::install_default_drivers();
    let url = std::env::var("NAUTILUS_TEST_POSTGRES_URL")
        .unwrap_or_else(|_| "postgres://nautilus:nautilus@localhost/nautilus_test".to_string());
    let namespace = format!("nautilus_policy_{}", std::process::id());
    let admin = match AnyPool::connect(&url).await {
        Ok(admin) => admin,
        Err(error) if std::env::var_os("NAUTILUS_REQUIRE_E2E").is_some() => {
            return Err(error.into());
        }
        Err(_) => {
            eprintln!("skipping policy E2E test: cannot connect to PostgreSQL");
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
        let role: String = sqlx::query_scalar("SELECT current_user::text")
            .persistent(false)
            .fetch_one(&pool)
            .await?;
        execute(
            &pool,
            &[
                "CREATE FUNCTION current_member() RETURNS text LANGUAGE sql STABLE \
               AS $$ SELECT current_setting('app.member', true) $$"
                    .to_string(),
            ],
        )
        .await?;

        let first: SchemaIr = common::parse(&schema(&role, FIRST))?;
        let created =
            DdlGenerator::new(DatabaseProvider::Postgres).generate_create_tables(&first)?;
        execute(&pool, &created).await?;
        execute(
            &pool,
            &[r#"CREATE POLICY "by hand" ON "notes" USING (id > 0)"#.to_string()],
        )
        .await?;

        let live = inspect(&url, &first).await?;
        assert_eq!(
            policy_names(&live, "posts"),
            ["member", "owner reads", "pick", "writers"]
        );
        assert_eq!(policy_names(&live, "notes"), ["by hand"]);
        let drift = SchemaDiff::compute(&live, &first, DatabaseProvider::Postgres);
        assert!(drift.is_empty(), "a fresh push left a diff: {drift:?}");

        let read_only_url = format!("{url}%20-c%20default_transaction_read_only%3Don");
        let read_only = inspect(&read_only_url, &first).await?;
        let drift = SchemaDiff::compute(&read_only, &first, DatabaseProvider::Postgres);
        assert!(
            drift.is_empty(),
            "read-only inspection left a diff: {drift:?}"
        );

        for modified in [
            FIRST.replace("'featured'", "'FEATURED'"),
            FIRST.replace(" or status", " and status"),
            FIRST.replace("('a', 'b')", "('a', 'c')"),
            FIRST.replace("('a', 'b')", "('a', 'b', 'c')"),
            FIRST.replace("status = 'featured'", "status = 'featured'::varchar"),
        ] {
            let changed = common::parse(&schema(&role, &modified))?;
            let live = inspect(&read_only_url, &changed).await?;
            let drift = SchemaDiff::compute(&live, &changed, DatabaseProvider::Postgres);
            assert!(
                matches!(drift.as_slice(), [Change::PolicyChanged { to, .. }] if to.name == "pick"),
                "{modified}: {drift:?}"
            );
        }

        let unrewritten = SchemaInspector::new(DatabaseProvider::Postgres, &url)
            .inspect()
            .await?;
        assert!(
            !SchemaDiff::compute(&unrewritten, &first, DatabaseProvider::Postgres).is_empty(),
            "the declared text alone should differ from what PostgreSQL stores"
        );

        let second: SchemaIr = common::parse(&schema("public", SECOND))?;
        let live = inspect(&url, &second).await?;
        let changes = order_changes_for_apply(
            &SchemaDiff::compute(&live, &second, DatabaseProvider::Postgres),
            &live,
        );
        let described: Vec<String> = changes
            .iter()
            .map(|change| change.describe().annotation)
            .collect();
        assert_eq!(
            described,
            [
                r#"ALTER POLICY "owner reads" (safe)"#,
                r#"DROP + CREATE POLICY "pick" (safe)"#,
                r#"DROP POLICY "writers" (destructive — the roles lose the rows it grants)"#,
                r#"CREATE POLICY "added" (safe)"#,
            ]
        );
        assert_eq!(changes[2].risk(), ChangeRisk::Destructive);
        assert!(
            changes
                .iter()
                .all(|change| !matches!(change, Change::NewTable(_)))
        );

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

        let after = inspect(&url, &second).await?;
        assert_eq!(
            policy_names(&after, "posts"),
            ["added", "member", "owner reads", "pick"]
        );
        assert_eq!(policy_names(&after, "notes"), ["by hand"]);
        let drift = SchemaDiff::compute(&after, &second, DatabaseProvider::Postgres);
        assert!(drift.is_empty(), "push left a diff: {drift:?}");

        let down: Vec<String> = plan
            .changes()
            .iter()
            .rev()
            .flat_map(|change| change.reversal().statements().to_vec())
            .collect();
        execute(&pool, &down).await?;
        let restored = inspect(&url, &first).await?;
        let drift = SchemaDiff::compute(&restored, &first, DatabaseProvider::Postgres);
        assert!(
            drift.is_empty(),
            "the down migration left a diff: {drift:?}"
        );

        let pulled_source = nautilus_migrate::serialize_live_schema(
            &restored,
            DatabaseProvider::Postgres,
            "env(\"DATABASE_URL\")",
        );
        assert!(
            pulled_source.contains("  @@rls(false)\n  @@policy(\"by hand\", using: \"id > 0\")\n"),
            "{pulled_source}"
        );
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
