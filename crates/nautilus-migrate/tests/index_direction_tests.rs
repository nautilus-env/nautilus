//! The direction of an index column, `@@index([createdAt(sort: Desc)])`: the
//! DDL that creates it, the diff that compares it, and what `db pull` writes.

mod common;

use nautilus_core::TableName;
use nautilus_migrate::live::{LiveColumn, LiveIndex, LiveIndexKind, LiveSchema, LiveTable};
use nautilus_migrate::{Change, DatabaseProvider, DdlGenerator, SchemaDiff, serialize_live_schema};
use nautilus_schema::ir::{IndexColumnOrder, NullsOrder, SortOrder};

const DESC: IndexColumnOrder = IndexColumnOrder {
    sort: SortOrder::Desc,
    nulls: None,
};
const ASC: IndexColumnOrder = IndexColumnOrder {
    sort: SortOrder::Asc,
    nulls: None,
};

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

fn posts_table(indexes: Vec<LiveIndex>) -> LiveSchema {
    common::make_live_schema(vec![LiveTable {
        name: TableName::new("posts"),
        columns: vec![
            column("id", "integer"),
            column("author_id", "integer"),
            column("created_at", "timestamp"),
        ],
        primary_key: vec!["id".to_string()],
        indexes,
        check_constraints: vec![],
        foreign_keys: vec![],
    }])
}

fn index(name: &str, columns: &[&str], orders: Vec<IndexColumnOrder>, unique: bool) -> LiveIndex {
    LiveIndex {
        name: name.to_string(),
        columns: columns.iter().map(|c| c.to_string()).collect(),
        orders,
        unique,
        kind: LiveIndexKind::Basic(nautilus_schema::ir::BasicIndexType::BTree),
        predicate: None,
    }
}

fn posts_schema(attributes: &str) -> nautilus_schema::ir::SchemaIr {
    common::parse(&format!(
        r#"model Post {{
  id        Int      @id
  authorId  Int      @map("author_id")
  createdAt DateTime @map("created_at")
  {attributes}
  @@map("posts")
}}"#
    ))
    .unwrap()
}

fn index_changes(changes: Vec<Change>) -> Vec<Change> {
    changes
        .into_iter()
        .filter(|change| {
            matches!(
                change,
                Change::IndexAdded { .. } | Change::IndexDropped { .. }
            )
        })
        .collect()
}

#[test]
fn create_index_writes_each_direction() {
    for (provider, attribute, expected) in [
        (
            DatabaseProvider::Postgres,
            "@@index([authorId, createdAt(sort: Desc)])",
            r#"("author_id", "created_at" DESC)"#,
        ),
        (
            DatabaseProvider::Postgres,
            "@@index([createdAt(sort: Desc, nulls: Last)])",
            r#"("created_at" DESC NULLS LAST)"#,
        ),
        (
            DatabaseProvider::Postgres,
            "@@index([createdAt(sort: Desc, nulls: First)])",
            r#"("created_at" DESC)"#,
        ),
        (
            DatabaseProvider::Postgres,
            "@@index([createdAt(nulls: First)])",
            r#"("created_at" NULLS FIRST)"#,
        ),
        (
            DatabaseProvider::Postgres,
            "@@index([createdAt(sort: Asc)])",
            r#"("created_at")"#,
        ),
        (
            DatabaseProvider::Mysql,
            "@@index([authorId, createdAt(sort: Desc)])",
            "(`author_id`, `created_at` DESC)",
        ),
        (
            DatabaseProvider::Sqlite,
            "@@index([authorId(sort: Desc), createdAt])",
            r#"("author_id" DESC, "created_at")"#,
        ),
    ] {
        let statements = DdlGenerator::new(provider)
            .generate_create_tables(&posts_schema(attribute))
            .unwrap();
        let create_index = statements
            .iter()
            .find(|sql| sql.contains("CREATE INDEX"))
            .unwrap_or_else(|| panic!("no CREATE INDEX for {provider:?}: {statements:?}"));
        assert!(
            create_index.contains(expected),
            "{provider:?} {attribute}: {create_index}"
        );
    }
}

#[test]
fn a_matching_direction_is_no_change() {
    let live = posts_table(vec![index(
        "idx_posts_author_id_created_at",
        &["author_id", "created_at"],
        vec![ASC, DESC],
        false,
    )]);
    let target = posts_schema("@@index([authorId, createdAt(sort: Desc)])");
    let changes = index_changes(SchemaDiff::compute(
        &live,
        &target,
        DatabaseProvider::Postgres,
    ));
    assert!(changes.is_empty(), "{changes:?}");

    let nulls_first = posts_table(vec![index(
        "idx_posts_created_at",
        &["created_at"],
        vec![IndexColumnOrder {
            sort: SortOrder::Desc,
            nulls: Some(NullsOrder::First),
        }],
        false,
    )]);
    let target = posts_schema("@@index([createdAt(sort: Desc)])");
    let changes = index_changes(SchemaDiff::compute(
        &nulls_first,
        &target,
        DatabaseProvider::Postgres,
    ));
    assert!(changes.is_empty(), "{changes:?}");
}

