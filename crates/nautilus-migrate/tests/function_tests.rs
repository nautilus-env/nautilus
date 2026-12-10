//! `function` and `procedure` blocks: the diff that compares them with the
//! live routines, the statements that create, replace and drop them, the
//! order of the plan, its reversal, `db reset` and what `db pull` writes.

mod common;

use nautilus_core::TableName;
use nautilus_migrate::live::{LiveColumn, LiveSchema, LiveTable};
use nautilus_migrate::{
    ApplyPlan, Change, ChangeRisk, DatabaseProvider, DdlGenerator, DiffApplier, LiveFunction,
    LiveFunctionArg, LivePrivileges, ProbedSignature, SchemaDiff, order_changes_for_apply,
    serialize_live_schema,
};
use nautilus_schema::ir::{RoutineKind, SchemaIr, Security, Volatility};

const DATASOURCE: &str = r#"datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
  roles    = [anon, authenticated]
}

model Post {
  id     Int    @id @default(autoincrement())
  title  String
  @@map("posts")
}
"#;

const POST_COUNT: &str = r#"
#[language(sql)]
#[volatility(Stable)]
#[execute(to: [authenticated])]
function post_count(min_id Int = 0) Int {
  """
  SELECT count(*)::int FROM posts WHERE id >= min_id
  """
}
"#;

fn schema(routines: &str) -> SchemaIr {
    common::parse(&format!("{DATASOURCE}{routines}")).unwrap()
}

fn arg(name: &str, ty: &str, default: Option<&str>) -> LiveFunctionArg {
    LiveFunctionArg {
        name: name.to_string(),
        ty: ty.to_string(),
        default: default.map(str::to_string),
    }
}

/// `post_count` as PostgreSQL holds it after `POST_COUNT` was pushed.
fn live_post_count() -> LiveFunction {
    LiveFunction {
        kind: RoutineKind::Function,
        schema: None,
        name: "post_count".to_string(),
        identity_arguments: "min_id integer".to_string(),
        args: vec![arg("min_id", "integer", Some("0"))],
        result: Some("integer".to_string()),
        language: "sql".to_string(),
        volatility: Volatility::Stable,
        security: Security::Invoker,
        strict: false,
        search_path: None,
        body: "\nSELECT count(*)::int FROM posts WHERE id >= min_id\n".to_string(),
        definition: "CREATE OR REPLACE FUNCTION public.post_count(min_id integer DEFAULT 0)\n \
                     RETURNS integer\n LANGUAGE sql\n STABLE\nAS $function$\nSELECT count(*)::int \
                     FROM posts WHERE id >= min_id\n$function$\n"
            .to_string(),
        executors: vec!["authenticated".to_string()],
        unsupported: None,
    }
}

fn posts_table() -> LiveTable {
    let column = |name: &str, col_type: &str| LiveColumn {
        name: name.to_string(),
        col_type: col_type.to_string(),
        nullable: false,
        default_value: None,
        generated_expr: None,
        computed_kind: None,
        check_expr: None,
        auto_increment: false,
        self_updating: false,
    };
    let mut id = column("id", "integer");
    id.default_value = Some("nextval('posts_id_seq')".to_string());
    LiveTable {
        name: TableName::new("posts"),
        columns: vec![id, column("title", "text")],
        primary_key: vec!["id".to_string()],
        indexes: vec![],
        check_constraints: vec![],
        foreign_keys: vec![],
    }
}

fn live_with(functions: Vec<LiveFunction>) -> LiveSchema {
    let mut live = common::make_live_schema(vec![posts_table()]);
    live.functions = functions;
    live
}

fn routine_changes(live: &LiveSchema, target: &SchemaIr) -> Vec<Change> {
    SchemaDiff::compute(live, target, DatabaseProvider::Postgres)
        .into_iter()
        .filter(|change| {
            matches!(
                change,
                Change::FunctionCreated { .. }
                    | Change::FunctionReplaced { .. }
                    | Change::FunctionDropped { .. }
                    | Change::FunctionPrivilegesChanged { .. }
            )
        })
        .collect()
}

