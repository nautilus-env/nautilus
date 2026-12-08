mod common;

use nautilus_core::TableName;
use nautilus_migrate::live::{ComputedKind, LiveColumn, LiveTable};
use nautilus_migrate::{
    ApplyFailure, ApplyPlan, Change, DatabaseProvider, DdlGenerator, DiffApplier, GroupStatus,
    LiveSchema, MigrationFileStore, RollbackBehavior, SchemaDiff, TransactionRequirement,
};

fn plan(provider: DatabaseProvider, changes: &[Change]) -> ApplyPlan {
    let schema = common::parse("model Box { id Int @id }").unwrap();
    let live = LiveSchema::default();
    let ddl = DdlGenerator::new(provider);
    let applier = DiffApplier::new(provider, &ddl, &schema, &live);
    ApplyPlan::from_changes(
        provider,
        changes
            .iter()
            .map(|c| applier.plan_for(c).unwrap())
            .collect(),
    )
}

#[test]
fn dropping_a_computed_column_preserves_its_expression_and_storage_in_down_sql() {
    let target = common::parse("model Invoice { id Int @id }").unwrap();
    let table = TableName::new("Invoice");
    let change = Change::DroppedColumn {
        table: table.clone(),
        column: "total".into(),
    };

    for (provider, expr, kind, expected) in [
        (
            DatabaseProvider::Postgres,
            "(base::numeric * 2)",
            ComputedKind::Stored,
            r#"ALTER TABLE "Invoice" ADD COLUMN "total" decimal(10, 2) GENERATED ALWAYS AS ((base::numeric * 2)) STORED NOT NULL"#,
        ),
        (
            DatabaseProvider::Mysql,
            "(`base` * 2)",
            ComputedKind::Virtual,
            "ALTER TABLE `Invoice` ADD COLUMN `total` decimal(10, 2) GENERATED ALWAYS AS ((`base` * 2)) VIRTUAL NOT NULL",
        ),
    ] {
        let live = common::make_live_schema(vec![LiveTable {
            name: table.clone(),
            columns: vec![LiveColumn {
                name: "total".into(),
                col_type: "decimal(10, 2)".into(),
                nullable: false,
                default_value: None,
                generated_expr: Some(expr.into()),
                computed_kind: Some(kind),
                check_expr: None,
                auto_increment: false,
                self_updating: false,
            }],
            primary_key: vec!["id".into()],
            foreign_keys: vec![],
            indexes: vec![],
            check_constraints: vec![],
        }]);
        let ddl = DdlGenerator::new(provider);
        let applier = DiffApplier::new(provider, &ddl, &target, &live);
        let migration = ApplyPlan::from_changes(provider, vec![applier.plan_for(&change).unwrap()])
            .into_migration("drop_computed".into());
        assert_eq!(migration.down_sql, [expected]);
    }
}

#[test]
fn mysql_down_sql_preserves_enum_labels_for_dropped_columns_and_tables() {
    let provider = DatabaseProvider::Mysql;
    let ddl = DdlGenerator::new(provider);
    let target = common::parse("model Keep { id Int @id }").unwrap();
    let table = TableName::new("Paint");
    let live = common::make_live_schema(vec![LiveTable {
        name: table.clone(),
        columns: vec![LiveColumn {
            name: "color".into(),
            col_type: "enum('Blue','warm Red')".into(),
            nullable: false,
            default_value: Some("'Blue'".into()),
            generated_expr: None,
            computed_kind: None,
            check_expr: None,
            auto_increment: false,
            self_updating: false,
        }],
        primary_key: vec![],
        foreign_keys: vec![],
        indexes: vec![],
        check_constraints: vec![],
    }]);

    for change in [
        Change::DroppedColumn {
            table: table.clone(),
            column: "color".into(),
        },
        Change::DroppedTable { name: table },
    ] {
        let applier = DiffApplier::new(provider, &ddl, &target, &live);
        let migration = ApplyPlan::from_changes(provider, vec![applier.plan_for(&change).unwrap()])
            .into_migration("drop_color".into());
        assert!(
            migration.down_sql[0]
                .contains("`color` enum('Blue','warm Red') NOT NULL DEFAULT 'Blue'")
        );
    }
}

