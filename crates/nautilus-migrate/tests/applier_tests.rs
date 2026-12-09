use nautilus_core::TableName;
mod common;

use nautilus_migrate::live::{LiveColumn, LiveTable};
use nautilus_migrate::{
    ApplyPlan, Change, ChangeRisk, DatabaseProvider, DdlGenerator, DiffApplier, LiveSchema,
    RollbackBehavior, TransactionRequirement, change_risk,
};

#[test]
fn new_table_postgres() {
    let ir = common::parse(
        r#"model User {
  id        Int      @id
  name      String
  createdAt DateTime @map("created_at")

  @@index([createdAt])
}"#,
    )
    .unwrap();
    let live = LiveSchema::default();
    let ddl = DdlGenerator::new(DatabaseProvider::Postgres);
    let applier = DiffApplier::new(DatabaseProvider::Postgres, &ddl, &ir, &live);

    let model = ir.models.values().next().unwrap();
    let stmts = applier.sql_for(&Change::NewTable(model.clone())).unwrap();

    assert_eq!(stmts.len(), 2);
    assert!(stmts[0].contains("CREATE TABLE"));
    assert!(stmts[0].contains("\"User\""));
    assert!(stmts[1].contains("CREATE INDEX IF NOT EXISTS"));
    assert!(stmts[1].contains("\"idx_User_created_at\""));
}

#[test]
fn new_table_mysql() {
    let ir = common::parse("model Post { id Int @id }").unwrap();
    let live = LiveSchema::default();
    let ddl = DdlGenerator::new(DatabaseProvider::Mysql);
    let applier = DiffApplier::new(DatabaseProvider::Mysql, &ddl, &ir, &live);

    let model = ir.models.values().next().unwrap();
    let stmts = applier.sql_for(&Change::NewTable(model.clone())).unwrap();

    assert!(stmts[0].contains("`Post`"));
}

#[test]
fn drop_table_sqlite() {
    let ir = common::parse("model Dummy { id Int @id }").unwrap();
    let live = LiveSchema::default();
    let ddl = DdlGenerator::new(DatabaseProvider::Sqlite);
    let applier = DiffApplier::new(DatabaseProvider::Sqlite, &ddl, &ir, &live);

    let stmts = applier
        .sql_for(&Change::DroppedTable {
            name: TableName::new("OldTable".to_string()),
        })
        .unwrap();

    assert_eq!(stmts.len(), 1);
    assert_eq!(stmts[0], "DROP TABLE IF EXISTS \"OldTable\"");
}

#[test]
fn drop_table_postgres_uses_cascade() {
    let ir = common::parse("model Dummy { id Int @id }").unwrap();
    let live = LiveSchema::default();
    let ddl = DdlGenerator::new(DatabaseProvider::Postgres);
    let applier = DiffApplier::new(DatabaseProvider::Postgres, &ddl, &ir, &live);

    let stmts = applier
        .sql_for(&Change::DroppedTable {
            name: TableName::new("OldTable".to_string()),
        })
        .unwrap();

    assert_eq!(stmts.len(), 1);
    assert_eq!(stmts[0], "DROP TABLE IF EXISTS \"OldTable\" CASCADE");
}

#[test]
fn drop_extension_postgres_is_destructive_and_uses_restrictive_drop() {
    let ir = common::parse("model Dummy { id Int @id }").unwrap();
    let live = LiveSchema::default();
    let ddl = DdlGenerator::new(DatabaseProvider::Postgres);
    let applier = DiffApplier::new(DatabaseProvider::Postgres, &ddl, &ir, &live);
    let change = Change::DropExtension {
        name: "citext".to_string(),
    };

    assert_eq!(change_risk(&change), ChangeRisk::Destructive);

    let stmts = applier.sql_for(&change).unwrap();
    assert_eq!(stmts, vec!["DROP EXTENSION IF EXISTS \"citext\""]);
    assert!(
        !stmts[0].contains("CASCADE"),
        "extension drops must not silently cascade: {stmts:?}"
    );
}

