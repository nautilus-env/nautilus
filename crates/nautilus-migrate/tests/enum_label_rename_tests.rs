//! `--rename-enum-label`: which renames take effect on each provider, the live
//! schema the rest of the diff then sees, and the SQL in both directions.

mod common;

use nautilus_core::TableName;
use nautilus_migrate::live::{LiveColumn, LiveSchema, LiveTable};
use nautilus_migrate::{
    ApplyPlan, Change, DatabaseProvider, DdlGenerator, DiffApplier, EnumLabelRename,
    RenameDestination, SchemaDiff, StrayEnumLabels, order_changes_for_apply,
    plan_enum_label_renames, unrenamed_stray_labels, validate_enum_label_renames,
};
use nautilus_schema::ir::SchemaIr;

fn schema(provider: &str, label: &str) -> SchemaIr {
    let tags = if provider == "postgresql" {
        "Status[]"
    } else {
        "Status[] @store(json)"
    };
    common::parse(&format!(
        r#"datasource db {{
  provider = "{provider}"
  url      = env("DATABASE_URL")
}}

enum Status {{
  ACTIVE @map("{label}")
  DONE
}}

model T {{
  id   Int      @id
  s    Status   @default(ACTIVE)
  tags {tags}
}}
"#
    ))
    .expect("schema")
}

fn column(name: &str, col_type: &str, nullable: bool, default: Option<&str>) -> LiveColumn {
    LiveColumn {
        name: name.to_owned(),
        col_type: col_type.to_owned(),
        nullable,
        default_value: default.map(str::to_owned),
        generated_expr: None,
        computed_kind: None,
        check_expr: None,
        auto_increment: false,
        self_updating: false,
    }
}

fn live(columns: Vec<LiveColumn>) -> LiveSchema {
    common::make_live_schema(vec![LiveTable {
        name: TableName::new("T"),
        columns,
        primary_key: vec!["id".to_owned()],
        indexes: Vec::new(),
        check_constraints: Vec::new(),
        foreign_keys: Vec::new(),
    }])
}

fn rename(spec: &str) -> EnumLabelRename {
    spec.parse().expect("rename spec")
}

fn stray(column: &str, labels: &[&str]) -> StrayEnumLabels {
    StrayEnumLabels {
        table: TableName::new("T"),
        column: column.to_owned(),
        enum_name: "Status".to_owned(),
        labels: labels.iter().map(|l| (*l).to_owned()).collect(),
        new_labels: Vec::new(),
    }
}

fn sql_both_ways(
    provider: DatabaseProvider,
    target: &SchemaIr,
    live: &LiveSchema,
    changes: &[Change],
) -> (Vec<String>, Vec<String>) {
    let ddl = DdlGenerator::new(provider);
    let applier = DiffApplier::new(provider, &ddl, target, live);
    let migration = ApplyPlan::for_changes(provider, &applier, live, changes)
        .expect("plan")
        .into_migration("rename".to_owned());
    (migration.up_sql, migration.down_sql)
}

#[test]
fn validation_names_the_rename_and_the_reason() {
    let target = schema("sqlite", "is_active");
    validate_enum_label_renames(&[rename("Status.active=is_active")], &target).unwrap();

    for (spec, reason) in [
        ("Mood.a=b", "declares no enum Mood"),
        ("Status.active=gone", "\"gone\" is not a label of Status"),
        (
            "Status.DONE=is_active",
            "\"DONE\" is still a label of Status",
        ),
    ] {
        let error = validate_enum_label_renames(&[rename(spec)], &target)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(&format!("--rename-enum-label {spec}")),
            "{error}"
        );
        assert!(error.contains(reason), "{error}");
    }

    let twice = validate_enum_label_renames(
        &[rename("Status.a=is_active"), rename("Status.a=DONE")],
        &target,
    )
    .unwrap_err();
    assert!(twice.to_string().contains("renamed twice"), "{twice}");
    let onto_one = validate_enum_label_renames(
        &[rename("Status.a=is_active"), rename("Status.b=is_active")],
        &target,
    )
    .unwrap_err();
    assert!(
        onto_one.to_string().contains("two labels are renamed to"),
        "{onto_one}"
    );
}

