//! `roles` and `@@grant` against a live PostgreSQL database whose default
//! privileges give the roles everything, as Supabase's do: a new table loses
//! them, the inspector reads what the roles hold, revoking and its reversal
//! round-trip, a role outside `roles` keeps its grants, and `db pull` writes
//! the grants back.

mod common;

use nautilus_core::TableName;
use nautilus_migrate::live::LiveSchema;
use nautilus_migrate::{
    ApplyPlan, Change, ChangeRisk, DatabaseProvider, DdlGenerator, DiffApplier, SchemaDiff,
    SchemaInspector, order_changes_for_apply,
};
use nautilus_schema::ir::SchemaIr;
use sqlx::AnyPool;

fn schema(anon: &str, auth: &str, post: &str) -> String {
    format!(
        r#"
datasource db {{
  provider = "postgresql"
  url      = env("DATABASE_URL")
  roles    = [{anon}, {auth}]
}}

model Post {{
  id    Int    @id @default(autoincrement())
  title String
  body  String @map("content")
{post}
  @@map("posts")
}}

model Note {{
  id Int @id @default(autoincrement())
  @@map("notes")
}}
"#
    )
}

fn first(anon: &str, auth: &str) -> String {
    schema(
        anon,
        auth,
        &format!(
            r#"  @@grant([Select], to: [{anon}, {auth}])
  @@grant([Insert, Delete], to: [{auth}])
  @@grant([Update], to: [{auth}], fields: [title, body])"#
        ),
    )
}