#[test]
fn postgres_enum_plans_follow_the_order_of_mapped_labels() {
    let target = common::parse(
        r#"
enum Stage {
  FIRST @map("first")
  LOW @map("low")
  MEDIUM @map("medium")
  MID_HIGH @map("mid high")
  HIGH @map("high")
  LAST @map("last")
}
model Job { id Int @id stage Stage }
"#,
    )
    .unwrap();
    let provider = DatabaseProvider::Postgres;
    let ddl = DdlGenerator::new(provider);
    let mut live = LiveSchema::default();
    live.enums
        .insert("stage".into(), vec!["low".into(), "high".into()]);
    let changes = SchemaDiff::compute(&live, &target, provider);
    let added = changes
        .iter()
        .find(|change| matches!(change, Change::AlterEnum { .. }))
        .unwrap();
    let change = DiffApplier::new(provider, &ddl, &target, &live)
        .plan_for(added)
        .unwrap();
    let plan = ApplyPlan::from_changes(provider, vec![change]);
    assert_eq!(
        plan.phases()[0].transaction(),
        TransactionRequirement::Standalone
    );
    assert_eq!(
        plan.statements(),
        [
            "ALTER TYPE \"stage\" ADD VALUE IF NOT EXISTS 'first' BEFORE 'low'",
            "ALTER TYPE \"stage\" ADD VALUE IF NOT EXISTS 'medium' BEFORE 'high'",
            "ALTER TYPE \"stage\" ADD VALUE IF NOT EXISTS 'mid high' BEFORE 'high'",
            "ALTER TYPE \"stage\" ADD VALUE IF NOT EXISTS 'last'",
        ]
    );

    live.enums.get_mut("stage").unwrap().reverse();
    let changes = SchemaDiff::compute(&live, &target, provider);
    let reordered = changes
        .iter()
        .find(|change| {
            matches!(
                change,
                Change::AlterEnum {
                    reordered: true,
                    ..
                }
            )
        })
        .unwrap();
    let change = DiffApplier::new(provider, &ddl, &target, &live)
        .plan_for(reordered)
        .unwrap();
    let plan = ApplyPlan::from_changes(provider, vec![change]);
    assert_eq!(
        plan.phases()[0].transaction(),
        TransactionRequirement::Shared
    );
    assert_eq!(
        plan.statements()[1],
        "CREATE TYPE \"stage\" AS ENUM ('first', 'low', 'medium', 'mid high', 'high', 'last')"
    );
}

#[test]
fn postgres_rewrites_enum_array_columns_and_their_defaults() {
    let target =
        common::parse("enum Stage { LOW HIGH } model Job { id Int @id stages Stage[] }").unwrap();
    let table = TableName::with_schema(Some("ops".to_string()), "Job");
    let mut live = common::make_live_schema(vec![LiveTable {
        name: table.clone(),
        columns: vec![LiveColumn {
            name: "stages".into(),
            col_type: "stage[]".into(),
            nullable: false,
            default_value: Some("ARRAY['LOW', 'HIGH']".into()),
            generated_expr: None,
            computed_kind: None,
            check_expr: None,
            auto_increment: false,
            self_updating: false,
        }],
        primary_key: vec!["id".into()],
        foreign_keys: vec![],
        indexes: vec![],
        check_constraints: vec![],
    }]);
    live.enums.insert(
        "stage".into(),
        vec!["LOW".into(), "UNUSED".into(), "HIGH".into()],
    );
    let provider = DatabaseProvider::Postgres;
    let ddl = DdlGenerator::new(provider);
    let applier = DiffApplier::new(provider, &ddl, &target, &live);
    let sql = applier
        .sql_for(&Change::AlterEnum {
            name: "stage".into(),
            added_variants: vec![],
            removed_variants: vec!["UNUSED".into()],
            reordered: false,
        })
        .unwrap();

    assert_eq!(
        sql,
        [
            r#"ALTER TYPE "stage" RENAME TO "stage_old""#,
            r#"CREATE TYPE "stage" AS ENUM ('LOW', 'HIGH')"#,
            r#"ALTER TABLE "ops"."Job" ALTER COLUMN "stages" DROP DEFAULT"#,
            r#"ALTER TABLE "ops"."Job" ALTER COLUMN "stages" TYPE "stage"[] USING "stages"::text::"stage"[]"#,
            r#"ALTER TABLE "ops"."Job" ALTER COLUMN "stages" SET DEFAULT (ARRAY['LOW', 'HIGH'])::"stage"[]"#,
            r#"DROP TYPE "stage_old""#,
        ]
    );
}

