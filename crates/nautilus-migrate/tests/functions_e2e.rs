//! Functions and procedures against a live PostgreSQL database: the routines a
//! fresh database gets run and leave no diff, replacing, recreating and
//! dropping them round-trips through the down migration, `EXECUTE` follows the
//! managed roles while another role keeps its grant, `db pull` writes them
//! back and `db reset` drops them.

mod common;

use nautilus_migrate::live::LiveSchema;
use nautilus_migrate::{
    ApplyPlan, Change, ChangeRisk, DatabaseProvider, DdlGenerator, DiffApplier, LiveFunction,
    SchemaDiff, SchemaInspector, order_changes_for_apply,
};
use nautilus_schema::ir::SchemaIr;
use sqlx::AnyPool;

struct Version<'a> {
    manage: bool,
    default_title: &'a str,
    label: &'a str,
    add_post: Option<&'a str>,
}

fn schema(anon: &str, auth: &str, version: &Version) -> String {
    let manage = if version.manage {
        "  manage_functions = true\n"
    } else {
        ""
    };
    let add_post = version.add_post.map_or(String::new(), |executors| {
        format!(
            r#"
#[language(plpgsql)]
#[execute(to: [{executors}])]
procedure add_post(new_title String) {{
  """
  BEGIN
    INSERT INTO posts (title) VALUES (new_title);
  END;
  """
}}
"#
        )
    });
    format!(
        r#"
datasource db {{
  provider = "postgresql"
  url      = env("DATABASE_URL")
  roles    = [{anon}, {auth}]
{manage}}}

enum Mood {{
  Happy
  Sad
}}

model Post {{
  id    Int    @id @default(autoincrement())
  title String @default(dbgenerated("default_title()"))
  mood  Mood   @default(Happy)
  @@map("posts")
}}

#[language(sql)]
#[volatility(Immutable)]
#[execute(to: [{anon}, {auth}])]
function default_title() String {{
  "SELECT '{default_title}'"
}}

#[language(sql)]
#[volatility(Stable)]
#[execute(to: [{auth}])]
function posts_by_mood(wanted Mood, max_rows Int = 10, {label}) Post[] {{
  """
  SELECT * FROM posts
  WHERE mood = wanted
  ORDER BY id
  LIMIT max_rows
  """
}}

#[language(plpgsql)]
#[security(Definer)]
#[search_path("")]
function shout_title() Trigger {{
  """
  BEGIN
    NEW.title := upper(NEW.title);
    RETURN NEW;
  END;
  """
}}
{add_post}"#,
        default_title = version.default_title,
        label = version.label,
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

async fn inspect(
    url: &str,
    roles: &[&str],
    target: &SchemaIr,
) -> Result<LiveSchema, Box<dyn std::error::Error>> {
    Ok(SchemaInspector::new(DatabaseProvider::Postgres, url)
        .with_roles(roles.iter().map(|role| role.to_string()))
        .with_target_functions(target)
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
    let plan = ApplyPlan::for_changes(DatabaseProvider::Postgres, &applier, live, &changes)?;
    execute(pool, plan.statements()).await?;
    Ok((changes, plan))
}

async fn scalar<T>(pool: &AnyPool, sql: &str) -> Result<T, sqlx::Error>
where
    T: for<'r> sqlx::Decode<'r, sqlx::Any> + sqlx::Type<sqlx::Any> + Send + Unpin,
{
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_string()))
        .persistent(false)
        .fetch_one(pool)
        .await
}

fn routine<'a>(live: &'a LiveSchema, name: &str) -> &'a LiveFunction {
    live.functions
        .iter()
        .find(|function| function.name == name)
        .unwrap_or_else(|| panic!("no live routine {name}: {:?}", live.functions))
}