fn only_change(live: &LiveSchema, target: &SchemaIr) -> Change {
    let changes = routine_changes(live, target);
    assert_eq!(changes.len(), 1, "{changes:?}");
    changes.into_iter().next().unwrap()
}

fn sql(target: &SchemaIr, live: &LiveSchema, change: &Change) -> Vec<String> {
    let ddl = DdlGenerator::new(DatabaseProvider::Postgres);
    DiffApplier::new(DatabaseProvider::Postgres, &ddl, target, live)
        .sql_for(change)
        .unwrap()
}

fn reversal(target: &SchemaIr, live: &LiveSchema, change: &Change) -> Vec<String> {
    let ddl = DdlGenerator::new(DatabaseProvider::Postgres);
    let applier = DiffApplier::new(DatabaseProvider::Postgres, &ddl, target, live);
    let plan = ApplyPlan::from_changes(
        DatabaseProvider::Postgres,
        vec![applier.plan_for(change).unwrap()],
    );
    let reversal = plan.changes()[0].reversal();
    assert!(reversal.is_automatic());
    reversal.statements().to_vec()
}

const CREATE_POST_COUNT: &str = "CREATE FUNCTION \"post_count\"(\"min_id\" integer DEFAULT 0) \
                                 RETURNS integer\n LANGUAGE sql\n STABLE\nAS $nautilus$\nSELECT \
                                 count(*)::int FROM posts WHERE id >= min_id\n$nautilus$";

