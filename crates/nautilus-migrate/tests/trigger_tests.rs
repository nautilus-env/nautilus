//! `@@trigger`: the DDL of PostgreSQL triggers, the diff that compares them
//! with the live ones, the order and reversal of the plan, and what `db pull`
//! writes.

mod common;

use nautilus_core::TableName;
use nautilus_migrate::live::{LiveColumn, LiveSchema, LiveTable};
use nautilus_migrate::{
    ApplyPlan, Change, ChangeRisk, DatabaseProvider, DdlGenerator, DiffApplier, LiveFunction,
    LiveTrigger, SchemaDiff, TriggerMode, order_changes_for_apply, serialize_live_schema,
};
use nautilus_schema::ir::{
    RoutineKind, SchemaIr, Security, TriggerEvent, TriggerFunctionIr, TriggerIr, TriggerLevel,
    TriggerTiming, Volatility,
};

const TOUCH: &str = r#"
#[language(plpgsql)]
function touch_updated_at() Trigger {
  """
  BEGIN
    NEW.updated_at := now();
    RETURN NEW;
  END;
  """
}
"#;

fn parse(datasource: &str, attributes: &str) -> SchemaIr {
    common::parse(&format!(
        r#"datasource db {{
  provider = "postgresql"
  url      = env("DATABASE_URL")
  {datasource}
}}

model Post {{
  id        Int      @id
  status    String
  updatedAt DateTime @map("updated_at")
  {attributes}
  @@map("posts")
}}
{TOUCH}"#
    ))
    .unwrap()
}

fn schema(attributes: &str) -> SchemaIr {
    parse("", attributes)
}

fn managed(attributes: &str) -> SchemaIr {
    parse("manage_triggers = true", attributes)
}

fn column(name: &str, col_type: &str) -> LiveColumn {
    LiveColumn {
        name: name.to_string(),
        col_type: col_type.to_string(),
        nullable: false,
        default_value: None,
        generated_expr: None,
        computed_kind: None,
        check_expr: None,
        auto_increment: false,
        self_updating: false,
    }
}

fn posts_table() -> LiveTable {
    LiveTable {
        name: TableName::new("posts"),
        columns: vec![
            column("id", "integer"),
            column("status", "text"),
            column("updated_at", "timestamp without time zone"),
        ],
        primary_key: vec!["id".to_string()],
        indexes: vec![],
        check_constraints: vec![],
        foreign_keys: vec![],
    }
}

fn trigger(name: &str, timing: TriggerTiming, events: &[TriggerEvent]) -> TriggerIr {
    TriggerIr {
        name: name.to_string(),
        timing,
        events: events.to_vec(),
        columns: Vec::new(),
        level: TriggerLevel::Row,
        condition: None,
        function: TriggerFunctionIr::parse("touch_updated_at"),
        args: Vec::new(),
        enabled: true,
    }
}

/// A live trigger, with a definition shaped like `pg_get_triggerdef`'s that
/// names only the trigger.
fn live_trigger(trigger: TriggerIr, mode: TriggerMode) -> LiveTrigger {
    LiveTrigger {
        function_schema: trigger
            .function
            .schema
            .clone()
            .unwrap_or_else(|| "public".to_string()),
        definition: format!(
            "CREATE TRIGGER {} BEFORE UPDATE ON public.posts FOR EACH ROW EXECUTE FUNCTION touch_updated_at()",
            trigger.name
        ),
        trigger,
        mode,
        unsupported: None,
    }
}

fn live_with(triggers: Vec<LiveTrigger>) -> LiveSchema {
    let mut live = common::make_live_schema(vec![posts_table()]);
    if !triggers.is_empty() {
        live.triggers.insert(TableName::new("posts"), triggers);
    }
    live
}

