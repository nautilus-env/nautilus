//! `@@policy`: the DDL of PostgreSQL row-level security policies, the diff
//! that compares them, the order and reversal of the plan, and what `db pull`
//! writes.

mod common;

use nautilus_core::TableName;
use nautilus_migrate::live::{LiveColumn, LiveSchema, LiveTable};
use nautilus_migrate::{
    ApplyPlan, Change, ChangeRisk, DatabaseProvider, DdlGenerator, DiffApplier, SchemaDiff,
    order_changes_for_apply, serialize_live_schema,
};
use nautilus_schema::ir::{PolicyCommand, PolicyIr, PolicyKind, RowLevelSecurity, SchemaIr};

fn schema(posts_attributes: &str) -> SchemaIr {
    common::parse(&format!(
        r#"datasource db {{
  provider = "postgresql"
  url      = env("DATABASE_URL")
}}

model Member {{
  id Int @id
  @@map("members")
}}

model Post {{
  id     Int    @id
  userId String @map("user_id")
  {posts_attributes}
  @@map("posts")
}}"#
    ))
    .unwrap()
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

fn table(name: &str, columns: Vec<LiveColumn>) -> LiveTable {
    LiveTable {
        name: TableName::new(name),
        columns,
        primary_key: vec!["id".to_string()],
        indexes: vec![],
        check_constraints: vec![],
        foreign_keys: vec![],
    }
}

fn policy(name: &str, using: &str) -> PolicyIr {
    PolicyIr {
        name: name.to_string(),
        kind: PolicyKind::Permissive,
        command: PolicyCommand::All,
        roles: vec!["public".to_string()],
        using: Some(using.to_string()),
        check: None,
    }
}

fn live_with(policies: Vec<PolicyIr>) -> LiveSchema {
    let mut live = common::make_live_schema(vec![
        table("members", vec![column("id", "integer")]),
        table(
            "posts",
            vec![column("id", "integer"), column("user_id", "text")],
        ),
    ]);
    live.row_level_security.insert(
        TableName::new("posts"),
        RowLevelSecurity {
            enabled: true,
            force: false,
        },
    );
    if !policies.is_empty() {
        live.policies.insert(TableName::new("posts"), policies);
    }
    live
}