#[test]
fn add_column_postgres() {
    let ir = common::parse("model User { id Int @id  email String? }").unwrap();
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("User".to_string()),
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
    }]);

    let ddl = DdlGenerator::new(DatabaseProvider::Postgres);
    let applier = DiffApplier::new(DatabaseProvider::Postgres, &ddl, &ir, &live);

    let email = ir
        .models
        .values()
        .next()
        .unwrap()
        .fields
        .iter()
        .find(|f| f.db_name == "email")
        .unwrap();

    let stmts = applier
        .sql_for(&Change::AddedColumn {
            table: TableName::new("User".to_string()),
            field: email.clone(),
        })
        .unwrap();

    assert_eq!(stmts.len(), 1);
    assert!(stmts[0].contains("ALTER TABLE"));
    assert!(stmts[0].contains("ADD COLUMN"));
    assert!(stmts[0].contains("\"email\""));
}

#[test]
fn drop_column_postgres() {
    let ir = common::parse("model User { id Int @id }").unwrap();
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("User".to_string()),
        columns: vec![
            LiveColumn {
                name: "id".to_string(),
                col_type: "integer".to_string(),
                nullable: false,
                default_value: None,
                generated_expr: None,
                computed_kind: None,
                check_expr: None,
                auto_increment: false,
                self_updating: false,
            },
            LiveColumn {
                name: "old".to_string(),
                col_type: "text".to_string(),
                nullable: true,
                default_value: None,
                generated_expr: None,
                computed_kind: None,
                check_expr: None,
                auto_increment: false,
                self_updating: false,
            },
        ],
        primary_key: vec!["id".to_string()],
        indexes: vec![],
        check_constraints: vec![],
        foreign_keys: vec![],
    }]);

    let ddl = DdlGenerator::new(DatabaseProvider::Postgres);
    let applier = DiffApplier::new(DatabaseProvider::Postgres, &ddl, &ir, &live);

    let stmts = applier
        .sql_for(&Change::DroppedColumn {
            table: TableName::new("User".to_string()),
            column: "old".to_string(),
        })
        .unwrap();

    assert_eq!(stmts.len(), 1);
    assert!(stmts[0].contains("DROP COLUMN"));
}

#[test]
fn drop_column_sqlite_triggers_rebuild() {
    let ir = common::parse(
        r#"
model User { id Int @id @@index([id]) }
model Archive { id Int @id @@map("__TMP_USER") }
"#,
    )
    .unwrap();
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("User".to_string()),
        columns: vec![
            LiveColumn {
                name: "id".to_string(),
                col_type: "integer".to_string(),
                nullable: false,
                default_value: None,
                generated_expr: None,
                computed_kind: None,
                check_expr: None,
                auto_increment: false,
                self_updating: false,
            },
            LiveColumn {
                name: "old".to_string(),
                col_type: "text".to_string(),
                nullable: true,
                default_value: None,
                generated_expr: None,
                computed_kind: None,
                check_expr: None,
                auto_increment: false,
                self_updating: false,
            },
        ],
        primary_key: vec!["id".to_string()],
        indexes: vec![],
        check_constraints: vec![],
        foreign_keys: vec![],
    }]);

    let ddl = DdlGenerator::new(DatabaseProvider::Sqlite);
    let applier = DiffApplier::new(DatabaseProvider::Sqlite, &ddl, &ir, &live);

    let change = applier
        .plan_for(&Change::DroppedColumn {
            table: TableName::new("User".to_string()),
            column: "old".to_string(),
        })
        .unwrap();
    let plan = ApplyPlan::from_changes(DatabaseProvider::Sqlite, vec![change]);
    let stmts = plan.statements();
    assert_eq!(plan.phases().len(), 1);
    assert_eq!(plan.phases()[0].statement_range(), 0..5);
    assert_eq!(
        plan.phases()[0].transaction(),
        TransactionRequirement::Shared
    );
    assert_eq!(plan.phases()[0].rollback(), RollbackBehavior::Transactional);
    assert!(!plan.changes()[0].reversal().is_automatic());
    assert_eq!(stmts.len(), 5);
    assert!(stmts[0].contains("CREATE TABLE \"__tmp_User_1\""));
    assert!(stmts[1].starts_with("INSERT INTO \"__tmp_User_1\""));
    assert_eq!(stmts[2], "DROP TABLE \"User\"");
    assert_eq!(stmts[3], "ALTER TABLE \"__tmp_User_1\" RENAME TO \"User\"");
    assert_eq!(
        stmts[4],
        "CREATE INDEX IF NOT EXISTS \"idx_User_id\" ON \"User\" (\"id\")"
    );
}