#[test]
fn a_rename_accounts_for_the_stray_label_it_names() {
    let found = [stray("s", &["active", "old"])];
    let left = unrenamed_stray_labels(&found, &[rename("Status.active=is_active")]);
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].labels, ["old"]);
    assert!(
        unrenamed_stray_labels(
            &found,
            &[rename("Status.active=is_active"), rename("Status.old=DONE")]
        )
        .is_empty()
    );
}

#[test]
fn postgres_renames_the_type_label_and_leaves_no_other_change() {
    let provider = DatabaseProvider::Postgres;
    let target = schema("postgresql", "is_active");
    let db_name = target.enums["Status"].db_name.clone();
    let mut inspected = live(vec![
        column("id", "integer", false, None),
        column("s", &db_name, false, Some(&format!("'active'::{db_name}"))),
        column("tags", &format!("{db_name}[]"), true, None),
    ]);
    inspected
        .enums
        .insert(db_name.clone(), vec!["active".into(), "DONE".into()]);

    let renames = [rename("Status.active=is_active")];
    let plan = plan_enum_label_renames(
        &inspected,
        &target,
        provider,
        &renames,
        &[],
        RenameDestination::InspectedDatabase,
    );
    assert_eq!(plan.live.enums[&db_name], ["is_active", "DONE"]);
    assert!(
        SchemaDiff::compute(&plan.live, &target, provider).is_empty(),
        "{:?}",
        SchemaDiff::compute(&plan.live, &target, provider)
    );

    let (up, down) = sql_both_ways(provider, &target, &plan.live, &plan.changes);
    let quoted = provider.quote_identifier(&db_name);
    assert_eq!(
        up,
        [format!(
            "ALTER TYPE {quoted} RENAME VALUE 'active' TO 'is_active'"
        )]
    );
    assert_eq!(
        down,
        [format!(
            "ALTER TYPE {quoted} RENAME VALUE 'is_active' TO 'active'"
        )]
    );

    let again = plan_enum_label_renames(
        &plan.live,
        &target,
        provider,
        &renames,
        &[],
        RenameDestination::InspectedDatabase,
    );
    assert!(again.changes.is_empty(), "{:?}", again.changes);
}

#[test]
fn mysql_restates_the_enum_through_a_varchar_and_back() {
    let provider = DatabaseProvider::Mysql;
    let target = schema("mysql", "is_active");
    let inspected = live(vec![
        column("id", "int", false, None),
        column("s", "enum('active','DONE')", false, Some("'active'")),
        column("tags", "json", true, None),
    ]);

    let renames = [rename("Status.active=is_active")];
    let plan = plan_enum_label_renames(
        &inspected,
        &target,
        provider,
        &renames,
        &[stray("tags", &["active"])],
        RenameDestination::InspectedDatabase,
    );
    assert_eq!(plan.changes.len(), 2, "{:?}", plan.changes);
    assert!(
        SchemaDiff::compute(&plan.live, &target, provider).is_empty(),
        "{:?}",
        SchemaDiff::compute(&plan.live, &target, provider)
    );

    let (up, down) = sql_both_ways(provider, &target, &plan.live, &plan.changes);
    assert_eq!(
        up[..3],
        [
            "ALTER TABLE `T` MODIFY COLUMN `s` VARCHAR(9) NOT NULL",
            "UPDATE `T` SET `s` = CASE `s` WHEN 'active' THEN 'is_active' END WHERE `s` IN ('active')",
            "ALTER TABLE `T` MODIFY COLUMN `s` enum('is_active', 'DONE') NOT NULL DEFAULT 'is_active'",
        ]
    );
    assert!(
        up[3].starts_with("UPDATE `T` SET `tags` = (SELECT JSON_ARRAYAGG("),
        "{}",
        up[3]
    );
    assert!(
        up[3].ends_with("WHERE JSON_CONTAINS(`tags`, JSON_QUOTE('active' COLLATE utf8mb4_bin))"),
        "{}",
        up[3]
    );
    assert!(
        down.contains(
            &"ALTER TABLE `T` MODIFY COLUMN `s` enum('active', 'DONE') NOT NULL DEFAULT 'active'"
                .to_owned()
        ),
        "{down:?}"
    );
    assert!(
        down.contains(
            &"UPDATE `T` SET `s` = CASE `s` WHEN 'is_active' THEN 'active' END WHERE `s` IN ('is_active')"
                .to_owned()
        ),
        "{down:?}"
    );
}