fn policy_changes(live: &LiveSchema, target: &SchemaIr) -> Vec<Change> {
    SchemaDiff::compute(live, target, DatabaseProvider::Postgres)
        .into_iter()
        .filter(|change| {
            matches!(
                change,
                Change::PolicyAdded { .. }
                    | Change::PolicyDropped { .. }
                    | Change::PolicyChanged { .. }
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

#[test]
fn create_policy_writes_only_what_differs_from_the_defaults() {
    let target = schema(
        r#"@@rls
  @@policy("everyone", using: "true")
  @@policy("owner", as: Restrictive, for: Update, to: [authenticated, "ops-team"], using: "auth.uid() = user_id", check: "user_id is not null")
  @@policy("writers", for: Insert, to: [public], check: "true")"#,
    );
    let live = live_with(vec![]);
    let statements: Vec<String> = policy_changes(&live, &target)
        .iter()
        .flat_map(|change| sql(&target, &live, change))
        .collect();
    assert_eq!(
        statements,
        [
            r#"CREATE POLICY "everyone" ON "posts" USING (true)"#,
            r#"CREATE POLICY "owner" ON "posts" AS RESTRICTIVE FOR UPDATE TO "authenticated", "ops-team" USING (auth.uid() = user_id) WITH CHECK (user_id is not null)"#,
            r#"CREATE POLICY "writers" ON "posts" FOR INSERT WITH CHECK (true)"#,
        ]
    );
}

#[test]
fn a_table_in_another_schema_is_qualified() {
    let target = common::parse(
        r#"datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
  schemas  = ["app"]
}

model Post {
  id Int @id
  @@schema("app")
  @@map("posts")
  @@rls
  @@policy("p", to: [anon], using: "true")
}"#,
    )
    .unwrap();
    let live = LiveSchema::default();
    let changes = policy_changes(&live, &target);
    assert_eq!(
        sql(&target, &live, &changes[0]),
        [r#"CREATE POLICY "p" ON "app"."posts" TO "anon" USING (true)"#]
    );
}

#[test]
fn new_tables_get_their_policies_once_every_table_exists() {
    let target = schema(
        r#"@@rls
  @@policy("member", using: "exists (select 1 from members)")"#,
    );
    let live = LiveSchema::default();
    let changes = SchemaDiff::compute(&live, &target, DatabaseProvider::Postgres);
    let ordered = order_changes_for_apply(&changes, &live);
    let last = ordered.last().unwrap();
    assert!(
        matches!(last, Change::PolicyAdded { policy, .. } if policy.name == "member"),
        "{ordered:?}"
    );
    assert_eq!(
        ordered
            .iter()
            .filter(|change| matches!(change, Change::NewTable(_)))
            .count(),
        2
    );

    let statements = DdlGenerator::new(DatabaseProvider::Postgres)
        .generate_create_tables(&target)
        .unwrap();
    assert_eq!(
        statements.last().unwrap(),
        r#"CREATE POLICY "member" ON "posts" USING (exists (select 1 from members))"#
    );
    assert_eq!(
        statements
            .iter()
            .filter(|sql| sql.starts_with("CREATE TABLE"))
            .count(),
        2
    );
    assert!(
        statements[..statements.len() - 1]
            .iter()
            .all(|sql| !sql.starts_with("CREATE POLICY"))
    );
}

#[test]
fn the_diff_compares_policies_by_name() {
    let mut select = policy("select", "true");
    select.command = PolicyCommand::Select;
    let live = live_with(vec![
        policy("kept", "(auth.uid() = user_id)"),
        policy("roles", "true"),
        select,
        policy("undeclared", "true"),
    ]);
    let target = schema(
        r#"@@rls
  @@policy("kept", using: "(auth.uid() = user_id)")
  @@policy("roles", to: [authenticated], using: "true")
  @@policy("select", for: Update, using: "true")
  @@policy("added", using: "true")"#,
    );
    let changes = policy_changes(&live, &target);
    let described: Vec<(String, ChangeRisk)> = changes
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
        .collect();
    assert_eq!(
        described,
        [
            (
                r#"~ posts ALTER POLICY "roles" (safe)"#.to_string(),
                ChangeRisk::Safe
            ),
            (
                r#"~ posts DROP + CREATE POLICY "select" (safe)"#.to_string(),
                ChangeRisk::Safe
            ),
            (
                r#"+ posts CREATE POLICY "added" (safe)"#.to_string(),
                ChangeRisk::Safe
            ),
            (
                r#"- posts DROP POLICY "undeclared" (destructive — the roles lose the rows it grants)"#
                    .to_string(),
                ChangeRisk::Destructive
            ),
        ]
    );
    assert_eq!(
        sql(&target, &live, &changes[0]),
        [r#"ALTER POLICY "roles" ON "posts" TO "authenticated" USING (true)"#]
    );
    assert_eq!(
        sql(&target, &live, &changes[1]),
        [
            r#"DROP POLICY "select" ON "posts""#,
            r#"CREATE POLICY "select" ON "posts" FOR UPDATE USING (true)"#,
        ]
    );
    assert_eq!(
        sql(&target, &live, &changes[3]),
        [r#"DROP POLICY "undeclared" ON "posts""#]
    );

    let mut restrictive = policy("undeclared", "true");
    restrictive.kind = PolicyKind::Restrictive;
    let change = Change::PolicyDropped {
        table: TableName::new("posts"),
        policy: restrictive,
    };
    assert_eq!(
        change.describe().annotation,
        r#"DROP POLICY "undeclared" (destructive — the rows it hides become visible)"#
    );
}

#[test]
fn a_model_without_rls_leaves_the_policies_alone() {
    let live = live_with(vec![policy("dashboard", "true")]);
    assert!(policy_changes(&live, &schema("")).is_empty());

    let changes = policy_changes(&live, &schema("@@rls(false)"));
    assert!(
        matches!(changes.as_slice(), [Change::PolicyDropped { policy, .. }] if policy.name == "dashboard"),
        "{changes:?}"
    );
}

#[test]
fn only_postgres_compares_policies() {
    let live = live_with(vec![policy("dashboard", "true")]);
    let target = schema(
        r#"@@rls
  @@policy("p", using: "true")"#,
    );
    for provider in [DatabaseProvider::Mysql, DatabaseProvider::Sqlite] {
        let changes = SchemaDiff::compute(&live, &target, provider);
        assert!(
            changes.iter().all(|change| !matches!(
                change,
                Change::PolicyAdded { .. }
                    | Change::PolicyDropped { .. }
                    | Change::PolicyChanged { .. }
            )),
            "{provider:?}: {changes:?}"
        );
    }
}

#[test]
fn expressions_compare_as_postgres_rewrote_them() {
    let live = live_with(vec![policy(
        "owner",
        "(( SELECT auth.uid() AS uid) = user_id)",
    )]);
    let target = schema(
        r#"@@rls
  @@policy("owner", using: "(select auth.uid()) = user_id")"#,
    );
    assert_eq!(policy_changes(&live, &target).len(), 1);

    let mut rewritten = live.clone();
    rewritten.policy_expressions.insert(
        TableName::new("posts"),
        [(
            "(select auth.uid()) = user_id".to_string(),
            "(( SELECT auth.uid() AS uid) = user_id)".to_string(),
        )]
        .into(),
    );
    assert!(policy_changes(&rewritten, &target).is_empty());

    let pulled_form = schema(
        r#"@@rls
  @@policy("owner", using: "( SELECT  auth.uid() AS uid) = user_id")"#,
    );
    assert!(policy_changes(&live, &pulled_form).is_empty());

    let different = schema(
        r#"@@rls
  @@policy("owner", using: "( SELECT auth.uid() AS uid) = id")"#,
    );
    assert_eq!(policy_changes(&live, &different).len(), 1);
}

#[test]
fn alter_policy_cannot_remove_an_expression() {
    let mut current = policy("p", "true");
    current.check = Some("true".to_string());
    let live = live_with(vec![current.clone()]);
    let target = schema(
        r#"@@rls
  @@policy("p", using: "true")"#,
    );
    let changes = policy_changes(&live, &target);
    assert_eq!(
        sql(&target, &live, &changes[0]),
        [
            r#"DROP POLICY "p" ON "posts""#,
            r#"CREATE POLICY "p" ON "posts" USING (true)"#,
        ]
    );

    let target = schema(
        r#"@@rls
  @@policy("p", using: "true", check: "user_id <> ''")"#,
    );
    let changes = policy_changes(&live, &target);
    assert_eq!(
        sql(&target, &live, &changes[0]),
        [r#"ALTER POLICY "p" ON "posts" TO PUBLIC USING (true) WITH CHECK (user_id <> '')"#]
    );
}

#[test]
fn policies_change_before_columns_are_dropped_and_are_created_last() {
    let live = live_with(vec![
        policy("by owner", "(owner_id = 1)"),
        policy("gone", "true"),
    ]);
    let mut live = live;
    live.tables
        .get_mut(&TableName::new("posts"))
        .unwrap()
        .columns
        .push(column("owner_id", "integer"));
    let target = common::parse(
        r#"datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
}

model Member {
  id Int @id
  @@map("members")
}

model Post {
  id       Int    @id
  userId   String @map("user_id")
  authorId Int    @map("author_id")
  @@map("posts")
  @@rls
  @@policy("by owner", using: "author_id = 1")
  @@policy("new", using: "author_id = 2")
}"#,
    )
    .unwrap();
    let changes = SchemaDiff::compute(&live, &target, DatabaseProvider::Postgres);
    let ordered = order_changes_for_apply(&changes, &live);
    let position = |predicate: &dyn Fn(&Change) -> bool| {
        ordered
            .iter()
            .position(predicate)
            .unwrap_or_else(|| panic!("{ordered:?}"))
    };
    let added_column = position(&|c| matches!(c, Change::AddedColumn { .. }));
    let dropped_column = position(&|c| matches!(c, Change::DroppedColumn { .. }));
    let changed = position(&|c| matches!(c, Change::PolicyChanged { .. }));
    let dropped = position(&|c| matches!(c, Change::PolicyDropped { .. }));
    let added = position(&|c| matches!(c, Change::PolicyAdded { .. }));
    assert!(added_column < changed, "{ordered:?}");
    assert!(changed < dropped_column, "{ordered:?}");
    assert!(dropped < dropped_column, "{ordered:?}");
    assert_eq!(added, ordered.len() - 1, "{ordered:?}");
}

#[test]
fn the_plan_reverses_every_policy_change() {
    let mut current = policy("p", "(auth.uid() = user_id)");
    current.roles = vec!["authenticated".to_string()];
    current.check = Some("true".to_string());
    let live = live_with(vec![current.clone()]);
    let target = schema(
        r#"@@rls
  @@policy("p", to: [anon], using: "true")"#,
    );
    let table = TableName::new("posts");

    let added = Change::PolicyAdded {
        table: table.clone(),
        policy: target.get_model("Post").unwrap().policies[0].clone(),
    };
    assert_eq!(
        reversal(&target, &live, &added),
        [r#"DROP POLICY "p" ON "posts""#]
    );

    let dropped = Change::PolicyDropped {
        table: table.clone(),
        policy: current.clone(),
    };
    assert_eq!(
        reversal(&target, &live, &dropped),
        [
            r#"CREATE POLICY "p" ON "posts" TO "authenticated" USING ((auth.uid() = user_id)) WITH CHECK (true)"#
        ]
    );

    let mut to = current.clone();
    to.roles = vec!["anon".to_string()];
    to.using = Some("true".to_string());
    let altered = Change::PolicyChanged {
        table: table.clone(),
        from: current.clone(),
        to: to.clone(),
    };
    assert_eq!(
        sql(&target, &live, &altered),
        [r#"ALTER POLICY "p" ON "posts" TO "anon" USING (true) WITH CHECK (true)"#]
    );
    assert_eq!(
        reversal(&target, &live, &altered),
        [
            r#"ALTER POLICY "p" ON "posts" TO "authenticated" USING ((auth.uid() = user_id)) WITH CHECK (true)"#
        ]
    );

    let mut without_check = to;
    without_check.check = None;
    let narrowed = Change::PolicyChanged {
        table,
        from: without_check.clone(),
        to: current,
    };
    assert_eq!(
        reversal(&target, &live, &narrowed),
        [
            r#"DROP POLICY "p" ON "posts""#,
            r#"CREATE POLICY "p" ON "posts" TO "anon" USING (true)"#,
        ]
    );
}

#[test]
fn db_pull_writes_the_policies_and_pushes_back_unchanged() {
    let mut live = live_with(vec![
        PolicyIr {
            name: "org \"members\"".to_string(),
            kind: PolicyKind::Restrictive,
            command: PolicyCommand::Select,
            roles: vec!["authenticated".to_string(), "ops-team".to_string()],
            using: Some("(EXISTS ( SELECT 1\n   FROM members m\n  WHERE (m.id = 1)))".to_string()),
            check: None,
        },
        PolicyIr {
            name: "writers".to_string(),
            kind: PolicyKind::Permissive,
            command: PolicyCommand::Insert,
            roles: vec!["public".to_string()],
            using: None,
            check: Some("(user_id <> 'a  b'::text)".to_string()),
        },
    ]);
    live.policies
        .insert(TableName::new("members"), vec![policy("dashboard", "true")]);

    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");
    let block = |name: &str| {
        let start = out
            .find(&format!("@@map(\"{name}\")"))
            .unwrap_or_else(|| panic!("no {name}:\n{out}"));
        let end = out[start..].find('}').unwrap() + start;
        out[start..end].to_string()
    };
    assert_eq!(
        block("posts"),
        r#"@@map("posts")
  @@rls
  @@policy("org \"members\"", as: Restrictive, for: Select, to: [authenticated, "ops-team"], using: "EXISTS ( SELECT 1 FROM members m WHERE (m.id = 1))")
  @@policy("writers", for: Insert, check: "user_id <> 'a  b'::text")
"#
    );
    assert!(
        block("members").contains(
            r#"  @@rls(false)
  @@policy("dashboard", using: "true")
"#
        ),
        "{out}"
    );

    let pulled = common::parse(&out).unwrap();
    let changes = SchemaDiff::compute(&live, &pulled, DatabaseProvider::Postgres);
    assert!(
        changes.is_empty(),
        "the pulled schema must match: {changes:?}"
    );
}