#[test]
fn index_added_and_dropped() {
    let ir = common::parse("model User { id Int @id  email String }").unwrap();
    let live = LiveSchema::default();
    let ddl = DdlGenerator::new(DatabaseProvider::Postgres);
    let applier = DiffApplier::new(DatabaseProvider::Postgres, &ddl, &ir, &live);

    let cols = vec!["email".to_string()];

    let add_stmts = applier
        .sql_for(&Change::IndexAdded {
            table: TableName::new("User".to_string()),
            columns: cols.clone(),
            orders: Vec::new(),
            unique: true,
            kind: nautilus_schema::ir::IndexKind::Default,
            index_name: None,
            predicate: None,
        })
        .unwrap();
    assert_eq!(add_stmts.len(), 1);
    assert!(add_stmts[0].contains("CREATE UNIQUE INDEX"));

    let drop_stmts = applier
        .sql_for(&Change::IndexDropped {
            table: TableName::new("User".to_string()),
            columns: cols,
            orders: Vec::new(),
            unique: false,
            index_name: "idx_User_email".to_string(),
        })
        .unwrap();
    assert_eq!(drop_stmts.len(), 1);
    assert!(drop_stmts[0].contains("DROP INDEX"));
    assert!(drop_stmts[0].contains("idx_User_email"));
}

#[test]
fn default_changed_set_postgres() {
    let ir = common::parse("model T { id Int @id  n Int @default(42) }").unwrap();
    let live = LiveSchema::default();
    let ddl = DdlGenerator::new(DatabaseProvider::Postgres);
    let applier = DiffApplier::new(DatabaseProvider::Postgres, &ddl, &ir, &live);

    let stmts = applier
        .sql_for(&Change::DefaultChanged {
            table: TableName::new("T".to_string()),
            column: "n".to_string(),
            from: None,
            to: Some("42".to_string()),
        })
        .unwrap();

    assert_eq!(stmts.len(), 1);
    assert!(stmts[0].contains("SET DEFAULT 42"));
}

#[test]
fn add_required_column_no_default_generates_sql_and_describes_the_risk() {
    let ir = common::parse("model User { id Int @id  name String }").unwrap();
    let live = LiveSchema::default();
    let ddl = DdlGenerator::new(DatabaseProvider::Postgres);
    let applier = DiffApplier::new(DatabaseProvider::Postgres, &ddl, &ir, &live);

    let field = ir
        .models
        .values()
        .next()
        .unwrap()
        .fields
        .iter()
        .find(|f| f.db_name == "name")
        .unwrap()
        .clone();

    let change = Change::AddedColumn {
        table: TableName::new("User".to_string()),
        field,
    };

    assert_eq!(
        applier.sql_for(&change).unwrap(),
        vec!["ALTER TABLE \"User\" ADD COLUMN \"name\" TEXT NOT NULL"]
    );
    assert_eq!(change.risk(), ChangeRisk::Destructive);
    let description = change.describe();
    assert!(
        description
            .annotation
            .contains("NOT NULL without a default")
    );
    assert!(description.annotation.contains("nonempty table"));
}