fn second(anon: &str, auth: &str) -> String {
    schema(
        anon,
        auth,
        &format!(
            r#"  serial Int @default(autoincrement())
  @@grant([All], to: [{auth}])
  @@grant([Select], to: [{anon}], fields: [title])"#
        ),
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

async fn inspect(url: &str, roles: &[&str]) -> Result<LiveSchema, Box<dyn std::error::Error>> {
    Ok(SchemaInspector::new(DatabaseProvider::Postgres, url)
        .with_roles(roles.iter().map(|role| role.to_string()))
        .inspect()
        .await?)
}

async fn plan_and_apply(
    pool: &AnyPool,
    live: &LiveSchema,
    target: &SchemaIr,
) -> Result<(Vec<Change>, ApplyPlan), Box<dyn std::error::Error>> {
    let changes = order_changes_for_apply(
        &SchemaDiff::compute(live, target, DatabaseProvider::Postgres),
        live,
    );
    let ddl = DdlGenerator::new(DatabaseProvider::Postgres);
    let applier = DiffApplier::new(DatabaseProvider::Postgres, &ddl, target, live);
    let plan = ApplyPlan::from_changes(
        DatabaseProvider::Postgres,
        changes
            .iter()
            .map(|change| applier.plan_for(change))
            .collect::<Result<Vec<_>, _>>()?,
    );
    execute(pool, plan.statements()).await?;
    Ok((changes, plan))
}

/// Whether each `(role, check)` holds, `check` being a privilege function call
/// with `$1` for the role.
async fn holds(pool: &AnyPool, checks: &[(&str, &str)]) -> Result<Vec<bool>, sqlx::Error> {
    let mut answers = Vec::new();
    for (role, check) in checks {
        let sql = format!("SELECT {}", check.replace("$1", &format!("'{role}'")));
        answers.push(
            sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .persistent(false)
                .fetch_one(pool)
                .await?,
        );
    }
    Ok(answers)
}

#[tokio::test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
async fn postgres_privileges_round_trip() -> Result<(), Box<dyn std::error::Error>> {
    sqlx::any::install_default_drivers();
    let url = std::env::var("NAUTILUS_TEST_POSTGRES_URL")
        .unwrap_or_else(|_| "postgres://nautilus:nautilus@localhost/nautilus_test".to_string());
    let id = std::process::id();
    let namespace = format!("nautilus_grant_{id}");
    let anon = format!("nautilus_anon_{id}");
    let auth = format!("nautilus_auth_{id}");
    let other = format!("nautilus_other_{id}");
    let admin = match AnyPool::connect(&url).await {
        Ok(admin) => admin,
        Err(error) if std::env::var_os("NAUTILUS_REQUIRE_E2E").is_some() => {
            return Err(error.into());
        }
        Err(_) => {
            eprintln!("skipping privilege E2E test: cannot connect to PostgreSQL");
            return Ok(());
        }
    };
    let setup = [
        format!("CREATE SCHEMA \"{namespace}\""),
        format!("CREATE ROLE \"{anon}\" NOLOGIN"),
        format!("CREATE ROLE \"{auth}\" NOLOGIN"),
        format!("CREATE ROLE \"{other}\" NOLOGIN"),
        format!(
            "ALTER DEFAULT PRIVILEGES IN SCHEMA \"{namespace}\" GRANT ALL ON TABLES TO \"{anon}\", \"{auth}\""
        ),
        format!(
            "ALTER DEFAULT PRIVILEGES IN SCHEMA \"{namespace}\" GRANT ALL ON SEQUENCES TO \"{anon}\", \"{auth}\""
        ),
    ];
    let set_up = execute(&admin, &setup).await;
    let sep = if url.contains('?') { '&' } else { '?' };
    let url = format!("{url}{sep}options=-c%20search_path%3D{namespace}");

    let result = async {
        set_up?;
        let pool = AnyPool::connect(&url).await?;
        let roles = [anon.as_str(), auth.as_str()];

        let first: SchemaIr = common::parse(&first(&anon, &auth))?;
        let created =
            DdlGenerator::new(DatabaseProvider::Postgres).generate_create_tables(&first)?;
        execute(&pool, &created).await?;
        execute(
            &pool,
            &[format!("GRANT SELECT, UPDATE ON \"notes\" TO \"{other}\"")],
        )
        .await?;

        let live = inspect(&url, &roles).await?;
        let drift = SchemaDiff::compute(&live, &first, DatabaseProvider::Postgres);
        assert!(
            matches!(
                drift.as_slice(),
                [Change::SchemaUsageGranted { schema, roles }]
                    if *schema == namespace && *roles == [anon.clone(), auth.clone()]
            ),
            "only the schema of the new tables is left to open: {drift:?}"
        );
        plan_and_apply(&pool, &live, &first).await?;
        let pushed = inspect(&url, &roles).await?;
        let drift = SchemaDiff::compute(&pushed, &first, DatabaseProvider::Postgres);
        assert!(drift.is_empty(), "a fresh push left a diff: {drift:?}");

        assert_eq!(
            holds(
                &pool,
                &[
                    (&anon, "has_table_privilege($1, 'posts', 'SELECT')"),
                    (&anon, "has_table_privilege($1, 'posts', 'INSERT')"),
                    (&anon, "has_sequence_privilege($1, 'posts_id_seq', 'USAGE')"),
                    (&auth, "has_table_privilege($1, 'posts', 'INSERT')"),
                    (&auth, "has_column_privilege($1, 'posts', 'content', 'UPDATE')"),
                    (&auth, "has_table_privilege($1, 'posts', 'UPDATE')"),
                    (&auth, "has_sequence_privilege($1, 'posts_id_seq', 'USAGE')"),
                    (&auth, "has_sequence_privilege($1, 'posts_id_seq', 'UPDATE')"),
                    (&auth, "has_table_privilege($1, 'notes', 'SELECT')"),
                    (&anon, &format!("has_schema_privilege($1, '{namespace}', 'USAGE')")),
                ],
            )
            .await?,
            [true, false, false, true, true, false, true, false, false, true]
        );

        execute(
            &pool,
            &[format!(
                "GRANT SELECT ON \"posts\" TO \"{anon}\" WITH GRANT OPTION"
            )],
        )
        .await?;
        let before = inspect(&url, &roles).await?;
        let second: SchemaIr = common::parse(&second(&anon, &auth))?;
        let (changes, plan) = plan_and_apply(&pool, &before, &second).await?;
        assert!(
            matches!(changes.first(), Some(Change::AddedColumn { .. })),
            "{changes:?}"
        );
        let privileges = changes
            .iter()
            .find(|change| matches!(change, Change::PrivilegesChanged { .. }))
            .expect("a privilege change");
        assert_eq!(privileges.risk(), ChangeRisk::Destructive);

        let after = inspect(&url, &roles).await?;
        let drift = SchemaDiff::compute(&after, &second, DatabaseProvider::Postgres);
        assert!(drift.is_empty(), "push left a diff: {drift:?}");
        assert_eq!(
            holds(
                &pool,
                &[
                    (&anon, "has_table_privilege($1, 'posts', 'SELECT')"),
                    (&anon, "has_column_privilege($1, 'posts', 'title', 'SELECT')"),
                    (&anon, "has_sequence_privilege($1, 'posts_serial_seq', 'USAGE')"),
                    (&auth, "has_table_privilege($1, 'posts', 'TRUNCATE')"),
                    (&auth, "has_sequence_privilege($1, 'posts_serial_seq', 'USAGE')"),
                    (&other, "has_table_privilege($1, 'notes', 'SELECT')"),
                    (&other, "has_table_privilege($1, 'notes', 'UPDATE')"),
                ],
            )
            .await?,
            [false, true, false, true, true, true, true]
        );

        let pulled_source = nautilus_migrate::serialize_live_schema(
            &after,
            DatabaseProvider::Postgres,
            "env(\"DATABASE_URL\")",
        );
        assert!(
            pulled_source.contains(&format!("  roles    = [{anon}, {auth}]\n")),
            "{pulled_source}"
        );
        assert!(
            pulled_source.contains(&format!(
                "  @@grant([All], to: [{auth}])\n  @@grant([Select], to: [{anon}], fields: [title])\n"
            )),
            "{pulled_source}"
        );
        let pulled = common::parse(&pulled_source)?;
        let drift = SchemaDiff::compute(&after, &pulled, DatabaseProvider::Postgres);
        assert!(
            drift.is_empty(),
            "the pulled schema differs from the database: {drift:?}\n{pulled_source}"
        );

        let down: Vec<String> = plan
            .changes()
            .iter()
            .rev()
            .flat_map(|change| change.reversal().statements().to_vec())
            .collect();
        execute(&pool, &down).await?;
        let restored = inspect(&url, &roles).await?;
        let posts = TableName::new("posts");
        assert_eq!(
            restored.privileges.as_ref().unwrap().tables[&posts],
            before.privileges.as_ref().unwrap().tables[&posts],
            "the down migration gives back what the roles held, grant option included"
        );
        assert_eq!(
            holds(
                &pool,
                &[
                    (&other, "has_table_privilege($1, 'notes', 'SELECT')"),
                    (&other, "has_table_privilege($1, 'notes', 'UPDATE')"),
                ]
            )
            .await?,
            [true, true]
        );

        let error = inspect(&url, &[anon.as_str(), "nautilus_no_such_role"])
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("The datasource's roles list \"nautilus_no_such_role\" that the database does not have"),
            "{error}"
        );
        let owner: String = sqlx::query_scalar("SELECT current_user::text")
            .persistent(false)
            .fetch_one(&pool)
            .await?;
        let error = inspect(&url, &[owner.as_str()])
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(&format!("Role \"{owner}\" owns table")),
            "{error}"
        );

        pool.close().await;
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;

    for cleanup in [
        format!("DROP SCHEMA IF EXISTS \"{namespace}\" CASCADE"),
        format!("DROP OWNED BY \"{anon}\", \"{auth}\", \"{other}\""),
        format!("DROP ROLE IF EXISTS \"{anon}\", \"{auth}\", \"{other}\""),
    ] {
        let _ = execute(&admin, &[cleanup]).await;
    }
    admin.close().await;
    result
}
