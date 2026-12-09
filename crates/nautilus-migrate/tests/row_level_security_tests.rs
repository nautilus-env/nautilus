//! `@@rls`: the DDL that turns PostgreSQL row-level security on and off, the
//! diff that compares it, the plan and its reversal, and what `db pull` writes.

mod common;

use nautilus_core::TableName;
use nautilus_migrate::live::{LiveColumn, LiveSchema, LiveTable};
use nautilus_migrate::{
    ApplyPlan, Change, ChangeRisk, DatabaseProvider, DdlGenerator, DiffApplier, SchemaDiff,
    serialize_live_schema,
};
use nautilus_schema::ir::{RowLevelSecurity, SchemaIr};

const OFF: RowLevelSecurity = RowLevelSecurity {
    enabled: false,
    force: false,
};
const ON: RowLevelSecurity = RowLevelSecurity {
    enabled: true,
    force: false,
};
const FORCED: RowLevelSecurity = RowLevelSecurity {
    enabled: true,
    force: true,
};
const FORCED_OFF: RowLevelSecurity = RowLevelSecurity {
    enabled: false,
    force: true,
};

fn posts_schema(attributes: &str) -> SchemaIr {
    common::parse(&format!(
        r#"datasource db {{
  provider = "postgresql"
  url      = env("DATABASE_URL")
}}

model Post {{
  id Int @id
  {attributes}
  @@map("posts")
}}"#
    ))
    .unwrap()
}

fn table(name: &str) -> LiveTable {
    LiveTable {
        name: TableName::new(name),
        columns: vec![LiveColumn {
            name: "id".to_string(),
            col_type: "integer".to_string(),
            nullable: false,
            default_value: None,
            generated_expr: None,
            computed_kind: None,
            check_expr: None,
            auto_increment: false,
            self_updating: false,
        }],
        primary_key: vec!["id".to_string()],
        indexes: vec![],
        check_constraints: vec![],
        foreign_keys: vec![],
    }
}

fn live_posts(rls: RowLevelSecurity) -> LiveSchema {
    let mut live = common::make_live_schema(vec![table("posts")]);
    if rls != OFF {
        live.row_level_security.insert(TableName::new("posts"), rls);
    }
    live
}

fn rls_changes(live: &LiveSchema, target: &SchemaIr, provider: DatabaseProvider) -> Vec<Change> {
    SchemaDiff::compute(live, target, provider)
        .into_iter()
        .filter(|change| matches!(change, Change::RowLevelSecurityChanged { .. }))
        .collect()
}

#[test]
fn a_new_table_turns_rls_on_right_after_create_table() {
    let target = posts_schema("@@rls(force: true)");
    let statements = DdlGenerator::new(DatabaseProvider::Postgres)
        .generate_create_tables(&target)
        .unwrap();
    let create = statements
        .iter()
        .position(|sql| sql.starts_with("CREATE TABLE"))
        .expect("CREATE TABLE");
    assert_eq!(
        &statements[create + 1..],
        [
            r#"ALTER TABLE "posts" ENABLE ROW LEVEL SECURITY"#,
            r#"ALTER TABLE "posts" FORCE ROW LEVEL SECURITY"#,
        ]
    );

    let live = LiveSchema::default();
    let changes = SchemaDiff::compute(&live, &target, DatabaseProvider::Postgres);
    let [change @ Change::NewTable(_)] = changes.as_slice() else {
        panic!("expected one NewTable, got {changes:?}");
    };
    assert_eq!(
        change.describe().annotation,
        "CREATE TABLE, ENABLE, FORCE ROW LEVEL SECURITY (safe)"
    );
    let ddl = DdlGenerator::new(DatabaseProvider::Postgres);
    let plan = DiffApplier::new(DatabaseProvider::Postgres, &ddl, &target, &live)
        .plan_for(change)
        .unwrap();
    let statements = ApplyPlan::from_changes(DatabaseProvider::Postgres, vec![plan])
        .statements()
        .to_vec();
    assert!(statements[0].starts_with("CREATE TABLE"), "{statements:?}");
    assert_eq!(
        statements[1..],
        [
            r#"ALTER TABLE "posts" ENABLE ROW LEVEL SECURITY"#,
            r#"ALTER TABLE "posts" FORCE ROW LEVEL SECURITY"#,
        ]
    );
}