#[test]
fn added_column_keeps_its_check_on_every_provider() {
    let ir = common::parse(
        r#"model Item {
  id Int @id
  quantity Int? @map("qty") @check("qty >= 0")
  @@map("items")
}"#,
    )
    .unwrap();
    let field = ir
        .models
        .values()
        .next()
        .unwrap()
        .fields
        .iter()
        .find(|field| field.db_name == "qty")
        .unwrap();
    let live = LiveSchema::default();
    for provider in [
        DatabaseProvider::Postgres,
        DatabaseProvider::Mysql,
        DatabaseProvider::Sqlite,
    ] {
        let ddl = DdlGenerator::new(provider);
        let applier = DiffApplier::new(provider, &ddl, &ir, &live);
        let statements = applier
            .sql_for(&Change::AddedColumn {
                table: TableName::new("items"),
                field: field.clone(),
            })
            .unwrap();
        assert!(statements[0].contains("ADD COLUMN"));
        if provider == DatabaseProvider::Sqlite {
            assert_eq!(statements.len(), 1);
            assert!(statements[0].contains("CHECK (qty >= 0)"));
        } else {
            assert_eq!(statements.len(), 2);
            assert!(statements[1].contains("ADD CONSTRAINT"));
            assert!(statements[1].contains("chk_items_qty"));
            assert!(statements[1].contains("CHECK (qty >= 0)"));
        }
    }
}

#[test]
fn default_changed_drop_postgres() {
    let ir = common::parse("model T { id Int @id  n Int }").unwrap();
    let live = LiveSchema::default();
    let ddl = DdlGenerator::new(DatabaseProvider::Postgres);
    let applier = DiffApplier::new(DatabaseProvider::Postgres, &ddl, &ir, &live);

    let stmts = applier
        .sql_for(&Change::DefaultChanged {
            table: TableName::new("T".to_string()),
            column: "n".to_string(),
            from: Some("42".to_string()),
            to: None,
        })
        .unwrap();

    assert_eq!(stmts.len(), 1);
    assert!(stmts[0].contains("DROP DEFAULT"));
}

#[test]
fn drop_index_uses_live_physical_name() {
    let ir = common::parse("model User { id Int @id }").unwrap();
    let live = LiveSchema::default();
    let ddl = DdlGenerator::new(DatabaseProvider::Postgres);
    let applier = DiffApplier::new(DatabaseProvider::Postgres, &ddl, &ir, &live);

    let stmts = applier
        .sql_for(&Change::IndexDropped {
            table: TableName::new("User".to_string()),
            columns: vec!["email".to_string()],
            orders: Vec::new(),
            unique: false,
            index_name: "my_custom_idx".to_string(),
        })
        .unwrap();

    assert_eq!(stmts.len(), 1);
    assert!(stmts[0].contains("my_custom_idx"));
    assert!(!stmts[0].contains("idx_User_email"));
}

#[test]
fn drop_index_uses_live_physical_name_mysql() {
    let ir = common::parse("model User { id Int @id }").unwrap();
    let live = LiveSchema::default();
    let ddl = DdlGenerator::new(DatabaseProvider::Mysql);
    let applier = DiffApplier::new(DatabaseProvider::Mysql, &ddl, &ir, &live);

    let stmts = applier
        .sql_for(&Change::IndexDropped {
            table: TableName::new("User".to_string()),
            columns: vec!["email".to_string()],
            orders: Vec::new(),
            unique: false,
            index_name: "my_custom_idx".to_string(),
        })
        .unwrap();

    assert_eq!(stmts.len(), 1);
    assert!(stmts[0].contains("my_custom_idx"));
    assert!(stmts[0].contains("`User`"));
}

#[test]
fn index_added_with_custom_map_generates_correct_create() {
    let ir = common::parse("model User { id Int @id }").unwrap();
    let live = LiveSchema::default();
    let ddl = DdlGenerator::new(DatabaseProvider::Postgres);
    let applier = DiffApplier::new(DatabaseProvider::Postgres, &ddl, &ir, &live);

    let stmts = applier
        .sql_for(&Change::IndexAdded {
            table: TableName::new("User".to_string()),
            columns: vec!["email".to_string()],
            orders: Vec::new(),
            unique: false,
            kind: nautilus_schema::ir::IndexKind::Default,
            index_name: Some("email_lookup".to_string()),
            predicate: None,
        })
        .unwrap();

    assert_eq!(stmts.len(), 1);
    assert!(stmts[0].contains("email_lookup"));
    assert!(!stmts[0].contains("idx_User_email"));
}