#[test]
fn enum_phases_keep_change_origin_and_partial_outcomes_across_file_export() {
    let plan = plan(
        DatabaseProvider::Postgres,
        &[
            Change::CreateSchema { name: "app".into() },
            Change::AlterEnum {
                name: "shade".into(),
                added_variants: vec!["blue".into(), "green".into()],
                removed_variants: vec![],
                reordered: false,
            },
            Change::DefaultChanged {
                table: TableName::new("Box"),
                column: "shade".into(),
                from: None,
                to: Some("'green'".into()),
            },
        ],
    );
    let phases = plan.phases();
    assert_eq!(phases.len(), 4);
    assert_eq!(phases[0].transaction(), TransactionRequirement::Shared);
    assert_eq!(phases[1].transaction(), TransactionRequirement::Standalone);
    assert_eq!(phases[2].transaction(), TransactionRequirement::Standalone);
    assert_eq!(phases[3].transaction(), TransactionRequirement::Shared);
    assert_eq!(plan.changes()[1].statement_range(), 1..3);
    assert!(matches!(
        plan.changes()[1].change(),
        Change::AlterEnum { .. }
    ));
    assert!(!plan.changes()[0].reversal().is_automatic());
    assert!(plan.changes()[0].reversal().statements().is_empty());
    assert!(!plan.changes()[1].reversal().is_automatic());
    assert!(plan.changes()[2].reversal().is_automatic());

    let outcome = plan.stopped(
        &phases[2],
        0,
        ApplyFailure {
            statement: plan.statements()[2].clone(),
            message: "failure".into(),
        },
    );
    assert_eq!(
        (outcome.committed, outcome.rolled_back, outcome.not_applied),
        (2, 0, 2)
    );
    assert_eq!(
        plan.classify_changes(&outcome),
        vec![
            GroupStatus::Applied,
            GroupStatus::Failed { committed: 1 },
            GroupStatus::NotAttempted,
        ]
    );

    let migration = plan.clone().into_migration("enum_change".into());
    assert!(migration.verify_checksum());
    assert!(migration.down_sql[0].contains("DROP DEFAULT"));
    assert!(migration.down_sql[1].starts_with("-- Cannot auto-reverse"));
    let dir = tempfile::tempdir().unwrap();
    let store = MigrationFileStore::new(dir.path());
    store
        .write_migration(&migration.name, &migration.up_sql, &migration.down_sql)
        .unwrap();
    let loaded = store.load_migration(&migration.name).unwrap();
    assert_eq!(loaded.checksum, migration.checksum);
    assert_eq!(loaded.down_sql, migration.down_sql);
    let from_file = ApplyPlan::from_sql(DatabaseProvider::Postgres, &loaded.up_sql);
    assert_eq!(from_file.phases(), phases);
    assert_eq!(from_file.statements(), plan.statements());
    assert!(from_file.changes().is_empty());
}

#[test]
fn generated_composite_attributes_do_not_mistake_quoted_names_for_enum_additions() {
    let plan = plan(
        DatabaseProvider::Postgres,
        &[Change::AlterCompositeType {
            name: "contains ADD VALUE text".into(),
            added_fields: vec![
                ("first".into(), "TEXT".into()),
                ("second".into(), "INT".into()),
            ],
            dropped_fields: vec![],
            type_changed_fields: vec![],
        }],
    );
    assert_eq!(plan.phases().len(), 1);
    assert_eq!(plan.phases()[0].statement_range(), 0..2);
    assert_eq!(
        plan.phases()[0].transaction(),
        TransactionRequirement::Shared
    );
    assert_eq!(plan.phases()[0].rollback(), RollbackBehavior::Transactional);
    let from_sql = ApplyPlan::from_sql(DatabaseProvider::Postgres, plan.statements());
    assert_eq!(from_sql.phases(), plan.phases());
}

#[test]
fn provider_rollback_contract_drives_failure_reporting() {
    let changes = [
        Change::DroppedTable {
            name: TableName::new("first"),
        },
        Change::DroppedTable {
            name: TableName::new("second"),
        },
    ];
    for provider in [
        DatabaseProvider::Postgres,
        DatabaseProvider::Mysql,
        DatabaseProvider::Sqlite,
    ] {
        let plan = plan(provider, &changes);
        assert_eq!(plan.phases().len(), 1);
        let phase = &plan.phases()[0];
        assert_eq!(phase.statement_range(), 0..2);
        let outcome = plan.stopped(
            phase,
            1,
            ApplyFailure {
                statement: plan.statements()[1].clone(),
                message: "failure".into(),
            },
        );
        let expected = if provider == DatabaseProvider::Mysql {
            assert_eq!(phase.rollback(), RollbackBehavior::KeepsStatements);
            (1, 0, true)
        } else {
            assert_eq!(phase.rollback(), RollbackBehavior::Transactional);
            (0, 1, false)
        };
        assert_eq!(
            (
                outcome.committed,
                outcome.rolled_back,
                outcome.left_partial_state()
            ),
            expected
        );
        assert!(!plan.changes()[0].reversal().is_automatic());
    }
}

#[test]
fn unsupported_user_types_remain_no_op_changes() {
    let plan = plan(
        DatabaseProvider::Sqlite,
        &[Change::AlterEnum {
            name: "shade".into(),
            added_variants: vec!["blue".into()],
            removed_variants: vec![],
            reordered: false,
        }],
    );
    assert!(plan.statements().is_empty());
    assert!(plan.phases().is_empty());
    assert_eq!(plan.changes().len(), 1);
    assert!(plan.changes()[0].reversal().is_automatic());
    assert_eq!(plan.changes()[0].statement_range(), 0..0);
}