#[test]
fn a_new_table_without_rls_or_with_rls_off_gets_no_alter() {
    for attribute in ["", "@@rls(false)"] {
        let statements = DdlGenerator::new(DatabaseProvider::Postgres)
            .generate_create_tables(&posts_schema(attribute))
            .unwrap();
        assert!(
            statements.iter().all(|sql| !sql.contains("ROW LEVEL")),
            "{attribute}: {statements:?}"
        );
        let changes = SchemaDiff::compute(
            &LiveSchema::default(),
            &posts_schema(attribute),
            DatabaseProvider::Postgres,
        );
        assert_eq!(changes[0].describe().annotation, "CREATE TABLE (safe)");
    }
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
  @@rls
  @@schema("app")
  @@map("posts")
}"#,
    )
    .unwrap();
    let statements = DdlGenerator::new(DatabaseProvider::Postgres)
        .generate_create_tables(&target)
        .unwrap();
    assert!(
        statements.contains(&r#"ALTER TABLE "app"."posts" ENABLE ROW LEVEL SECURITY"#.to_string()),
        "{statements:?}"
    );
}

#[test]
fn the_diff_compares_only_a_declared_rls() {
    for (live, attribute, expected) in [
        (OFF, "", None),
        (ON, "", None),
        (FORCED, "", None),
        (OFF, "@@rls", Some((OFF, ON))),
        (ON, "@@rls", None),
        (FORCED, "@@rls", Some((FORCED, ON))),
        (FORCED_OFF, "@@rls", Some((FORCED_OFF, ON))),
        (OFF, "@@rls(force: true)", Some((OFF, FORCED))),
        (ON, "@@rls(force: true)", Some((ON, FORCED))),
        (FORCED, "@@rls(force: true)", None),
        (OFF, "@@rls(false)", None),
        (ON, "@@rls(false)", Some((ON, OFF))),
        (FORCED, "@@rls(false)", Some((FORCED, OFF))),
        (FORCED_OFF, "@@rls(false)", Some((FORCED_OFF, OFF))),
    ] {
        let changes = rls_changes(
            &live_posts(live),
            &posts_schema(attribute),
            DatabaseProvider::Postgres,
        );
        let found = match changes.as_slice() {
            [] => None,
            [Change::RowLevelSecurityChanged { table, from, to }] => {
                assert_eq!(table, &TableName::new("posts"));
                Some((*from, *to))
            }
            other => panic!("{live:?} {attribute}: {other:?}"),
        };
        assert_eq!(found, expected, "{live:?} {attribute}");
    }
}

#[test]
fn other_providers_never_compare_rls() {
    let target = posts_schema("@@rls(force: true)");
    for provider in [DatabaseProvider::Mysql, DatabaseProvider::Sqlite] {
        assert!(rls_changes(&live_posts(OFF), &target, provider).is_empty());
        let statements = DdlGenerator::new(provider)
            .generate_create_tables(&target)
            .unwrap();
        assert!(
            statements.iter().all(|sql| !sql.contains("ROW LEVEL")),
            "{provider:?}: {statements:?}"
        );
    }
}