#[tokio::test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
async fn postgres_functions_round_trip() -> Result<(), Box<dyn std::error::Error>> {
    sqlx::any::install_default_drivers();
    let url = std::env::var("NAUTILUS_TEST_POSTGRES_URL")
        .unwrap_or_else(|_| "postgres://nautilus:nautilus@localhost/nautilus_test".to_string());
    let id = std::process::id();
    let namespace = format!("nautilus_fn_{id}");
    let anon = format!("nautilus_fn_anon_{id}");
    let auth = format!("nautilus_fn_auth_{id}");
    let other = format!("nautilus_fn_other_{id}");
    let admin = match AnyPool::connect(&url).await {
        Ok(admin) => admin,
        Err(error) if std::env::var_os("NAUTILUS_REQUIRE_E2E").is_some() => {
            return Err(error.into());
        }
        Err(_) => {
            eprintln!("skipping function E2E test: cannot connect to PostgreSQL");
            return Ok(());
        }
    };
    let setup = [
        format!("CREATE SCHEMA \"{namespace}\""),
        format!("CREATE ROLE \"{anon}\" NOLOGIN"),
        format!("CREATE ROLE \"{auth}\" NOLOGIN"),
        format!("CREATE ROLE \"{other}\" NOLOGIN"),
    ];
    let set_up = execute(&admin, &setup).await;
    let sep = if url.contains('?') { '&' } else { '?' };
    let url = format!("{url}{sep}options=-c%20search_path%3D{namespace}");

    let result = async {
        set_up?;
        let pool = AnyPool::connect(&url).await?;
        let roles = [anon.as_str(), auth.as_str()];
        let can_execute = |role: &str, signature: &str| {
            format!("SELECT has_function_privilege('{role}', '{signature}', 'EXECUTE')")
        };
        let by_mood = "posts_by_mood(mood, integer, text)";

        let first: SchemaIr = common::parse(&schema(
            &anon,
            &auth,
            &Version {
                manage: false,
                default_title: "untitled",
                label: "label String = \"all\"",
                add_post: Some(&format!("{anon}, {auth}")),
            },
        ))?;
        let created =
            DdlGenerator::new(DatabaseProvider::Postgres).generate_create_tables(&first)?;
        execute(&pool, &created).await?;
        let live = inspect(&url, &roles, &first).await?;
        let drift: Vec<Change> = SchemaDiff::compute(&live, &first, DatabaseProvider::Postgres)
            .into_iter()
            .filter(|change| !matches!(change, Change::SchemaUsageGranted { .. }))
            .collect();
        assert!(drift.is_empty(), "a fresh database left a diff: {drift:?}");

        execute(
            &pool,
            &[
                "CALL add_post('first')".to_string(),
                "INSERT INTO posts (mood) VALUES ('Sad')".to_string(),
                "CREATE TRIGGER shout BEFORE INSERT ON posts FOR EACH ROW EXECUTE FUNCTION shout_title()"
                    .to_string(),
                "CALL add_post('second')".to_string(),
                format!("GRANT EXECUTE ON FUNCTION {by_mood} TO \"{other}\""),
            ],
        )
        .await?;
        let titles: String = scalar(
            &pool,
            "SELECT string_agg(title, ',' ORDER BY id) FROM posts",
        )
        .await?;
        assert_eq!(titles, "first,untitled,SECOND");
        let happy: i64 = scalar(&pool, "SELECT count(*) FROM posts_by_mood('Happy')").await?;
        assert_eq!(happy, 2);
        let mut privileges = Vec::new();
        for (role, signature) in [
            (&anon, by_mood),
            (&auth, by_mood),
            (&other, by_mood),
            (&other, "default_title()"),
            (&anon, "add_post(text)"),
        ] {
            privileges.push(scalar::<bool>(&pool, &can_execute(role, signature)).await?);
        }
        assert_eq!(privileges, [false, true, true, false, true]);

        let before = inspect(&url, &roles, &first).await?;
        let second: SchemaIr = common::parse(&schema(
            &anon,
            &auth,
            &Version {
                manage: false,
                default_title: "draft",
                label: "tag String = \"all\"",
                add_post: Some(&auth),
            },
        ))?;
        let before_second = inspect(&url, &roles, &second).await?;
        let (changes, plan) = plan_and_apply(&pool, &before_second, &second).await?;
        let summary: Vec<(String, ChangeRisk)> = changes
            .iter()
            .map(|change| {
                let description = change.describe();
                (
                    format!("{} {}", description.subject, description.annotation),
                    change.risk(),
                )
            })
            .collect();
        assert!(
            matches!(
                changes.as_slice(),
                [
                    Change::FunctionReplaced { recreate: false, .. },
                    Change::FunctionReplaced { recreate: true, .. },
                    Change::FunctionPrivilegesChanged { .. },
                ]
            ),
            "{summary:#?}"
        );
        assert_eq!(changes[2].risk(), ChangeRisk::Destructive);

        let after = inspect(&url, &roles, &second).await?;
        let drift = SchemaDiff::compute(&after, &second, DatabaseProvider::Postgres);
        assert!(drift.is_empty(), "push left a diff: {drift:?}");
        let mut privileges = Vec::new();
        for (role, signature) in [
            (&other, by_mood),
            (&auth, by_mood),
            (&anon, "add_post(text)"),
            (&auth, "add_post(text)"),
        ] {
            privileges.push(scalar::<bool>(&pool, &can_execute(role, signature)).await?);
        }
        assert_eq!(
            privileges,
            [true, true, false, true],
            "the recreate gives back the grant of a role the datasource does not manage"
        );
        execute(&pool, &["INSERT INTO posts (mood) VALUES ('Happy')".to_string()]).await?;
        let latest: String = scalar(&pool, "SELECT title FROM posts ORDER BY id DESC LIMIT 1").await?;
        assert_eq!(latest, "DRAFT");

        let pulled_source = nautilus_migrate::serialize_live_schema(
            &after,
            DatabaseProvider::Postgres,
            "env(\"DATABASE_URL\")",
        );
        assert!(
            pulled_source.contains(&format!(
                "#[language(plpgsql)]\n#[execute(to: [{auth}])]\nprocedure add_post(new_title String) {{"
            )),
            "{pulled_source}"
        );
        assert!(
            pulled_source.contains(
                "function posts_by_mood(wanted Mood, max_rows Int = 10, tag String = dbgenerated(\"'all'::text\")) Posts[] {"
            ),
            "{pulled_source}"
        );
        let pulled = common::parse(&pulled_source)?;
        let probed = inspect(&url, &roles, &pulled).await?;
        let drift = SchemaDiff::compute(&probed, &pulled, DatabaseProvider::Postgres);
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
        let restored = inspect(&url, &roles, &first).await?;
        for name in ["default_title", "posts_by_mood", "add_post", "shout_title"] {
            let (was, is) = (routine(&before, name), routine(&restored, name));
            assert_eq!(
                (&was.args, &was.result, &was.executors, nautilus_migrate::normalize_body(&was.body)),
                (&is.args, &is.result, &is.executors, nautilus_migrate::normalize_body(&is.body)),
                "{name} after the down migration"
            );
        }

        let recreated_source = schema(
            &anon,
            &auth,
            &Version {
                manage: false,
                default_title: "recreated",
                label: "label String = \"all\"",
                add_post: Some(&format!("{anon}, {auth}")),
            },
        )
        .replace("function default_title() String", "function default_title() \"varchar\"");
        let insert_default = "INSERT INTO posts (mood) VALUES ('Happy') RETURNING title";
        for (source, expected) in [
            (recreated_source.clone(), "RECREATED"),
            (
                recreated_source.replace(
                    r#"@default(dbgenerated("default_title()"))"#,
                    r#"@default("fixed")"#,
                ),
                "FIXED",
            ),
        ] {
            let recreated = common::parse(&source)?;
            let live = inspect(&url, &roles, &recreated).await?;
            let (changes, plan) = plan_and_apply(&pool, &live, &recreated).await?;
            assert!(changes.iter().any(|change| matches!(
                change, Change::FunctionReplaced { from, recreate: true, .. }
                    if from.name == "default_title"
            )));
            assert_eq!(scalar::<String>(&pool, insert_default).await?, expected);
            let after = inspect(&url, &roles, &recreated).await?;
            let drift = SchemaDiff::compute(&after, &recreated, DatabaseProvider::Postgres);
            assert!(drift.is_empty(), "recreating the routine left a diff: {drift:?}");

            let migration = plan.into_migration("recreate_default_title".to_string());
            execute(&pool, &migration.down_sql).await?;
            assert_eq!(scalar::<String>(&pool, insert_default).await?, "UNTITLED");
        }

        let managing: SchemaIr = common::parse(&schema(
            &anon,
            &auth,
            &Version {
                manage: true,
                default_title: "untitled",
                label: "label String = \"all\"",
                add_post: None,
            },
        ))?;
        let changes = SchemaDiff::compute(&restored, &managing, DatabaseProvider::Postgres);
        assert!(
            matches!(
                changes.as_slice(),
                [Change::FunctionDropped { function, replaced: false }] if function.name == "add_post"
            ),
            "{changes:?}"
        );
        assert_eq!(changes[0].risk(), ChangeRisk::Destructive);
        plan_and_apply(&pool, &restored, &managing).await?;
        let managed = inspect(&url, &roles, &managing).await?;
        assert!(SchemaDiff::compute(&managed, &managing, DatabaseProvider::Postgres).is_empty());

        execute(
            &pool,
            &[
                "CREATE FUNCTION variadic_sum(VARIADIC n int[]) RETURNS int LANGUAGE sql AS $$SELECT 1$$",
                "CREATE FUNCTION with_out(a int, OUT b int) LANGUAGE sql AS $$SELECT a$$",
                "CREATE FUNCTION tuned() RETURNS int LANGUAGE sql SET work_mem = '64kB' AS $$SELECT 1$$",
                "CREATE FUNCTION atomic_one() RETURNS int LANGUAGE sql BEGIN ATOMIC SELECT 1; END",
            ]
            .map(str::to_string),
        )
        .await?;
        let managed = inspect(&url, &roles, &managing).await?;
        let reasons: Vec<Option<&str>> = ["variadic_sum", "with_out", "tuned", "atomic_one"]
            .into_iter()
            .map(|name| routine(&managed, name).unsupported.as_deref())
            .collect();
        assert_eq!(
            reasons,
            [
                Some("it takes VARIADIC arguments"),
                Some("it has OUT, INOUT or TABLE arguments"),
                Some("it sets work_mem"),
                Some("its body is written in standard SQL (BEGIN ATOMIC or RETURN)"),
            ]
        );

        let reset = DdlGenerator::new(DatabaseProvider::Postgres).generate_drop_live_tables(&managed);
        execute(&pool, &reset).await?;
        let left: i64 = scalar(
            &pool,
            &format!(
                "SELECT count(*) FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
                 WHERE n.nspname = '{namespace}'"
            ),
        )
        .await?;
        assert_eq!(left, 0, "db reset leaves no routine behind");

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