fn trigger_changes(live: &LiveSchema, target: &SchemaIr) -> Vec<Change> {
    SchemaDiff::compute(live, target, DatabaseProvider::Postgres)
        .into_iter()
        .filter(|change| {
            matches!(
                change,
                Change::TriggerAdded { .. }
                    | Change::TriggerDropped { .. }
                    | Change::TriggerChanged { .. }
            )
        })
        .collect()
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

fn described(changes: &[Change]) -> Vec<(String, ChangeRisk)> {
    changes
        .iter()
        .map(|change| {
            let description = change.describe();
            (
                format!(
                    "{} {} {}",
                    description.sigil, description.subject, description.annotation
                ),
                change.risk(),
            )
        })
        .collect()
}

#[test]
fn create_trigger_writes_every_declared_clause() {
    let target = schema(
        r#"@@trigger("touch", before: [Update, Insert], execute: touch_updated_at)
  @@trigger("status", after: [Update], of: [status, updatedAt], when: "OLD.status IS DISTINCT FROM NEW.status", execute: "audit.log_change", args: ["posts", "it's"], enabled: false)
  @@trigger("wipe", after: [Truncate], each: Statement, execute: "log_truncate")"#,
    );
    let live = live_with(vec![]);
    let changes = trigger_changes(&live, &target);
    let statements: Vec<String> = changes
        .iter()
        .flat_map(|change| sql(&target, &live, change))
        .collect();
    assert_eq!(
        statements,
        [
            r#"CREATE TRIGGER "touch" BEFORE INSERT OR UPDATE ON "posts" FOR EACH ROW EXECUTE FUNCTION "touch_updated_at"()"#,
            r#"CREATE TRIGGER "status" AFTER UPDATE OF "status", "updated_at" ON "posts" FOR EACH ROW WHEN (OLD.status IS DISTINCT FROM NEW.status) EXECUTE FUNCTION "audit"."log_change"('posts', 'it''s')"#,
            r#"ALTER TABLE "posts" DISABLE TRIGGER "status""#,
            r#"CREATE TRIGGER "wipe" AFTER TRUNCATE ON "posts" FOR EACH STATEMENT EXECUTE FUNCTION "log_truncate"()"#,
        ]
    );
    assert_eq!(
        described(&changes),
        [
            (
                r#"+ posts CREATE TRIGGER "touch" (safe)"#.to_string(),
                ChangeRisk::Safe
            ),
            (
                r#"+ posts CREATE TRIGGER "status", DISABLE TRIGGER (safe)"#.to_string(),
                ChangeRisk::Safe
            ),
            (
                r#"+ posts CREATE TRIGGER "wipe" (safe)"#.to_string(),
                ChangeRisk::Safe
            ),
        ]
    );
}

#[test]
fn tables_and_functions_of_other_schemas_are_qualified() {
    let target = common::parse(
        r#"datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
  schemas  = ["app", "util"]
}

model Post {
  id Int @id
  @@schema("app")
  @@map("posts")
  @@trigger("touch", before: [Update], execute: touch)
  @@trigger("log", after: [Insert], execute: "audit.log")
}

#[schema("util")]
#[language(plpgsql)]
function touch() Trigger {
  """
  BEGIN
    RETURN NEW;
  END;
  """
}"#,
    )
    .unwrap();
    let live = LiveSchema::default();
    let changes = trigger_changes(&live, &target);
    let statements: Vec<String> = changes
        .iter()
        .flat_map(|change| sql(&target, &live, change))
        .collect();
    assert_eq!(
        statements,
        [
            r#"CREATE TRIGGER "touch" BEFORE UPDATE ON "app"."posts" FOR EACH ROW EXECUTE FUNCTION "util"."touch"()"#,
            r#"CREATE TRIGGER "log" AFTER INSERT ON "app"."posts" FOR EACH ROW EXECUTE FUNCTION "audit"."log"()"#,
        ]
    );
}