#[test]
fn weakening_rls_is_destructive() {
    let change = |from, to| Change::RowLevelSecurityChanged {
        table: TableName::new("posts"),
        from,
        to,
    };
    for (from, to, risk, annotation) in [
        (
            OFF,
            ON,
            ChangeRisk::Safe,
            "ENABLE ROW LEVEL SECURITY (safe)",
        ),
        (
            OFF,
            FORCED,
            ChangeRisk::Safe,
            "ENABLE, FORCE ROW LEVEL SECURITY (safe)",
        ),
        (
            ON,
            FORCED,
            ChangeRisk::Safe,
            "FORCE ROW LEVEL SECURITY (safe)",
        ),
        (
            FORCED_OFF,
            OFF,
            ChangeRisk::Safe,
            "NO FORCE ROW LEVEL SECURITY (safe)",
        ),
        (
            FORCED_OFF,
            ON,
            ChangeRisk::Safe,
            "ENABLE, NO FORCE ROW LEVEL SECURITY (safe)",
        ),
        (
            ON,
            OFF,
            ChangeRisk::Destructive,
            "DISABLE ROW LEVEL SECURITY (destructive — policies stop filtering the rows)",
        ),
        (
            FORCED,
            OFF,
            ChangeRisk::Destructive,
            "DISABLE, NO FORCE ROW LEVEL SECURITY (destructive — policies stop filtering the rows)",
        ),
        (
            FORCED,
            ON,
            ChangeRisk::Destructive,
            "NO FORCE ROW LEVEL SECURITY (destructive — the table owner bypasses the policies)",
        ),
    ] {
        let change = change(from, to);
        assert_eq!(change.risk(), risk, "{from:?} -> {to:?}");
        let description = change.describe();
        assert_eq!(description.sigil, "~");
        assert_eq!(description.subject, "posts");
        assert_eq!(description.annotation, annotation);
    }
}

#[test]
fn the_plan_and_its_reversal_restore_the_previous_setting() {
    let target = posts_schema("@@rls");
    let live = live_posts(FORCED);
    let ddl = DdlGenerator::new(DatabaseProvider::Postgres);
    let applier = DiffApplier::new(DatabaseProvider::Postgres, &ddl, &target, &live);
    let change = Change::RowLevelSecurityChanged {
        table: TableName::new("posts"),
        from: FORCED,
        to: ON,
    };
    assert_eq!(
        applier.sql_for(&change).unwrap(),
        [r#"ALTER TABLE "posts" NO FORCE ROW LEVEL SECURITY"#]
    );
    let reversal = |change: &Change| {
        let plan = ApplyPlan::from_changes(
            DatabaseProvider::Postgres,
            vec![applier.plan_for(change).unwrap()],
        );
        let reversal = plan.changes()[0].reversal();
        assert!(reversal.is_automatic());
        reversal.statements().to_vec()
    };
    assert_eq!(
        reversal(&change),
        [r#"ALTER TABLE "posts" FORCE ROW LEVEL SECURITY"#]
    );

    let change = Change::RowLevelSecurityChanged {
        table: TableName::new("posts"),
        from: FORCED,
        to: OFF,
    };
    assert_eq!(
        applier.sql_for(&change).unwrap(),
        [
            r#"ALTER TABLE "posts" DISABLE ROW LEVEL SECURITY"#,
            r#"ALTER TABLE "posts" NO FORCE ROW LEVEL SECURITY"#,
        ]
    );
    assert_eq!(
        reversal(&change),
        [
            r#"ALTER TABLE "posts" ENABLE ROW LEVEL SECURITY"#,
            r#"ALTER TABLE "posts" FORCE ROW LEVEL SECURITY"#,
        ]
    );
}

#[test]
fn db_pull_writes_rls_only_when_it_is_on() {
    let mut live = common::make_live_schema(vec![
        table("posts"),
        table("secrets"),
        table("plain"),
        table("forced_off"),
    ]);
    live.row_level_security.insert(TableName::new("posts"), ON);
    live.row_level_security
        .insert(TableName::new("secrets"), FORCED);
    live.row_level_security
        .insert(TableName::new("forced_off"), FORCED_OFF);

    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");
    let block = |name: &str| {
        let start = out
            .find(&format!("@@map(\"{name}\")"))
            .unwrap_or_else(|| panic!("no {name}:\n{out}"));
        let end = out[start..].find('}').unwrap() + start;
        out[start..end].to_string()
    };
    assert!(block("posts").contains("  @@rls\n"), "{out}");
    assert!(block("secrets").contains("  @@rls(force: true)\n"), "{out}");
    assert!(!block("plain").contains("@@rls"), "{out}");
    assert!(!block("forced_off").contains("@@rls"), "{out}");

    let pulled = common::parse(&out).unwrap();
    let changes = rls_changes(&live, &pulled, DatabaseProvider::Postgres);
    assert!(
        changes.is_empty(),
        "the pulled schema must match: {changes:?}"
    );
}