#[test]
fn index_added_with_hash_type_postgres() {
    use nautilus_schema::ir::{BasicIndexType, IndexKind};

    let ir = common::parse("model User { id Int @id }").unwrap();
    let live = LiveSchema::default();
    let ddl = DdlGenerator::new(DatabaseProvider::Postgres);
    let applier = DiffApplier::new(DatabaseProvider::Postgres, &ddl, &ir, &live);

    let stmts = applier
        .sql_for(&Change::IndexAdded {
            table: TableName::new("User".to_string()),
            columns: vec!["email".to_string()],
            orders: Vec::new(),
            unique: false,
            kind: IndexKind::Basic(BasicIndexType::Hash),
            index_name: Some("email_hash_idx".to_string()),
            predicate: None,
        })
        .unwrap();

    assert_eq!(stmts.len(), 1);
    assert!(stmts[0].contains("USING HASH"));
    assert!(stmts[0].contains("email_hash_idx"));
}

#[test]
fn index_added_with_pgvector_hnsw_options_postgres() {
    use nautilus_schema::ir::{
        IndexKind, PgvectorIndex, PgvectorIndexOptions, PgvectorMethod, PgvectorOpClass,
    };

    let ir = common::parse("model User { id Int @id }").unwrap();
    let live = LiveSchema::default();
    let ddl = DdlGenerator::new(DatabaseProvider::Postgres);
    let applier = DiffApplier::new(DatabaseProvider::Postgres, &ddl, &ir, &live);

    let stmts = applier
        .sql_for(&Change::IndexAdded {
            table: TableName::new("Embedding".to_string()),
            columns: vec!["embedding".to_string()],
            orders: Vec::new(),
            unique: false,
            kind: IndexKind::Pgvector(PgvectorIndex {
                method: PgvectorMethod::Hnsw,
                opclass: Some(PgvectorOpClass::CosineOps),
                options: PgvectorIndexOptions {
                    m: Some(16),
                    ef_construction: Some(64),
                    lists: None,
                },
            }),
            index_name: Some("embedding_hnsw_idx".to_string()),
            predicate: None,
        })
        .unwrap();

    assert_eq!(stmts.len(), 1);
    assert!(stmts[0].contains("USING HNSW"));
    assert!(stmts[0].contains("(\"embedding\" vector_cosine_ops)"));
    assert!(stmts[0].contains("WITH (m = 16, ef_construction = 64)"));
}

#[test]
fn index_added_description_spaces_its_words() {
    use nautilus_schema::ir::{BasicIndexType, IndexKind};

    let describe = |unique: bool, kind: IndexKind| {
        Change::IndexAdded {
            table: TableName::new("orders"),
            columns: vec!["customer_id".to_string(), "placed_at".to_string()],
            orders: Vec::new(),
            unique,
            kind,
            index_name: None,
            predicate: None,
        }
        .describe()
    };

    let plain = describe(false, IndexKind::Default);
    assert_eq!(plain.sigil, "+");
    assert_eq!(plain.subject, "orders (customer_id, placed_at)");
    assert_eq!(plain.annotation, "ADD INDEX (safe)");
    assert_eq!(
        describe(true, IndexKind::Default).annotation,
        "ADD UNIQUE INDEX (safe)"
    );
    assert_eq!(
        describe(false, IndexKind::Basic(BasicIndexType::Hash)).annotation,
        "ADD Hash INDEX (safe)"
    );
    assert_eq!(
        describe(true, IndexKind::Basic(BasicIndexType::BTree)).annotation,
        "ADD UNIQUE BTree INDEX (safe)"
    );
}