#[test]
fn new_tables_get_their_triggers_after_every_routine() {
    let target = schema(r#"@@trigger("touch", before: [Update], execute: touch_updated_at)"#);
    let statements = DdlGenerator::new(DatabaseProvider::Postgres)
        .generate_create_tables(&target)
        .unwrap();
    let position = |prefix: &str| {
        statements
            .iter()
            .position(|sql| sql.starts_with(prefix))
            .unwrap_or_else(|| panic!("no {prefix}: {statements:?}"))
    };
    assert!(position("CREATE TABLE") < position("CREATE FUNCTION"));
    assert_eq!(position("CREATE TRIGGER"), statements.len() - 1);

    let live = LiveSchema::default();
    let changes = SchemaDiff::compute(&live, &target, DatabaseProvider::Postgres);
    let ordered = order_changes_for_apply(&changes, &live);
    assert!(
        matches!(ordered.last(), Some(Change::TriggerAdded { trigger, .. }) if trigger.name == "touch"),
        "{ordered:?}"
    );
}

#[test]
fn the_diff_compares_triggers_by_name() {
    let live = live_with(vec![
        live_trigger(
            trigger("kept", TriggerTiming::Before, &[TriggerEvent::Update]),
            TriggerMode::Enabled,
        ),
        live_trigger(
            trigger("events", TriggerTiming::Before, &[TriggerEvent::Update]),
            TriggerMode::Enabled,
        ),
        live_trigger(
            trigger(
                "off by hand",
                TriggerTiming::Before,
                &[TriggerEvent::Update],
            ),
            TriggerMode::Disabled,
        ),
        live_trigger(
            trigger("replica", TriggerTiming::Before, &[TriggerEvent::Update]),
            TriggerMode::Replica,
        ),
        live_trigger(
            trigger("turned off", TriggerTiming::Before, &[TriggerEvent::Update]),
            TriggerMode::Enabled,
        ),
        live_trigger(
            trigger("undeclared", TriggerTiming::After, &[TriggerEvent::Delete]),
            TriggerMode::Enabled,
        ),
    ]);
    let declared = r#"@@trigger("kept", before: [Update], execute: touch_updated_at)
  @@trigger("events", before: [Insert, Update], execute: touch_updated_at)
  @@trigger("off by hand", before: [Update], execute: touch_updated_at)
  @@trigger("replica", before: [Update], execute: touch_updated_at)
  @@trigger("turned off", before: [Update], execute: touch_updated_at, enabled: false)
  @@trigger("added", after: [Delete], execute: touch_updated_at)"#;
    let target = schema(declared);
    let changes = trigger_changes(&live, &target);
    assert_eq!(
        described(&changes),
        [
            (
                r#"~ posts DROP + CREATE TRIGGER "events" (safe)"#.to_string(),
                ChangeRisk::Safe
            ),
            (
                r#"~ posts ENABLE TRIGGER "off by hand" (safe)"#.to_string(),
                ChangeRisk::Safe
            ),
            (
                r#"~ posts ENABLE TRIGGER "replica" (safe)"#.to_string(),
                ChangeRisk::Safe
            ),
            (
                r#"~ posts DISABLE TRIGGER "turned off" (destructive — the trigger stops firing)"#
                    .to_string(),
                ChangeRisk::Destructive
            ),
            (
                r#"+ posts CREATE TRIGGER "added" (safe)"#.to_string(),
                ChangeRisk::Safe
            ),
        ]
    );
    assert_eq!(
        sql(&target, &live, &changes[0]),
        [
            r#"DROP TRIGGER "events" ON "posts""#,
            r#"CREATE TRIGGER "events" BEFORE INSERT OR UPDATE ON "posts" FOR EACH ROW EXECUTE FUNCTION "touch_updated_at"()"#,
        ]
    );
    assert_eq!(
        sql(&target, &live, &changes[2]),
        [r#"ALTER TABLE "posts" ENABLE TRIGGER "replica""#]
    );
    assert_eq!(
        sql(&target, &live, &changes[3]),
        [r#"ALTER TABLE "posts" DISABLE TRIGGER "turned off""#]
    );

    let changes = trigger_changes(&live, &managed(declared));
    let dropped = changes.last().unwrap();
    assert_eq!(
        described(std::slice::from_ref(dropped)),
        [(
            r#"- posts DROP TRIGGER "undeclared" (destructive — the schema does not declare it and manage_triggers is on)"#
                .to_string(),
            ChangeRisk::Destructive
        )]
    );
    assert_eq!(
        sql(&target, &live, dropped),
        [r#"DROP TRIGGER "undeclared" ON "posts""#]
    );
}

#[test]
fn removing_a_trigger_leaves_it_unless_triggers_are_managed() {
    let live = live_with(vec![live_trigger(
        trigger("audit", TriggerTiming::After, &[TriggerEvent::Insert]),
        TriggerMode::Enabled,
    )]);
    assert!(trigger_changes(&live, &schema("")).is_empty());
    let changes = trigger_changes(&live, &managed(""));
    assert!(
        matches!(changes.as_slice(), [Change::TriggerDropped { trigger, .. }] if trigger.trigger.name == "audit"),
        "{changes:?}"
    );
}

#[test]
fn a_trigger_no_schema_can_declare_is_recreated() {
    let mut constraint = live_trigger(
        trigger("touch", TriggerTiming::Before, &[TriggerEvent::Update]),
        TriggerMode::Enabled,
    );
    constraint.unsupported = Some("it is a constraint trigger".to_string());
    let live = live_with(vec![constraint]);
    let target = schema(r#"@@trigger("touch", before: [Update], execute: touch_updated_at)"#);
    let changes = trigger_changes(&live, &target);
    assert!(
        matches!(
            changes.as_slice(),
            [Change::TriggerChanged { recreate: true, .. }]
        ),
        "{changes:?}"
    );
}

type Mutation = fn(&mut TriggerIr);

#[test]
fn every_part_of_the_definition_counts() {
    let declared = r#"@@trigger("t", after: [Update], of: [status], each: Statement, execute: "audit.log", args: ["a"])"#;
    let target = schema(declared);
    let current = target.get_model("Post").unwrap().triggers[0].clone();
    assert!(
        trigger_changes(
            &live_with(vec![live_trigger(current.clone(), TriggerMode::Enabled)]),
            &target
        )
        .is_empty()
    );

    let variants: [(&str, Mutation); 6] = [
        ("timing", |t| t.timing = TriggerTiming::Before),
        ("columns", |t| t.columns = vec!["id".to_string()]),
        ("level", |t| t.level = TriggerLevel::Row),
        ("function", |t| t.function = TriggerFunctionIr::parse("log")),
        ("args", |t| t.args = vec!["b".to_string()]),
        ("condition", |t| t.condition = Some("true".to_string())),
    ];
    for (part, change) in variants {
        let mut other = current.clone();
        change(&mut other);
        let changes = trigger_changes(
            &live_with(vec![live_trigger(other, TriggerMode::Enabled)]),
            &target,
        );
        assert!(
            matches!(
                changes.as_slice(),
                [Change::TriggerChanged { recreate: true, .. }]
            ),
            "{part}: {changes:?}"
        );
    }
}

#[test]
fn a_bare_function_name_is_left_to_the_search_path() {
    let mut current = trigger("touch", TriggerTiming::Before, &[TriggerEvent::Update]);
    current.function = TriggerFunctionIr::parse("extensions.moddatetime");
    let live = live_with(vec![live_trigger(current, TriggerMode::Enabled)]);
    for execute in ["moddatetime", "extensions.moddatetime"] {
        let target = schema(&format!(
            r#"@@trigger("touch", before: [Update], execute: "{execute}")"#
        ));
        assert!(trigger_changes(&live, &target).is_empty(), "{execute}");
    }
    let target = schema(r#"@@trigger("touch", before: [Update], execute: "public.moddatetime")"#);
    assert_eq!(trigger_changes(&live, &target).len(), 1);
}

#[test]
fn conditions_compare_as_postgres_rewrote_them() {
    let mut current = trigger("status", TriggerTiming::After, &[TriggerEvent::Update]);
    current.condition = Some("(old.status IS DISTINCT FROM new.status)".to_string());
    let live = live_with(vec![live_trigger(current, TriggerMode::Enabled)]);
    let declared = schema(
        r#"@@trigger("status", after: [Update], when: "OLD.status IS DISTINCT FROM NEW.status", execute: touch_updated_at)"#,
    );
    assert_eq!(trigger_changes(&live, &declared).len(), 1);

    let mut rewritten = live.clone();
    rewritten.trigger_conditions.insert(
        TableName::new("posts"),
        [(
            "OLD.status IS DISTINCT FROM NEW.status".to_string(),
            "(old.status IS DISTINCT FROM new.status)".to_string(),
        )]
        .into(),
    );
    assert!(trigger_changes(&rewritten, &declared).is_empty());

    let pulled_form = schema(
        r#"@@trigger("status", after: [Update], when: "old.status IS DISTINCT FROM new.status", execute: touch_updated_at)"#,
    );
    assert!(trigger_changes(&live, &pulled_form).is_empty());
}

#[test]
fn only_postgres_compares_triggers() {
    let live = live_with(vec![live_trigger(
        trigger("audit", TriggerTiming::After, &[TriggerEvent::Insert]),
        TriggerMode::Enabled,
    )]);
    let target = managed(r#"@@trigger("touch", before: [Update], execute: touch_updated_at)"#);
    for provider in [DatabaseProvider::Mysql, DatabaseProvider::Sqlite] {
        let changes = SchemaDiff::compute(&live, &target, provider);
        assert!(
            changes.iter().all(|change| !matches!(
                change,
                Change::TriggerAdded { .. }
                    | Change::TriggerDropped { .. }
                    | Change::TriggerChanged { .. }
            )),
            "{provider:?}: {changes:?}"
        );
    }
}

#[test]
fn triggers_change_before_columns_are_dropped_and_are_created_last() {
    let mut watched = trigger("watch", TriggerTiming::After, &[TriggerEvent::Update]);
    watched.columns = vec!["legacy".to_string()];
    watched.function = TriggerFunctionIr::parse("log_change");
    let mut live = live_with(vec![
        live_trigger(watched, TriggerMode::Enabled),
        live_trigger(
            trigger("gone", TriggerTiming::After, &[TriggerEvent::Delete]),
            TriggerMode::Enabled,
        ),
    ]);
    live.tables
        .get_mut(&TableName::new("posts"))
        .unwrap()
        .columns
        .push(column("legacy", "text"));
    let target = managed(
        r#"@@trigger("watch", after: [Update], of: [status], execute: touch_updated_at)
  @@trigger("new", before: [Insert], execute: touch_updated_at)"#,
    );
    let changes = SchemaDiff::compute(&live, &target, DatabaseProvider::Postgres);
    let ordered = order_changes_for_apply(&changes, &live);
    let position = |predicate: &dyn Fn(&Change) -> bool| {
        ordered
            .iter()
            .position(predicate)
            .unwrap_or_else(|| panic!("{ordered:?}"))
    };
    let function = position(&|c| matches!(c, Change::FunctionCreated { .. }));
    let dropped_column = position(&|c| matches!(c, Change::DroppedColumn { .. }));
    let changed = position(&|c| matches!(c, Change::TriggerChanged { .. }));
    let dropped = position(&|c| matches!(c, Change::TriggerDropped { .. }));
    let added = position(&|c| matches!(c, Change::TriggerAdded { .. }));
    assert!(function < changed, "{ordered:?}");
    assert!(changed < dropped_column, "{ordered:?}");
    assert!(dropped < dropped_column, "{ordered:?}");
    assert_eq!(added, ordered.len() - 1, "{ordered:?}");
}

#[test]
fn the_plan_reverses_every_trigger_change() {
    let target = schema(
        r#"@@trigger("touch", before: [Insert, Update], execute: touch_updated_at, enabled: false)"#,
    );
    let declared = target.get_model("Post").unwrap().triggers[0].clone();
    let current = live_trigger(
        trigger("touch", TriggerTiming::Before, &[TriggerEvent::Update]),
        TriggerMode::Disabled,
    );
    let live = live_with(vec![current.clone()]);
    let table = TableName::new("posts");
    let definition = current.definition.clone();

    let added = Change::TriggerAdded {
        table: table.clone(),
        trigger: declared.clone(),
    };
    assert_eq!(
        reversal(&target, &live, &added),
        [r#"DROP TRIGGER "touch" ON "posts""#]
    );

    let dropped = Change::TriggerDropped {
        table: table.clone(),
        trigger: current.clone(),
    };
    assert_eq!(
        reversal(&target, &live, &dropped),
        [
            definition.clone(),
            r#"ALTER TABLE "posts" DISABLE TRIGGER "touch""#.to_string()
        ]
    );

    let recreated = Change::TriggerChanged {
        table: table.clone(),
        from: current.clone(),
        to: declared.clone(),
        recreate: true,
    };
    assert_eq!(
        reversal(&target, &live, &recreated),
        [
            r#"DROP TRIGGER "touch" ON "posts""#.to_string(),
            definition,
            r#"ALTER TABLE "posts" DISABLE TRIGGER "touch""#.to_string()
        ]
    );

    let mut replica = current;
    replica.mode = TriggerMode::Replica;
    let switched = Change::TriggerChanged {
        table,
        from: replica,
        to: declared,
        recreate: false,
    };
    assert_eq!(
        sql(&target, &live, &switched),
        [r#"ALTER TABLE "posts" DISABLE TRIGGER "touch""#]
    );
    assert_eq!(
        reversal(&target, &live, &switched),
        [r#"ALTER TABLE "posts" ENABLE REPLICA TRIGGER "touch""#]
    );
}

fn live_trigger_function() -> LiveFunction {
    let body = "\nBEGIN\n  NEW.updated_at := now();\n  RETURN NEW;\nEND;\n";
    LiveFunction {
        kind: RoutineKind::Function,
        schema: None,
        name: "touch_updated_at".to_string(),
        identity_arguments: String::new(),
        args: vec![],
        result: Some("trigger".to_string()),
        language: "plpgsql".to_string(),
        volatility: Volatility::Volatile,
        security: Security::Invoker,
        strict: false,
        search_path: None,
        body: body.to_string(),
        definition: format!(
            "CREATE OR REPLACE FUNCTION public.touch_updated_at()\n RETURNS trigger\n LANGUAGE \
             plpgsql\nAS $function${body}$function$\n"
        ),
        executors: vec!["public".to_string()],
        unsupported: None,
    }
}

#[test]
fn db_pull_writes_the_triggers_and_pushes_back_unchanged() {
    let touch = trigger(
        "touch",
        TriggerTiming::Before,
        &[TriggerEvent::Insert, TriggerEvent::Update],
    );
    let mut status = trigger(
        "status \"log\"",
        TriggerTiming::After,
        &[TriggerEvent::Update],
    );
    status.columns = vec!["status".to_string(), "updated_at".to_string()];
    status.condition = Some("(old.status IS DISTINCT FROM new.status)".to_string());
    status.function = TriggerFunctionIr::parse("audit.log_change");
    status.args = vec!["posts".to_string(), "it's".to_string()];
    status.enabled = false;
    let mut wipe = trigger("wipe", TriggerTiming::After, &[TriggerEvent::Truncate]);
    wipe.level = TriggerLevel::Statement;
    wipe.function = TriggerFunctionIr::parse("log_truncate");
    let mut constraint = live_trigger(
        trigger("checked", TriggerTiming::After, &[TriggerEvent::Insert]),
        TriggerMode::Enabled,
    );
    constraint.unsupported = Some("it is a constraint trigger".to_string());

    let mut live = live_with(vec![
        live_trigger(touch, TriggerMode::Enabled),
        live_trigger(status, TriggerMode::Disabled),
        live_trigger(wipe, TriggerMode::Enabled),
        constraint,
        live_trigger(
            trigger("replica", TriggerTiming::After, &[TriggerEvent::Insert]),
            TriggerMode::Replica,
        ),
    ]);
    live.functions.push(live_trigger_function());

    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");
    let start = out.find("@@map(\"posts\")").unwrap();
    let end = out[start..].find('}').unwrap() + start;
    assert_eq!(
        &out[start..end],
        r#"@@map("posts")
  @@trigger("touch", before: [Insert, Update], execute: touch_updated_at)
  @@trigger("status \"log\"", after: [Update], of: [status, updated_at], when: "old.status IS DISTINCT FROM new.status", execute: "audit.log_change", args: ["posts", "it's"], enabled: false)
  @@trigger("wipe", after: [Truncate], each: Statement, execute: "log_truncate")
  // @@trigger("checked") is not written: it is a constraint trigger
  // @@trigger("replica") is not written: it fires only in replica sessions
"#
    );
    assert!(!out.contains("manage_triggers"), "{out}");

    let pulled = common::parse(&out).unwrap();
    let changes = trigger_changes(&live, &pulled);
    assert!(
        changes.is_empty(),
        "the pulled schema must match: {changes:?}"
    );

    live.manage_triggers = true;
    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");
    assert!(out.contains("  manage_triggers = true\n"), "{out}");
}

#[test]
fn a_function_the_schema_cannot_declare_is_named_as_a_string() {
    let mut touch = live_trigger_function();
    touch.unsupported = Some("its language is not supported".to_string());
    let mut live = live_with(vec![live_trigger(
        trigger("touch", TriggerTiming::Before, &[TriggerEvent::Update]),
        TriggerMode::Enabled,
    )]);
    live.functions.push(touch);
    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");
    assert!(
        out.contains(r#"@@trigger("touch", before: [Update], execute: "touch_updated_at")"#),
        "{out}"
    );
}

fn external(datasource: &str, attributes: &str) -> SchemaIr {
    common::parse(&format!(
        r#"datasource db {{
  provider = "postgresql"
  url      = env("DATABASE_URL")
  {datasource}
}}

model AuthUser {{
  id Uuid @unique
  {attributes}
  @@external
  @@schema("auth")
  @@map("users")
}}
{TOUCH}"#
    ))
    .unwrap()
}

#[test]
fn an_external_table_takes_triggers_with_the_trigger_privilege_alone() {
    let users = TableName::qualified("auth", "users");
    let declared = external(
        "manage_triggers = true",
        r#"@@trigger("touch", before: [Update], execute: touch_updated_at)"#,
    );
    let mut live = LiveSchema::default();
    live.external_tables.insert(users.clone(), true);
    let create = r#"CREATE OR REPLACE TRIGGER "touch" BEFORE UPDATE ON "auth"."users" FOR EACH ROW EXECUTE FUNCTION "touch_updated_at"()"#;
    let drop = [
        "CREATE FUNCTION pg_temp.nautilus_drop_trigger() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NULL; END'",
        r#"CREATE OR REPLACE TRIGGER "touch" BEFORE UPDATE ON "auth"."users" FOR EACH ROW EXECUTE FUNCTION "pg_temp"."nautilus_drop_trigger"()"#,
        "DROP FUNCTION pg_temp.nautilus_drop_trigger() CASCADE",
    ];

    let changes = trigger_changes(&live, &declared);
    assert!(
        matches!(&changes[..], [Change::TriggerAdded { table, .. }] if *table == users),
        "{changes:?}"
    );
    assert_eq!(sql(&declared, &live, &changes[0]), [create]);
    assert_eq!(reversal(&declared, &live, &changes[0]), drop);

    live.triggers.insert(
        users.clone(),
        vec![live_trigger(
            trigger("touch", TriggerTiming::Before, &[TriggerEvent::Insert]),
            TriggerMode::Enabled,
        )],
    );
    let changes = trigger_changes(&live, &declared);
    assert!(
        matches!(
            &changes[..],
            [Change::TriggerChanged { recreate: true, .. }]
        ),
        "{changes:?}"
    );
    assert_eq!(sql(&declared, &live, &changes[0]), [create]);
    assert_eq!(
        reversal(&declared, &live, &changes[0]),
        [
            "CREATE OR REPLACE TRIGGER touch BEFORE UPDATE ON public.posts FOR EACH ROW EXECUTE FUNCTION touch_updated_at()"
        ]
    );

    let undeclared = external("manage_triggers = true", "");
    let changes = trigger_changes(&live, &undeclared);
    assert!(
        matches!(&changes[..], [Change::TriggerDropped { .. }]),
        "{changes:?}"
    );
    assert_eq!(
        sql(&undeclared, &live, &changes[0]),
        drop.map(|statement| statement.replace("BEFORE UPDATE", "BEFORE INSERT"))
    );
    assert!(trigger_changes(&live, &external("", "")).is_empty());

    live.external_tables.insert(users, false);
    let ddl = DdlGenerator::new(DatabaseProvider::Postgres);
    let error = DiffApplier::new(DatabaseProvider::Postgres, &ddl, &undeclared, &live)
        .sql_for(&changes[0])
        .unwrap_err()
        .to_string();
    assert!(error.contains("auth.users"), "{error}");
    assert!(error.contains("TRIGGER privilege"), "{error}");
}