#[test]
fn sqlite_renames_where_rows_hold_the_label_or_everywhere_in_a_migration_file() {
    let provider = DatabaseProvider::Sqlite;
    let target = schema("sqlite", "is_active");
    let inspected = live(vec![
        column("id", "integer", false, None),
        column("s", "text", false, Some("'active'")),
        column("tags", "text", true, None),
    ]);
    let renames = [rename("Status.active=is_active")];
    let plan = |stray: &[StrayEnumLabels], destination| {
        plan_enum_label_renames(&inspected, &target, provider, &renames, stray, destination)
    };

    assert!(
        plan(&[], RenameDestination::InspectedDatabase)
            .changes
            .is_empty()
    );
    let held = plan(
        &[stray("s", &["active"])],
        RenameDestination::InspectedDatabase,
    );
    assert!(
        matches!(&held.changes[..], [Change::RelabelEnumColumn { column, list: false, .. }] if column == "s"),
        "{:?}",
        held.changes
    );
    let migration = plan(&[], RenameDestination::MigrationFile);
    assert_eq!(migration.changes.len(), 2, "{:?}", migration.changes);

    let (up, down) = sql_both_ways(provider, &target, &migration.live, &migration.changes);
    assert_eq!(
        up[0],
        r#"UPDATE "T" SET "s" = CASE "s" WHEN 'active' THEN 'is_active' END WHERE "s" IN ('active')"#
    );
    assert!(up[1].contains("json_group_array("), "{}", up[1]);
    assert!(
        down.contains(
            &r#"UPDATE "T" SET "s" = CASE "s" WHEN 'is_active' THEN 'active' END WHERE "s" IN ('is_active')"#
                .to_owned()
        ),
        "{down:?}"
    );
}

#[test]
fn a_default_waits_for_the_enum_type_it_names() {
    let target = schema("postgresql", "is_active");
    let db_name = target.enums["Status"].db_name.clone();
    let mut inspected = live(vec![
        column("id", "integer", false, None),
        column("s", &db_name, false, Some(&format!("'active'::{db_name}"))),
        column("tags", &format!("{db_name}[]"), true, None),
    ]);
    inspected
        .enums
        .insert(db_name.clone(), vec!["active".into(), "DONE".into()]);

    let changes = SchemaDiff::compute(&inspected, &target, DatabaseProvider::Postgres);
    let ordered = order_changes_for_apply(&changes, &inspected);
    let alter = ordered
        .iter()
        .position(|c| matches!(c, Change::AlterEnum { .. }))
        .expect("the enum is recreated");
    let default = ordered
        .iter()
        .position(|c| matches!(c, Change::DefaultChanged { .. }))
        .expect("the default changes");
    assert!(alter < default, "{ordered:?}");

    let (up, _) = sql_both_ways(DatabaseProvider::Postgres, &target, &inspected, &changes);
    let quoted = DatabaseProvider::Postgres.quote_identifier(&db_name);
    assert!(
        up.iter().any(|sql| sql
            .starts_with(r#"ALTER TABLE "T" ALTER COLUMN "s" SET DEFAULT ('is_active'"#)
            && sql.ends_with(&format!("::{quoted}"))),
        "{up:?}"
    );
    assert!(
        !up.iter().any(|sql| sql.contains("SET DEFAULT ('active')")),
        "{up:?}"
    );
}