#[test]
fn foreign_key_added_generates_sql_postgres() {
    let ir = common::parse("model User { id Int @id }").unwrap();
    let live = LiveSchema::default();
    let ddl = DdlGenerator::new(DatabaseProvider::Postgres);
    let applier = DiffApplier::new(DatabaseProvider::Postgres, &ddl, &ir, &live);

    let stmts = applier
        .sql_for(&Change::ForeignKeyAdded {
            table: TableName::new("Post".to_string()),
            constraint_name: "fk_Post_authorId".to_string(),
            columns: vec!["authorId".to_string()],
            referenced_table: TableName::new("User".to_string()),
            referenced_columns: vec!["id".to_string()],
            on_delete: Some("CASCADE".to_string()),
            on_update: Some("RESTRICT".to_string()),
        })
        .unwrap();

    assert_eq!(stmts.len(), 1);
    assert!(stmts[0].contains("ALTER TABLE \"Post\" ADD CONSTRAINT \"fk_Post_authorId\""));
    assert!(stmts[0].contains("FOREIGN KEY (\"authorId\") REFERENCES \"User\" (\"id\")"));
    assert!(stmts[0].contains("ON DELETE CASCADE"));
    assert!(stmts[0].contains("ON UPDATE RESTRICT"));
}

#[test]
fn foreign_key_dropped_generates_sql_mysql() {
    let ir = common::parse("model User { id Int @id }").unwrap();
    let live = LiveSchema::default();
    let ddl = DdlGenerator::new(DatabaseProvider::Mysql);
    let applier = DiffApplier::new(DatabaseProvider::Mysql, &ddl, &ir, &live);

    let stmts = applier
        .sql_for(&Change::ForeignKeyDropped {
            table: TableName::new("Post".to_string()),
            constraint_name: "fk_Post_authorId".to_string(),
        })
        .unwrap();

    assert_eq!(stmts.len(), 1);
    assert_eq!(
        stmts[0],
        "ALTER TABLE `Post` DROP FOREIGN KEY `fk_Post_authorId`"
    );
}

#[test]
fn drop_enum_postgres_quotes_mixed_case_name() {
    let ir =
        common::parse("enum PostStatus { DRAFT }\nmodel Post { id Int @id status PostStatus }")
            .unwrap();
    let live = LiveSchema::default();
    let ddl = DdlGenerator::new(DatabaseProvider::Postgres);
    let applier = DiffApplier::new(DatabaseProvider::Postgres, &ddl, &ir, &live);

    let stmts = applier
        .sql_for(&Change::DropEnum {
            name: "PostStatus".to_string(),
        })
        .unwrap();

    assert_eq!(
        stmts,
        vec!["DROP TYPE IF EXISTS \"PostStatus\"".to_string()]
    );
}

#[test]
fn auto_increment_repair_restates_the_mysql_column() {
    let ir = common::parse(
        r#"model User {
  id    Int    @id @default(autoincrement())
  email String
}"#,
    )
    .unwrap();
    let live = LiveSchema::default();
    let ddl = DdlGenerator::new(DatabaseProvider::Mysql);
    let applier = DiffApplier::new(DatabaseProvider::Mysql, &ddl, &ir, &live);

    let stmts = applier
        .sql_for(&Change::AutoIncrementChanged {
            table: TableName::new("User".to_string()),
            column: "id".to_string(),
            enabled: true,
        })
        .unwrap();

    assert_eq!(
        stmts,
        vec!["ALTER TABLE `User` MODIFY COLUMN `id` INT NOT NULL AUTO_INCREMENT".to_string()]
    );
}

#[test]
fn dropping_auto_increment_restates_the_column_without_it() {
    let ir = common::parse(
        r#"model User {
  id    Int    @id
  email String
}"#,
    )
    .unwrap();
    let live = LiveSchema::default();
    let ddl = DdlGenerator::new(DatabaseProvider::Mysql);
    let applier = DiffApplier::new(DatabaseProvider::Mysql, &ddl, &ir, &live);

    let stmts = applier
        .sql_for(&Change::AutoIncrementChanged {
            table: TableName::new("User".to_string()),
            column: "id".to_string(),
            enabled: false,
        })
        .unwrap();

    assert_eq!(stmts.len(), 1);
    assert!(
        !stmts[0].contains("AUTO_INCREMENT"),
        "expected the restated column to drop the attribute: {stmts:?}"
    );
}