#[test]
fn a_new_function_is_created_without_public_execute() {
    let target = schema(POST_COUNT);
    let live = live_with(vec![]);
    let change = only_change(&live, &target);
    assert_eq!(change.risk(), ChangeRisk::Safe);
    assert_eq!(
        sql(&target, &live, &change),
        [
            CREATE_POST_COUNT,
            r#"REVOKE ALL ON FUNCTION "post_count"(integer) FROM "anon", "authenticated", PUBLIC"#,
            r#"GRANT EXECUTE ON FUNCTION "post_count"(integer) TO "authenticated""#,
        ]
    );
    assert_eq!(
        change.describe().annotation,
        "CREATE FUNCTION (safe)",
        "{:?}",
        change.describe()
    );
    assert_eq!(
        reversal(&target, &live, &change),
        [r#"DROP FUNCTION "post_count"(integer)"#]
    );
}

#[test]
fn a_matching_function_changes_nothing() {
    let target = schema(POST_COUNT);
    let live = live_with(vec![live_post_count()]);
    assert!(routine_changes(&live, &target).is_empty());

    let mut indented = live_post_count();
    indented.body =
        "\r\n    SELECT count(*)::int FROM posts WHERE id >= min_id  \r\n  ".to_string();
    assert!(
        routine_changes(&live_with(vec![indented]), &target).is_empty(),
        "the layout of a body does not count"
    );
}

#[test]
fn the_probed_signature_is_compared() {
    let target = schema(&POST_COUNT.replace("Int = 0", "String = \"all\""));
    let mut live = live_post_count();
    live.identity_arguments = "min_id text".to_string();
    live.args = vec![arg("min_id", "text", Some("'all'::text"))];
    let mut live = live_with(vec![live]);
    assert!(
        matches!(
            only_change(&live, &target),
            Change::FunctionReplaced {
                recreate: false,
                ..
            }
        ),
        "without a probe the default is compared as declared"
    );

    let key = "CREATE FUNCTION \"post_count\"(\"min_id\" text DEFAULT 'all') RETURNS integer";
    live.function_signatures.insert(
        key.to_string(),
        ProbedSignature {
            args: vec![arg("min_id", "text", Some("'all'::text"))],
            result: Some("integer".to_string()),
        },
    );
    assert!(routine_changes(&live, &target).is_empty());
}

#[test]
fn a_new_body_replaces_the_function_in_place() {
    let target = schema(&POST_COUNT.replace("id >= min_id", "id > min_id"));
    let live = live_with(vec![live_post_count()]);
    let change = only_change(&live, &target);
    assert!(matches!(
        change,
        Change::FunctionReplaced {
            recreate: false,
            ..
        }
    ));
    assert_eq!(change.risk(), ChangeRisk::Safe);
    assert_eq!(
        sql(&target, &live, &change),
        [CREATE_POST_COUNT
            .replace("CREATE FUNCTION", "CREATE OR REPLACE FUNCTION")
            .replace("id >= min_id", "id > min_id")]
    );
    assert_eq!(
        reversal(&target, &live, &change),
        [live_post_count().definition.trim_end()]
    );

    for (from, to) in [
        ("#[volatility(Stable)]", "#[volatility(Immutable)]"),
        ("#[language(sql)]", "#[language(sql)]\n#[strict]"),
        ("#[language(sql)]", "#[language(sql)]\n#[security(Definer)]"),
        ("#[language(sql)]", "#[language(sql)]\n#[search_path(\"\")]"),
        ("Int = 0", "Int = 1"),
    ] {
        let target = schema(&POST_COUNT.replace(from, to));
        assert!(
            matches!(
                only_change(&live, &target),
                Change::FunctionReplaced {
                    recreate: false,
                    ..
                }
            ),
            "{to}"
        );
    }
}

#[test]
fn what_replace_cannot_change_drops_and_creates_again() {
    let mut live_function = live_post_count();
    live_function.executors = vec!["authenticated".to_string(), "reporting".to_string()];
    let live = live_with(vec![live_function.clone()]);

    let target = schema(&POST_COUNT.replace(") Int {", ") BigInt {"));
    let change = only_change(&live, &target);
    assert!(matches!(
        change,
        Change::FunctionReplaced { recreate: true, .. }
    ));
    assert!(
        change
            .describe()
            .annotation
            .starts_with("DROP + CREATE FUNCTION (safe"),
        "{:?}",
        change.describe()
    );
    let create = CREATE_POST_COUNT.replace("RETURNS integer", "RETURNS bigint");
    assert_eq!(
        sql(&target, &live, &change),
        [
            r#"DROP FUNCTION "post_count"(integer)"#,
            create.as_str(),
            r#"REVOKE ALL ON FUNCTION "post_count"(integer) FROM "anon", "authenticated", PUBLIC"#,
            r#"GRANT EXECUTE ON FUNCTION "post_count"(integer) TO "authenticated", "reporting""#,
        ],
        "a role the datasource does not manage keeps EXECUTE"
    );
    assert_eq!(
        reversal(&target, &live, &change),
        [
            r#"DROP FUNCTION "post_count"(integer)"#,
            live_function.definition.trim_end(),
            r#"REVOKE ALL ON FUNCTION "post_count"(integer) FROM PUBLIC"#,
            r#"GRANT EXECUTE ON FUNCTION "post_count"(integer) TO "authenticated", "reporting""#,
        ]
    );

    for replaced in [
        POST_COUNT.replace("min_id Int = 0", "min_id Int"),
        POST_COUNT.replace("min_id Int = 0", "lowest Int = 0"),
        POST_COUNT
            .replace("function post_count", "procedure post_count")
            .replace(") Int {", ") {")
            .replace("#[volatility(Stable)]\n", ""),
    ] {
        let target = schema(&replaced);
        assert!(
            matches!(
                only_change(&live, &target),
                Change::FunctionReplaced { recreate: true, .. }
            ),
            "{replaced}"
        );
    }
}

#[test]
fn execute_follows_the_managed_roles() {
    let target = schema(&POST_COUNT.replace("to: [authenticated]", "to: [anon]"));
    let mut live_function = live_post_count();
    live_function.executors = vec![
        "authenticated".to_string(),
        "public".to_string(),
        "reporting".to_string(),
    ];
    let live = live_with(vec![live_function]);
    let change = only_change(&live, &target);
    assert_eq!(change.risk(), ChangeRisk::Destructive);
    assert_eq!(
        sql(&target, &live, &change),
        [
            r#"REVOKE EXECUTE ON FUNCTION "post_count"(integer) FROM "authenticated""#,
            r#"GRANT EXECUTE ON FUNCTION "post_count"(integer) TO "anon""#,
        ],
        "PUBLIC and the unmanaged roles are left alone"
    );
    assert_eq!(
        reversal(&target, &live, &change),
        [
            r#"REVOKE EXECUTE ON FUNCTION "post_count"(integer) FROM "anon""#,
            r#"GRANT EXECUTE ON FUNCTION "post_count"(integer) TO "authenticated""#,
        ]
    );

    let granting = schema(&POST_COUNT.replace("to: [authenticated]", "to: [anon, authenticated]"));
    assert_eq!(
        only_change(&live_with(vec![live_post_count()]), &granting).risk(),
        ChangeRisk::Safe
    );

    let without_roles = common::parse(&format!(
        "{}{}",
        DATASOURCE.replace("  roles    = [anon, authenticated]\n", ""),
        POST_COUNT.replace("#[execute(to: [authenticated])]\n", "")
    ))
    .unwrap();
    assert!(routine_changes(&live_with(vec![live_post_count()]), &without_roles).is_empty());
}

fn other_routine(name: &str, args: Vec<LiveFunctionArg>) -> LiveFunction {
    let identity = args
        .iter()
        .map(|arg| format!("{} {}", arg.name, arg.ty))
        .collect::<Vec<_>>()
        .join(", ");
    LiveFunction {
        name: name.to_string(),
        identity_arguments: identity,
        args,
        definition: format!(
            "CREATE OR REPLACE FUNCTION public.{name}()\n RETURNS integer\n LANGUAGE sql\nAS \
             $function$SELECT 1$function$\n"
        ),
        executors: vec!["public".to_string()],
        body: "SELECT 1".to_string(),
        ..live_post_count()
    }
}

#[test]
fn a_declared_name_owns_its_overloads() {
    let target = schema(POST_COUNT);
    let overload = other_routine("post_count", vec![arg("label", "text", None)]);
    let unrelated = other_routine("helper", vec![]);
    let live = live_with(vec![live_post_count(), overload.clone(), unrelated.clone()]);
    let change = only_change(&live, &target);
    assert!(matches!(
        &change,
        Change::FunctionDropped { replaced: true, .. }
    ));
    assert_eq!(change.risk(), ChangeRisk::Safe);
    assert_eq!(
        sql(&target, &live, &change),
        [r#"DROP FUNCTION "post_count"(text)"#]
    );
    assert_eq!(
        reversal(&target, &live, &change),
        [
            overload.definition.trim_end(),
            r#"REVOKE ALL ON FUNCTION "post_count"(text) FROM PUBLIC"#,
            r#"GRANT EXECUTE ON FUNCTION "post_count"(text) TO PUBLIC"#,
        ]
    );

    let managing = common::parse(&format!(
        "{}{POST_COUNT}",
        DATASOURCE.replace("  roles", "  manage_functions = true\n  roles")
    ))
    .unwrap();
    let changes = routine_changes(&live, &managing);
    let drops: Vec<(String, bool, ChangeRisk)> = changes
        .iter()
        .map(|change| match change {
            Change::FunctionDropped { function, replaced } => {
                (function.name.clone(), *replaced, change.risk())
            }
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        drops,
        [
            ("post_count".to_string(), true, ChangeRisk::Safe),
            ("helper".to_string(), false, ChangeRisk::Destructive),
        ]
    );
    assert!(
        changes[1]
            .describe()
            .annotation
            .contains("manage_functions is on")
    );
}

#[test]
fn routines_run_where_their_callers_need_them() {
    let target = common::parse(&format!(
        r#"{}
#[language(sql)]
function default_title() String {{
  "SELECT 'untitled'"
}}

#[language(sql)]
function latest_title() String {{
  "SELECT title FROM posts ORDER BY id DESC LIMIT 1"
}}

#[language(sql)]
function latest_posts(n Int) Post[] {{
  "SELECT * FROM posts ORDER BY id DESC LIMIT n"
}}

#[language(sql)]
function shouted_title() String {{
  "SELECT upper(latest_title())"
}}
"#,
        DATASOURCE.replace(
            "title  String\n",
            "title  String @default(dbgenerated(\"default_title()\"))\n"
        )
    ))
    .unwrap();
    let live = LiveSchema::default();
    let ordered = order_changes_for_apply(
        &SchemaDiff::compute(&live, &target, DatabaseProvider::Postgres),
        &live,
    );
    let order: Vec<String> = ordered
        .iter()
        .filter_map(|change| match change {
            Change::NewTable(model) => Some(model.db_name.to_string()),
            Change::FunctionCreated { function } => Some(function.name.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        order,
        [
            "default_title",
            "posts",
            "latest_title",
            "latest_posts",
            "shouted_title"
        ],
        "a default calls default_title, and shouted_title calls latest_title"
    );

    let ddl = DdlGenerator::new(DatabaseProvider::Postgres)
        .generate_create_tables(&target)
        .unwrap();
    let position = |needle: &str| {
        ddl.iter()
            .position(|statement| statement.contains(needle))
            .unwrap_or_else(|| panic!("{needle} in {ddl:#?}"))
    };
    assert!(
        position("CREATE FUNCTION \"default_title\"")
            < position("CREATE TABLE IF NOT EXISTS \"posts\"")
    );
    assert!(
        position("CREATE TABLE IF NOT EXISTS \"posts\"")
            < position("CREATE FUNCTION \"latest_posts\"")
    );
    assert!(
        position("CREATE FUNCTION \"latest_title\"")
            < position("CREATE FUNCTION \"shouted_title\"")
    );
}

#[test]
fn dropped_routines_go_after_the_tables_that_stop_using_them() {
    let target = schema("");
    let mut managing = target.clone();
    managing.datasource.as_mut().unwrap().manage_functions = true;
    let live = live_with(vec![other_routine("helper", vec![])]);
    let mut changes = SchemaDiff::compute(&live, &managing, DatabaseProvider::Postgres);
    changes.insert(
        0,
        Change::DroppedTable {
            name: TableName::new("old_posts"),
        },
    );
    let ordered = order_changes_for_apply(&changes, &live);
    let drop_table = ordered
        .iter()
        .position(|change| matches!(change, Change::DroppedTable { .. }))
        .unwrap();
    let drop_routine = ordered
        .iter()
        .position(|change| matches!(change, Change::FunctionDropped { .. }))
        .unwrap();
    assert!(drop_table < drop_routine, "{ordered:?}");
}

#[test]
fn other_providers_have_no_routines() {
    let live = live_with(vec![live_post_count()]);
    let target = schema(POST_COUNT);
    for provider in [DatabaseProvider::Mysql, DatabaseProvider::Sqlite] {
        assert!(
            SchemaDiff::compute(&live, &target, provider)
                .iter()
                .all(|change| !matches!(
                    change,
                    Change::FunctionCreated { .. } | Change::FunctionDropped { .. }
                )),
        );
    }
}

#[test]
fn reset_drops_the_live_routines() {
    let live = live_with(vec![live_post_count()]);
    let statements = DdlGenerator::new(DatabaseProvider::Postgres).generate_drop_live_tables(&live);
    assert_eq!(
        statements,
        [
            r#"DROP TABLE IF EXISTS "posts" CASCADE"#,
            r#"DROP FUNCTION IF EXISTS "post_count"(integer) CASCADE"#,
        ]
    );

    let only_routines = LiveSchema {
        functions: vec![live_post_count()],
        ..LiveSchema::default()
    };
    assert_eq!(
        DdlGenerator::new(DatabaseProvider::Postgres).generate_drop_live_tables(&only_routines),
        [r#"DROP FUNCTION IF EXISTS "post_count"(integer) CASCADE"#]
    );
}

fn pulled(live: &LiveSchema) -> String {
    serialize_live_schema(live, DatabaseProvider::Postgres, "postgres://localhost/db")
}

#[test]
fn pull_writes_the_routines_it_can_declare() {
    let mut live = live_with(vec![]);
    let mut guarded = other_routine("touch_post", vec![]);
    guarded.kind = RoutineKind::Function;
    guarded.result = Some("trigger".to_string());
    guarded.language = "plpgsql".to_string();
    guarded.volatility = Volatility::Volatile;
    guarded.security = Security::Definer;
    guarded.search_path = Some(vec![]);
    guarded.body = "\nBEGIN\n  NEW.title := trim(NEW.title);\n  RETURN NEW;\nEND;\n".to_string();
    guarded.executors = vec!["anon".to_string(), "public".to_string()];

    let mut listing = other_routine(
        "list_posts",
        vec![
            arg("n", "integer", Some("10")),
            arg("prefix", "text", Some("'a'::text")),
        ],
    );
    listing.result = Some("SETOF posts".to_string());
    listing.volatility = Volatility::Stable;
    listing.strict = true;
    listing.body = "SELECT * FROM posts WHERE title LIKE prefix || '%' LIMIT n".to_string();
    listing.executors = vec![];

    let mut archive = other_routine("archive", vec![arg("before", "date", None)]);
    archive.kind = RoutineKind::Procedure;
    archive.result = None;
    archive.language = "plpgsql".to_string();
    archive.search_path = Some(vec!["public".to_string(), "My Schema".to_string()]);
    archive.body = "BEGIN\n  DELETE FROM posts;\nEND;".to_string();
    archive.executors = vec![];

    let mut variadic = other_routine("concat_all", vec![arg("parts", "text[]", None)]);
    variadic.unsupported = Some("it takes VARIADIC arguments".to_string());

    live.functions = vec![guarded, listing, archive, variadic];
    live.privileges = Some(LivePrivileges {
        roles: vec!["anon".to_string(), "authenticated".to_string()],
        ..LivePrivileges::default()
    });

    let out = pulled(&live);
    let routines = &out[out.find("// function").expect(&out)..];
    assert_eq!(
        routines.trim_end(),
        r#"// function concat_all(parts text[]) is not written: it takes VARIADIC arguments

#[language(plpgsql)]
#[search_path(public, "My Schema")]
procedure archive(before Date) {
  """
  BEGIN
    DELETE FROM posts;
  END;
  """
}

#[language(sql)]
#[volatility(Stable)]
#[strict]
function list_posts(n Int = 10, prefix String = dbgenerated("'a'::text")) Posts[] {
  "SELECT * FROM posts WHERE title LIKE prefix || '%' LIMIT n"
}

#[language(plpgsql)]
#[security(Definer)]
#[search_path("")]
#[execute(to: [anon])]
function touch_post() Trigger {
  """
  BEGIN
    NEW.title := trim(NEW.title);
    RETURN NEW;
  END;
  """
}"#
    );

    let reparsed = common::parse(&out).expect(&out);
    assert_eq!(reparsed.functions.len(), 3);
}

#[test]
fn pull_keeps_manage_functions() {
    let mut live = live_with(vec![]);
    assert!(!pulled(&live).contains("manage_functions"));
    live.manage_functions = true;
    assert!(pulled(&live).contains("manage_functions = true"));
}

#[test]
fn pull_lists_the_schemas_that_hold_only_routines() {
    let mut live = LiveSchema::default();
    let mut posts = posts_table();
    posts.name = TableName::qualified("app", "posts");
    live.tables.insert(posts.name.clone(), posts);
    let mut helper = other_routine("helper", vec![]);
    helper.schema = Some("util".to_string());
    live.functions.push(helper);

    let out = pulled(&live);
    assert!(out.contains(r#"schemas  = ["app", "util"]"#), "{out}");
    common::parse(&out).expect(&out);
}