#[test]
fn a_descending_live_index_differs_from_an_ascending_declaration() {
    let live = posts_table(vec![index(
        "idx_posts_created_at",
        &["created_at"],
        vec![DESC],
        false,
    )]);
    let target = posts_schema("@@index([createdAt])");
    let changes = index_changes(SchemaDiff::compute(
        &live,
        &target,
        DatabaseProvider::Postgres,
    ));
    assert_eq!(changes.len(), 2, "{changes:?}");
    let added = changes
        .iter()
        .find_map(|change| match change {
            Change::IndexAdded {
                orders, index_name, ..
            } => Some((orders.clone(), index_name.clone())),
            _ => None,
        })
        .expect("an IndexAdded");
    assert_eq!(added.1.as_deref(), Some("idx_posts_created_at"));
    assert!(
        added.0.iter().all(IndexColumnOrder::is_default),
        "{added:?}"
    );
    assert!(changes.iter().any(|change| matches!(
        change,
        Change::IndexDropped { index_name, .. } if index_name == "idx_posts_created_at"
    )));

    let nulls = posts_table(vec![index(
        "idx_posts_created_at",
        &["created_at"],
        vec![IndexColumnOrder {
            sort: SortOrder::Desc,
            nulls: Some(NullsOrder::Last),
        }],
        false,
    )]);
    let target = posts_schema("@@index([createdAt(sort: Desc)])");
    let changes = index_changes(SchemaDiff::compute(
        &nulls,
        &target,
        DatabaseProvider::Postgres,
    ));
    assert_eq!(changes.len(), 2, "{changes:?}");
}

#[test]
fn a_unique_constraint_accepts_any_direction() {
    let live = posts_table(vec![index(
        "posts_created_at_key",
        &["created_at"],
        vec![DESC],
        true,
    )]);
    let target = posts_schema("@@unique([createdAt])");
    let changes = index_changes(SchemaDiff::compute(
        &live,
        &target,
        DatabaseProvider::Postgres,
    ));
    assert!(changes.is_empty(), "{changes:?}");
}

#[test]
fn the_plan_shows_the_direction() {
    let live = posts_table(Vec::new());
    let target = posts_schema("@@index([authorId, createdAt(sort: Desc, nulls: Last)])");
    let changes = index_changes(SchemaDiff::compute(
        &live,
        &target,
        DatabaseProvider::Postgres,
    ));
    let [change] = changes.as_slice() else {
        panic!("expected one change, got {changes:?}");
    };
    assert_eq!(
        change.describe().subject,
        "posts (author_id, created_at DESC NULLS LAST)"
    );
}

#[test]
fn db_pull_writes_only_the_non_default_order() {
    let live = posts_table(vec![
        index(
            "idx_posts_author_id_created_at",
            &["author_id", "created_at"],
            vec![
                ASC,
                IndexColumnOrder {
                    sort: SortOrder::Desc,
                    nulls: None,
                },
            ],
            false,
        ),
        index(
            "posts_created_desc_last",
            &["created_at"],
            vec![IndexColumnOrder {
                sort: SortOrder::Desc,
                nulls: Some(NullsOrder::Last),
            }],
            false,
        ),
        index(
            "posts_created_asc_first",
            &["created_at"],
            vec![IndexColumnOrder {
                sort: SortOrder::Asc,
                nulls: Some(NullsOrder::First),
            }],
            false,
        ),
        index("posts_author_unique", &["author_id"], vec![DESC], true),
    ]);
    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");
    for expected in [
        "@@index([author_id, created_at(sort: Desc)])",
        "@@index([created_at(sort: Desc, nulls: Last)], map: \"posts_created_desc_last\")",
        "@@index([created_at(nulls: First)], map: \"posts_created_asc_first\")",
        "@@unique([author_id])",
    ] {
        assert!(out.contains(expected), "missing {expected}:\n{out}");
    }

    let pulled = common::parse(&out).unwrap();
    let changes = index_changes(SchemaDiff::compute(
        &live,
        &pulled,
        DatabaseProvider::Postgres,
    ));
    assert!(
        changes.is_empty(),
        "the pulled schema must match: {changes:?}"
    );
}
