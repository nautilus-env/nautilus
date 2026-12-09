//! `@@external` models: the diff creates and compares the foreign keys that
//! point at them but never touches their tables, and `db pull` writes one for
//! every foreign key into a table it did not inspect.

mod common;

use nautilus_core::TableName;
use nautilus_migrate::live::{LiveColumn, LiveForeignKey, LiveSchema, LiveTable};
use nautilus_migrate::{
    Change, DatabaseProvider, DdlGenerator, DiffApplier, SchemaDiff, serialize_live_schema,
};

const SUPABASE: &str = r#"
datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
}

model AuthUser {
  id Uuid @id
  @@map("users")
  @@schema("auth")
  @@external
}

model Profile {
  id   Uuid     @id
  name String
  user AuthUser @relation(fields: [id], references: [id], onDelete: Cascade)
  @@map("profiles")
}
"#;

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

fn foreign_key(referenced_table: TableName) -> LiveForeignKey {
    LiveForeignKey {
        constraint_name: "profiles_id_fkey".to_string(),
        columns: vec!["id".to_string()],
        referenced_table,
        referenced_columns: vec!["id".to_string()],
        on_delete: Some("CASCADE".to_string()),
        on_update: None,
    }
}

fn profiles(foreign_keys: Vec<LiveForeignKey>) -> LiveTable {
    LiveTable {
        name: TableName::new("profiles"),
        columns: vec![column("id", "uuid"), column("name", "text")],
        primary_key: vec!["id".to_string()],
        indexes: Vec::new(),
        check_constraints: Vec::new(),
        foreign_keys,
    }
}