#[test]
fn mysql_column_rewrites_keep_auto_increment_on_the_key() {
    let ir = common::parse(
        r#"model User {
  id    BigInt @id @default(autoincrement())
  email String
}"#,
    )
    .unwrap();
    let live = LiveSchema::default();
    let ddl = DdlGenerator::new(DatabaseProvider::Mysql);
    let applier = DiffApplier::new(DatabaseProvider::Mysql, &ddl, &ir, &live);

    let stmts = applier
        .sql_for(&Change::TypeChanged {
            table: TableName::new("User".to_string()),
            column: "id".to_string(),
            from: "int".to_string(),
            to: "bigint".to_string(),
        })
        .unwrap();

    assert!(
        stmts.iter().any(|sql| sql.contains("AUTO_INCREMENT")),
        "expected the rewritten column to keep AUTO_INCREMENT: {stmts:?}"
    );
}

#[test]
fn sqlite_rebuild_does_not_insert_into_a_generated_column() {
    let ir = common::parse(
        r#"model Item {
  id       Int            @id
  price    Decimal(10, 2)
  quantity Int
  total    Decimal(12, 2) @computed(price * quantity, Stored)
}"#,
    )
    .unwrap();
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("Item".to_string()),
        columns: vec![
            LiveColumn {
                name: "id".to_string(),
                col_type: "integer".to_string(),
                nullable: false,
                default_value: None,
                generated_expr: None,
                computed_kind: None,
                check_expr: None,
                auto_increment: false,
                self_updating: false,
            },
            LiveColumn {
                name: "price".to_string(),
                col_type: "text".to_string(),
                nullable: false,
                default_value: None,
                generated_expr: None,
                computed_kind: None,
                check_expr: None,
                auto_increment: false,
                self_updating: false,
            },
            LiveColumn {
                name: "quantity".to_string(),
                col_type: "integer".to_string(),
                nullable: false,
                default_value: None,
                generated_expr: None,
                computed_kind: None,
                check_expr: None,
                auto_increment: false,
                self_updating: false,
            },
            LiveColumn {
                name: "total".to_string(),
                col_type: "decimal(12, 2)".to_string(),
                nullable: true,
                default_value: None,
                generated_expr: Some("price * quantity".to_string()),
                computed_kind: Some(nautilus_migrate::live::ComputedKind::Stored),
                check_expr: None,
                auto_increment: false,
                self_updating: false,
            },
        ],
        primary_key: vec!["id".to_string()],
        indexes: vec![],
        check_constraints: vec![],
        foreign_keys: vec![],
    }]);

    let ddl = DdlGenerator::new(DatabaseProvider::Sqlite);
    let applier = DiffApplier::new(DatabaseProvider::Sqlite, &ddl, &ir, &live);

    let stmts = applier
        .sql_for(&Change::NullabilityChanged {
            table: TableName::new("Item".to_string()),
            column: "total".to_string(),
            now_required: true,
        })
        .unwrap();

    let insert = stmts
        .iter()
        .find(|s| s.starts_with("INSERT INTO"))
        .unwrap_or_else(|| panic!("the rebuild must copy the rows: {stmts:?}"));
    assert!(
        !insert.contains("\"total\""),
        "SQLite refuses an INSERT naming a generated column: {insert}"
    );
    for column in ["\"id\"", "\"price\"", "\"quantity\""] {
        assert!(
            insert.contains(column),
            "the rebuild must still copy {column}: {insert}"
        );
    }

    let table = TableName::new("Item");
    let mut before_add = live.clone();
    before_add.tables.get_mut(&table).unwrap().columns.pop();
    let adding = DiffApplier::new(DatabaseProvider::Sqlite, &ddl, &ir, &before_add);
    let field = ir.models["Item"].find_field("total").unwrap().clone();
    let stmts = adding
        .sql_for(&Change::AddedColumn { table, field })
        .unwrap();
    assert!(stmts[0].contains("AS (price * quantity) STORED"));
    assert!(stmts[1].starts_with("INSERT INTO"));
    assert!(!stmts[1].contains("\"total\""));
}
