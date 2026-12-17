//! `roles` and `@@grant`: the GRANT and REVOKE statements of the managed
//! roles' privileges, the diff that compares them, the order and reversal of
//! the plan, and what `db pull` writes.

mod common;

use std::collections::{BTreeMap, BTreeSet};

use nautilus_core::TableName;
use nautilus_migrate::live::{LiveColumn, LiveSchema, LiveTable};
use nautilus_migrate::{
    ApplyPlan, Change, ChangeRisk, DatabaseProvider, DdlGenerator, DefaultPrivileges, DiffApplier,
    LivePrivileges, PgPrivilege, RolePrivileges, SchemaDiff, SequencePrivileges, TablePrivileges,
    order_changes_for_apply, serialize_live_schema,
};
use nautilus_schema::ir::SchemaIr;

use PgPrivilege::*;

fn schema(roles: &str, post_attributes: &str) -> SchemaIr {
    common::parse(&format!(
        r#"datasource db {{
  provider = "postgresql"
  url      = env("DATABASE_URL")
  {roles}
}}

model Post {{
  id    Int    @id @default(autoincrement())
  title String
  body  String @map("content")
  {post_attributes}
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

fn posts_table() -> LiveTable {
    let mut id = column("id", "integer");
    id.default_value = Some("nextval('posts_id_seq')".to_string());
    LiveTable {
        name: TableName::new("posts"),
        columns: vec![id, column("title", "text"), column("content", "text")],
        primary_key: vec!["id".to_string()],
        indexes: vec![],
        check_constraints: vec![],
        foreign_keys: vec![],
    }
}

fn held(privileges: &[PgPrivilege]) -> RolePrivileges {
    RolePrivileges {
        granted: privileges.iter().copied().collect(),
        grantable: BTreeSet::new(),
    }
}

/// A live `posts` table whose managed roles hold `table` and `columns`, and
/// whose `posts_id_seq` gives `sequence`.
fn live_with(
    table: &[(&str, &[PgPrivilege])],
    columns: &[(&str, &str, &[PgPrivilege])],
    sequence: &[(&str, &[PgPrivilege])],
) -> LiveSchema {
    let mut live = common::make_live_schema(vec![posts_table()]);
    let mut privileges = TablePrivileges::default();
    for (role, held_privileges) in table {
        privileges
            .table
            .insert(role.to_string(), held(held_privileges));
    }
    for (column, role, held_privileges) in columns {
        privileges
            .columns
            .entry(column.to_string())
            .or_default()
            .insert(role.to_string(), held(held_privileges));
    }
    privileges.sequences.insert(
        "id".to_string(),
        SequencePrivileges {
            name: "posts_id_seq".to_string(),
            roles: sequence
                .iter()
                .map(|(role, privileges)| (role.to_string(), held(privileges)))
                .collect(),
        },
    );
    live.privileges = Some(LivePrivileges {
        roles: vec!["anon".to_string(), "authenticated".to_string()],
        maintain: false,
        tables: [(TableName::new("posts"), privileges)]
            .into_iter()
            .collect(),
        schema_usage: [(
            "public".to_string(),
            ["anon".to_string(), "authenticated".to_string()]
                .into_iter()
                .collect(),
        )]
        .into_iter()
        .collect(),
        default_schema: "public".to_string(),
    });
    live
}

const ROLES: &str = "roles    = [anon, authenticated]";

fn privilege_changes(live: &LiveSchema, target: &SchemaIr) -> Vec<Change> {
    SchemaDiff::compute(live, target, DatabaseProvider::Postgres)
        .into_iter()
        .filter(|change| {
            matches!(
                change,
                Change::PrivilegesChanged { .. } | Change::SchemaUsageGranted { .. }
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

fn only_change(live: &LiveSchema, target: &SchemaIr) -> Change {
    let changes = privilege_changes(live, target);
    assert_eq!(changes.len(), 1, "{changes:?}");
    changes.into_iter().next().unwrap()
}

#[test]
fn a_new_table_loses_the_default_privileges_before_its_grants() {
    let target = schema(
        ROLES,
        r#"@@grant([Select], to: [anon, authenticated])
  @@grant([Insert, Delete], to: [authenticated])
  @@grant([Update], to: [authenticated], fields: [body, title])"#,
    );
    let live = LiveSchema::default();
    let change = only_change(&live, &target);
    assert!(matches!(
        &change,
        Change::PrivilegesChanged { from: None, .. }
    ));
    assert_eq!(change.risk(), ChangeRisk::Safe);
    assert_eq!(
        sql(&target, &live, &change),
        [
            r#"REVOKE ALL ON TABLE "posts" FROM "anon", "authenticated""#,
            r#"REVOKE ALL ON SEQUENCE "posts_id_seq" FROM "anon", "authenticated""#,
            r#"GRANT SELECT ON TABLE "posts" TO "anon""#,
            r#"GRANT SELECT, INSERT, DELETE ON TABLE "posts" TO "authenticated""#,
            r#"GRANT UPDATE ("content", "title") ON TABLE "posts" TO "authenticated""#,
            r#"GRANT USAGE ON SEQUENCE "posts_id_seq" TO "authenticated""#,
        ]
    );
    assert_eq!(
        change.describe().annotation,
        "REVOKE ALL FROM anon, authenticated, GRANT SELECT TO anon, GRANT SELECT, INSERT, \
         DELETE TO authenticated, GRANT UPDATE (content, title) TO authenticated, GRANT USAGE \
         ON SEQUENCE posts_id_seq TO authenticated (safe)"
    );
    assert!(
        reversal(&target, &live, &change).is_empty(),
        "dropping the new table takes its privileges with it"
    );

    let ordered = order_changes_for_apply(
        &SchemaDiff::compute(&live, &target, DatabaseProvider::Postgres),
        &live,
    );
    assert!(matches!(ordered[0], Change::NewTable(_)), "{ordered:?}");
    assert!(
        matches!(ordered.last().unwrap(), Change::PrivilegesChanged { .. }),
        "{ordered:?}"
    );
}

#[test]
fn a_table_without_grants_gives_the_roles_nothing() {
    let target = schema(ROLES, "");
    let live = LiveSchema::default();
    assert_eq!(
        sql(&target, &live, &only_change(&live, &target)),
        [
            r#"REVOKE ALL ON TABLE "posts" FROM "anon", "authenticated""#,
            r#"REVOKE ALL ON SEQUENCE "posts_id_seq" FROM "anon", "authenticated""#,
        ]
    );
}

#[test]
fn without_roles_privileges_are_not_compared() {
    let target = schema("", "");
    let live = live_with(
        &[("anon", &[Select, Insert, Delete])],
        &[],
        &[("anon", &[Usage])],
    );
    assert!(privilege_changes(&live, &target).is_empty());
    assert!(privilege_changes(&LiveSchema::default(), &target).is_empty());
}

#[test]
fn existing_tables_need_the_inspected_privileges() {
    let target = schema(ROLES, "@@grant([Select], to: [anon])");
    let live = common::make_live_schema(vec![posts_table()]);
    assert!(privilege_changes(&live, &target).is_empty());
}

#[test]
fn matching_privileges_change_nothing() {
    let target = schema(
        ROLES,
        r#"@@grant([Select], to: [anon])
  @@grant([All], to: [authenticated])"#,
    );
    let all = [
        Select, Insert, Update, Delete, Truncate, References, Trigger,
    ];
    let live = live_with(
        &[("anon", &[Select]), ("authenticated", &all)],
        &[("title", "authenticated", &[Update])],
        &[("authenticated", &[Usage])],
    );
    assert!(
        privilege_changes(&live, &target).is_empty(),
        "a column privilege the table one covers does not count"
    );

    let mut on_17 = live.clone();
    on_17.privileges.as_mut().unwrap().maintain = true;
    let change = only_change(&on_17, &target);
    assert_eq!(
        sql(&target, &on_17, &change),
        [r#"GRANT MAINTAIN ON TABLE "posts" TO "authenticated""#]
    );
}

#[test]
fn revokes_run_before_grants_and_are_destructive() {
    let target = schema(
        ROLES,
        r#"@@grant([Select, Insert], to: [authenticated])
  @@grant([Update], to: [authenticated], fields: [title])"#,
    );
    let live = live_with(
        &[
            ("anon", &[Select, Insert, Update, Delete]),
            ("authenticated", &[Select, Update]),
        ],
        &[],
        &[("anon", &[Usage, Select, Update])],
    );
    let change = only_change(&live, &target);
    assert_eq!(change.risk(), ChangeRisk::Destructive);
    assert_eq!(
        sql(&target, &live, &change),
        [
            r#"REVOKE SELECT, INSERT, UPDATE, DELETE ON TABLE "posts" FROM "anon""#,
            r#"REVOKE UPDATE ON TABLE "posts" FROM "authenticated""#,
            r#"REVOKE SELECT, UPDATE, USAGE ON SEQUENCE "posts_id_seq" FROM "anon""#,
            r#"GRANT INSERT ON TABLE "posts" TO "authenticated""#,
            r#"GRANT UPDATE ("title") ON TABLE "posts" TO "authenticated""#,
            r#"GRANT USAGE ON SEQUENCE "posts_id_seq" TO "authenticated""#,
        ],
        "the table REVOKE takes UPDATE off every column, so the column GRANT follows it"
    );
    assert!(
        change
            .describe()
            .annotation
            .ends_with("(destructive — the roles lose these privileges)")
    );
    assert_eq!(
        reversal(&target, &live, &change),
        [
            r#"REVOKE INSERT ON TABLE "posts" FROM "authenticated""#,
            r#"REVOKE USAGE ON SEQUENCE "posts_id_seq" FROM "authenticated""#,
            r#"GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE "posts" TO "anon""#,
            r#"GRANT UPDATE ON TABLE "posts" TO "authenticated""#,
            r#"GRANT SELECT, UPDATE, USAGE ON SEQUENCE "posts_id_seq" TO "anon""#,
        ],
        "the table UPDATE given back covers the column one"
    );
}

#[test]
fn only_granting_is_safe() {
    let target = schema(ROLES, "@@grant([Select, Insert], to: [anon])");
    let live = live_with(&[("anon", &[Select])], &[], &[]);
    let change = only_change(&live, &target);
    assert_eq!(change.risk(), ChangeRisk::Safe);
    assert_eq!(
        sql(&target, &live, &change),
        [
            r#"GRANT INSERT ON TABLE "posts" TO "anon""#,
            r#"GRANT USAGE ON SEQUENCE "posts_id_seq" TO "anon""#,
        ]
    );
}

#[test]
fn a_grant_option_is_revoked_and_restored() {
    let target = schema(ROLES, "@@grant([Select], to: [anon])");
    let mut live = live_with(&[("anon", &[Select])], &[("title", "anon", &[Update])], &[]);
    let privileges = live.privileges.as_mut().unwrap();
    let posts = privileges.tables.get_mut(&TableName::new("posts")).unwrap();
    posts
        .table
        .get_mut("anon")
        .unwrap()
        .grantable
        .insert(Select);
    posts
        .columns
        .get_mut("title")
        .unwrap()
        .get_mut("anon")
        .unwrap()
        .grantable
        .insert(Update);

    let change = only_change(&live, &target);
    assert_eq!(change.risk(), ChangeRisk::Destructive);
    assert_eq!(
        sql(&target, &live, &change),
        [
            r#"REVOKE GRANT OPTION FOR SELECT ON TABLE "posts" FROM "anon""#,
            r#"REVOKE UPDATE ("title") ON TABLE "posts" FROM "anon""#,
        ]
    );
    assert_eq!(
        reversal(&target, &live, &change),
        [
            r#"GRANT SELECT ON TABLE "posts" TO "anon" WITH GRANT OPTION"#,
            r#"GRANT UPDATE ("title") ON TABLE "posts" TO "anon" WITH GRANT OPTION"#,
        ]
    );
}

#[test]
fn dropped_columns_are_left_out_and_public_is_the_keyword() {
    let target = common::parse(
        r#"datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
  roles    = [public, "ops-team"]
}

model Post {
  id    Int    @id
  title String
  @@map("posts")
  @@grant([Select], to: [public, "ops-team"])
}"#,
    )
    .unwrap();
    let mut live = live_with(&[], &[("content", "public", &[Update])], &[]);
    let privileges = live.privileges.as_mut().unwrap();
    privileges.roles = vec!["public".to_string(), "ops-team".to_string()];
    privileges.schema_usage.insert(
        "public".to_string(),
        BTreeSet::from(["public".to_string(), "ops-team".to_string()]),
    );
    let change = only_change(&live, &target);
    assert_eq!(
        sql(&target, &live, &change),
        [r#"GRANT SELECT ON TABLE "posts" TO "ops-team", PUBLIC"#]
    );
}

#[test]
fn serial_columns_added_to_a_table_get_their_sequence_cleared() {
    let target = schema(
        ROLES,
        r#"seq   Int    @default(autoincrement())
  @@grant([Insert], to: [authenticated])"#,
    );
    let live = live_with(
        &[("authenticated", &[Insert])],
        &[],
        &[("authenticated", &[Usage])],
    );
    let changes = SchemaDiff::compute(&live, &target, DatabaseProvider::Postgres);
    let ordered = order_changes_for_apply(&changes, &live);
    let added = ordered
        .iter()
        .position(|c| matches!(c, Change::AddedColumn { .. }))
        .unwrap();
    let privileges = ordered
        .iter()
        .position(|c| matches!(c, Change::PrivilegesChanged { .. }))
        .unwrap();
    assert!(added < privileges, "{ordered:?}");
    let change = &ordered[privileges];
    assert_eq!(change.risk(), ChangeRisk::Safe);
    assert_eq!(
        sql(&target, &live, change),
        [
            r#"REVOKE ALL ON SEQUENCE "posts_seq_seq" FROM "anon", "authenticated""#,
            r#"GRANT USAGE ON SEQUENCE "posts_seq_seq" TO "authenticated""#,
        ]
    );
}

#[test]
fn a_new_sequence_is_named_as_postgres_names_a_serial_one() {
    let table = "a_table_name_long_enough_to_be_cut_down_first";
    let target = common::parse(&format!(
        r#"datasource db {{
  provider = "postgresql"
  url      = env("DATABASE_URL")
  roles    = [anon]
}}

model T {{
  identifierOfTheRow Int @id @default(autoincrement()) @map("identifier_of_the_row")
  @@map("{table}")
}}"#
    ))
    .unwrap();
    let live = LiveSchema::default();
    let statements = sql(&target, &live, &only_change(&live, &target));
    assert_eq!(
        statements[1],
        r#"REVOKE ALL ON SEQUENCE "a_table_name_long_enough_to_be_cut_do_identifier_of_the_row_seq" FROM "anon""#
    );
    assert_eq!(
        "a_table_name_long_enough_to_be_cut_do_identifier_of_the_row_seq".len(),
        63
    );
}

#[test]
fn a_role_without_usage_on_the_schema_receives_it() {
    let target = common::parse(
        r#"datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
  schemas  = ["app", "public"]
  roles    = [anon, authenticated]
}

model Account {
  id Int @id
  @@schema("app")
  @@grant([Select], to: [authenticated])
}

model Note {
  id Int @id
  @@schema("public")
  @@grant([Select], to: [anon, authenticated])
}"#,
    )
    .unwrap();
    let live = LiveSchema {
        privileges: Some(LivePrivileges {
            roles: vec!["anon".to_string(), "authenticated".to_string()],
            schema_usage: [(
                "public".to_string(),
                BTreeSet::from(["anon".to_string(), "authenticated".to_string()]),
            )]
            .into_iter()
            .collect(),
            default_schema: "public".to_string(),
            ..LivePrivileges::default()
        }),
        ..LiveSchema::default()
    };
    let changes = privilege_changes(&live, &target);
    let usage: Vec<&Change> = changes
        .iter()
        .filter(|c| matches!(c, Change::SchemaUsageGranted { .. }))
        .collect();
    assert_eq!(usage.len(), 1, "{changes:?}");
    assert!(
        matches!(usage[0], Change::SchemaUsageGranted { schema, roles } if schema == "app" && roles == &["authenticated"])
    );
    assert_eq!(usage[0].risk(), ChangeRisk::Safe);
    assert_eq!(
        sql(&target, &live, usage[0]),
        [r#"GRANT USAGE ON SCHEMA "app" TO "authenticated""#]
    );
    assert_eq!(
        reversal(&target, &live, usage[0]),
        [r#"REVOKE USAGE ON SCHEMA "app" FROM "authenticated""#]
    );
    let qualified = changes
        .iter()
        .find_map(|c| match c {
            Change::PrivilegesChanged { table, .. } if table.schema() == Some("app") => {
                Some(sql(&target, &live, c))
            }
            _ => None,
        })
        .unwrap();
    assert_eq!(
        qualified,
        [
            r#"REVOKE ALL ON TABLE "app"."Account" FROM "anon", "authenticated""#,
            r#"GRANT SELECT ON TABLE "app"."Account" TO "authenticated""#,
        ]
    );
}

#[test]
fn join_tables_get_the_privileges_both_sides_share() {
    let target = common::parse(
        r#"datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
  roles    = [anon, authenticated]
}

model Post {
  id   Int   @id
  tags Tag[]
  @@grant([Select, Insert, Delete], to: [authenticated])
  @@grant([Select], to: [anon])
}

model Tag {
  id    Int    @id
  posts Post[]
  @@grant([All], to: [authenticated])
}"#,
    )
    .unwrap();
    let live = LiveSchema::default();
    let join = privilege_changes(&live, &target)
        .into_iter()
        .find(
            |c| matches!(c, Change::PrivilegesChanged { table, .. } if table.name == "_PostToTag"),
        )
        .unwrap();
    assert_eq!(
        sql(&target, &live, &join),
        [
            r#"REVOKE ALL ON TABLE "_PostToTag" FROM "anon", "authenticated""#,
            r#"GRANT SELECT, INSERT, DELETE ON TABLE "_PostToTag" TO "authenticated""#,
        ]
    );
}

#[test]
fn migrations_from_the_schema_grant_after_every_table() {
    let target = common::parse(
        r#"datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
  schemas  = ["app"]
  roles    = [authenticated]
}

model Account {
  id Int @id @default(autoincrement())
  @@schema("app")
  @@grant([Insert], to: [authenticated])
}"#,
    )
    .unwrap();
    let statements = DdlGenerator::new(DatabaseProvider::Postgres)
        .generate_create_tables(&target)
        .unwrap();
    let first_privilege = statements
        .iter()
        .position(|sql| sql.starts_with("REVOKE"))
        .unwrap();
    assert!(
        statements[..first_privilege]
            .iter()
            .any(|sql| sql.starts_with("CREATE TABLE"))
    );
    assert_eq!(
        &statements[first_privilege..],
        [
            r#"REVOKE ALL ON TABLE "app"."Account" FROM "authenticated""#,
            r#"REVOKE ALL ON SEQUENCE "app"."Account_id_seq" FROM "authenticated""#,
            r#"GRANT INSERT ON TABLE "app"."Account" TO "authenticated""#,
            r#"GRANT USAGE ON SEQUENCE "app"."Account_id_seq" TO "authenticated""#,
            r#"GRANT USAGE ON SCHEMA "app" TO "authenticated""#,
        ]
    );
}

#[test]
fn only_postgres_compares_privileges() {
    let target = schema(ROLES, "@@grant([Select], to: [anon])");
    for provider in [DatabaseProvider::Mysql, DatabaseProvider::Sqlite] {
        let changes = SchemaDiff::compute(&LiveSchema::default(), &target, provider);
        assert!(
            !changes.iter().any(|c| matches!(
                c,
                Change::PrivilegesChanged { .. } | Change::SchemaUsageGranted { .. }
            )),
            "{provider:?}: {changes:?}"
        );
    }
}

#[test]
fn db_pull_writes_the_roles_and_their_grants_and_pushes_back_unchanged() {
    let all = [
        Select, Insert, Update, Delete, Truncate, References, Trigger,
    ];
    let live = {
        let mut live = live_with(
            &[("anon", &[Select]), ("authenticated", &all)],
            &[
                ("title", "anon", &[Update]),
                ("content", "anon", &[Update]),
                ("title", "authenticated", &[Update]),
            ],
            &[("authenticated", &[Usage])],
        );
        let privileges = live.privileges.as_mut().unwrap();
        privileges.roles = vec!["anon".to_string(), "authenticated".to_string()];
        let posts = privileges
            .tables
            .remove(&TableName::new("posts"))
            .unwrap()
            .normalized();
        privileges.tables.insert(TableName::new("posts"), posts);
        live
    };

    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");
    assert!(
        out.contains("  roles    = [anon, authenticated]\n"),
        "{out}"
    );
    let start = out.find("@@map(\"posts\")").unwrap();
    let end = out[start..].find('}').unwrap() + start;
    assert_eq!(
        &out[start..end],
        r#"@@map("posts")
  @@grant([Select], to: [anon])
  @@grant([All], to: [authenticated])
  @@grant([Update], to: [anon], fields: [content, title])
"#
    );

    let pulled = common::parse(&out).unwrap();
    let changes = privilege_changes(&live, &pulled);
    assert!(
        changes.is_empty(),
        "the pulled schema must match: {changes:?}"
    );
}

#[test]
fn db_pull_without_roles_writes_no_grant() {
    let mut live = live_with(&[("anon", &[Select])], &[], &[]);
    live.privileges = None;
    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");
    assert!(!out.contains("roles") && !out.contains("@@grant"), "{out}");
}

#[test]
fn normalized_privileges_drop_what_the_table_covers() {
    let privileges = TablePrivileges {
        table: BTreeMap::from([("anon".to_string(), held(&[Select, Update]))]),
        columns: BTreeMap::from([(
            "title".to_string(),
            BTreeMap::from([("anon".to_string(), held(&[Update, References]))]),
        )]),
        sequences: BTreeMap::new(),
    }
    .normalized();
    assert_eq!(
        privileges.columns["title"]["anon"].granted,
        BTreeSet::from([References])
    );
}

#[test]
fn manage_default_privileges_revokes_what_the_roles_receive_by_default() {
    let defaults = DefaultPrivileges {
        schema: "public".to_string(),
        objects: "TABLES".to_string(),
        roles: BTreeMap::from([
            (
                "anon".to_string(),
                BTreeSet::from(["INSERT".to_string(), "SELECT".to_string()]),
            ),
            (
                "authenticated".to_string(),
                BTreeSet::from(["SELECT".to_string()]),
            ),
        ]),
    };
    let mut live = common::make_live_schema(vec![]);
    live.default_privileges = vec![defaults.clone()];
    let revoked = |target: &SchemaIr| -> Vec<Change> {
        SchemaDiff::compute(&live, target, DatabaseProvider::Postgres)
            .into_iter()
            .filter(|change| matches!(change, Change::DefaultPrivilegesRevoked { .. }))
            .collect()
    };

    assert!(revoked(&schema(ROLES, "")).is_empty());
    let target = schema(&format!("{ROLES}\n  manage_default_privileges = true"), "");
    let changes = revoked(&target);
    assert!(
        matches!(&changes[..], [Change::DefaultPrivilegesRevoked { from }] if *from == defaults),
        "{changes:?}"
    );
    assert_eq!(changes[0].risk(), ChangeRisk::Safe);
    assert_eq!(
        sql(&target, &live, &changes[0]),
        [
            r#"ALTER DEFAULT PRIVILEGES IN SCHEMA "public" REVOKE ALL ON TABLES FROM "anon", "authenticated""#
        ]
    );
    assert_eq!(
        reversal(&target, &live, &changes[0]),
        [
            r#"ALTER DEFAULT PRIVILEGES IN SCHEMA "public" GRANT INSERT, SELECT ON TABLES TO "anon""#,
            r#"ALTER DEFAULT PRIVILEGES IN SCHEMA "public" GRANT SELECT ON TABLES TO "authenticated""#,
        ]
    );
}