#[test]
fn a_new_table_points_its_foreign_key_at_the_external_table() {
    let target = common::parse(SUPABASE).unwrap();
    let live = LiveSchema::default();
    let changes = SchemaDiff::compute(&live, &target, DatabaseProvider::Postgres);
    assert!(
        matches!(changes.as_slice(), [Change::NewTable(model)] if model.db_name == "profiles"),
        "{changes:?}"
    );

    let ddl = DdlGenerator::new(DatabaseProvider::Postgres);
    let sql = DiffApplier::new(DatabaseProvider::Postgres, &ddl, &target, &live)
        .sql_for(&changes[0])
        .unwrap()
        .join("\n");
    assert!(
        sql.contains(r#"FOREIGN KEY ("id") REFERENCES "auth"."users" ("id") ON DELETE CASCADE"#),
        "{sql}"
    );
    assert!(!sql.contains(r#"CREATE TABLE "auth"."users""#), "{sql}");
}

#[test]
fn an_existing_foreign_key_into_the_external_table_is_left_alone() {
    let target = common::parse(SUPABASE).unwrap();
    let live = common::make_live_schema(vec![profiles(vec![foreign_key(TableName::qualified(
        "auth", "users",
    ))])]);
    let changes = SchemaDiff::compute(&live, &target, DatabaseProvider::Postgres);
    assert!(changes.is_empty(), "{changes:?}");
}

#[test]
fn a_missing_foreign_key_into_the_external_table_is_added() {
    let target = common::parse(SUPABASE).unwrap();
    let live = common::make_live_schema(vec![profiles(Vec::new())]);
    let changes = SchemaDiff::compute(&live, &target, DatabaseProvider::Postgres);
    let [
        Change::ForeignKeyAdded {
            referenced_table, ..
        },
    ] = changes.as_slice()
    else {
        panic!("expected one added foreign key, got {changes:?}");
    };
    assert_eq!(referenced_table, &TableName::qualified("auth", "users"));

    let ddl = DdlGenerator::new(DatabaseProvider::Postgres);
    let sql = DiffApplier::new(DatabaseProvider::Postgres, &ddl, &target, &live)
        .sql_for(&changes[0])
        .unwrap()
        .join("\n");
    assert!(sql.contains(r#"REFERENCES "auth"."users" ("id")"#), "{sql}");
}

#[test]
fn a_foreign_key_into_a_same_named_table_of_another_schema_is_replaced() {
    let target = common::parse(SUPABASE).unwrap();
    let live = common::make_live_schema(vec![profiles(vec![foreign_key(TableName::new("users"))])]);
    let changes = SchemaDiff::compute(&live, &target, DatabaseProvider::Postgres);
    assert_eq!(changes.len(), 2, "{changes:?}");
    assert!(changes.iter().any(|change| matches!(
        change,
        Change::ForeignKeyDropped { constraint_name, .. } if constraint_name == "profiles_id_fkey"
    )));
    assert!(changes.iter().any(|change| matches!(
        change,
        Change::ForeignKeyAdded { referenced_table, .. }
            if referenced_table == &TableName::qualified("auth", "users")
    )));
}

#[test]
fn an_external_table_in_the_inspected_schema_is_never_changed_or_dropped() {
    let target = common::parse(
        r#"
datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
}

model Legacy {
  code String @unique
  @@map("legacy")
  @@external
}

model Order {
  id   Int    @id
  code String
  legacy Legacy @relation(fields: [code], references: [code])
  @@map("orders")
}
"#,
    )
    .unwrap();
    let legacy = LiveTable {
        name: TableName::new("legacy"),
        columns: vec![column("code", "text"), column("extra", "integer")],
        primary_key: Vec::new(),
        indexes: Vec::new(),
        check_constraints: Vec::new(),
        foreign_keys: Vec::new(),
    };
    let orders = LiveTable {
        name: TableName::new("orders"),
        columns: vec![column("id", "integer"), column("code", "text")],
        primary_key: vec!["id".to_string()],
        indexes: Vec::new(),
        check_constraints: Vec::new(),
        foreign_keys: vec![LiveForeignKey {
            constraint_name: "orders_code_fkey".to_string(),
            columns: vec!["code".to_string()],
            referenced_table: TableName::new("legacy"),
            referenced_columns: vec!["code".to_string()],
            on_delete: None,
            on_update: None,
        }],
    };
    let live = common::make_live_schema(vec![legacy, orders]);
    let changes = SchemaDiff::compute(&live, &target, DatabaseProvider::Postgres);
    assert!(changes.is_empty(), "{changes:?}");
}

#[test]
fn pull_writes_an_external_model_for_a_table_it_did_not_inspect() {
    let live = common::make_live_schema(vec![profiles(vec![foreign_key(TableName::qualified(
        "auth", "users",
    ))])]);
    let source = serialize_live_schema(&live, DatabaseProvider::Postgres, "env(\"DATABASE_URL\")");

    assert!(!source.contains("schemas"), "{source}");
    assert!(
        source.contains(
            "model Users {\n  id  Uuid  @unique\n  @@map(\"users\")\n  @@schema(\"auth\")\n  @@external\n}"
        ),
        "{source}"
    );
    assert!(
        source.contains("@relation(fields: [id], references: [id], onDelete: Cascade)\n"),
        "{source}"
    );
    assert!(!source.contains("@ignore"), "{source}");

    let target = common::parse(&source).expect("pulled schema re-parses");
    assert!(target.get_model("Users").unwrap().is_external);
    let changes = SchemaDiff::compute(&live, &target, DatabaseProvider::Postgres);
    assert!(changes.is_empty(), "{changes:?}");
}

#[test]
fn pull_names_an_external_table_after_its_schema_when_its_name_is_taken() {
    let users = LiveTable {
        name: TableName::new("users"),
        columns: vec![column("id", "integer")],
        primary_key: vec!["id".to_string()],
        indexes: Vec::new(),
        check_constraints: Vec::new(),
        foreign_keys: Vec::new(),
    };
    let live = common::make_live_schema(vec![
        users,
        profiles(vec![foreign_key(TableName::qualified("auth", "users"))]),
    ]);
    let source = serialize_live_schema(&live, DatabaseProvider::Postgres, "env(\"DATABASE_URL\")");
    assert!(source.contains("model Users {"), "{source}");
    assert!(source.contains("model AuthUsers {"), "{source}");

    let target = common::parse(&source).expect("pulled schema re-parses");
    let changes = SchemaDiff::compute(&live, &target, DatabaseProvider::Postgres);
    assert!(changes.is_empty(), "{changes:?}");
}

#[test]
fn a_multi_schema_pull_keeps_the_external_schema_out_of_the_list() {
    let profiles = LiveTable {
        name: TableName::qualified("public", "profiles"),
        ..profiles(vec![foreign_key(TableName::qualified("auth", "users"))])
    };
    let mut live = common::make_live_schema(vec![profiles]);
    live.schemas.insert("public".to_string());
    let source = serialize_live_schema(&live, DatabaseProvider::Postgres, "env(\"DATABASE_URL\")");
    assert!(source.contains("schemas  = [\"public\"]"), "{source}");
    assert!(
        source.contains("@@schema(\"auth\")\n  @@external"),
        "{source}"
    );

    let target = common::parse(&source).expect("pulled schema re-parses");
    let changes = SchemaDiff::compute(&live, &target, DatabaseProvider::Postgres);
    assert!(changes.is_empty(), "{changes:?}");
}
