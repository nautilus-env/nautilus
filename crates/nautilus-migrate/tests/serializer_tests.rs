use nautilus_core::TableName;
mod common;

use nautilus_migrate::live::{
    ComputedKind, LiveColumn, LiveCompositeField, LiveCompositeType, LiveExtension, LiveForeignKey,
    LiveIndex, LiveIndexKind, LiveSchema, LiveTable,
};
use nautilus_migrate::{
    DatabaseProvider, PullNameCase, PullNamingOptions, serialize_live_schema,
    serialize_live_schema_with_options,
};
use nautilus_schema::ir::{
    BasicIndexType, DefaultValue, PgvectorIndex, PgvectorIndexOptions, PgvectorMethod,
    PgvectorOpClass, ResolvedFieldType, ScalarType,
};

#[test]
fn serialises_single_table() {
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("users".to_string()),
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
                name: "email".to_string(),
                col_type: "text".to_string(),
                nullable: false,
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

    let out = serialize_live_schema(
        &live,
        DatabaseProvider::Postgres,
        "postgres://localhost/test",
    );

    assert!(out.contains("datasource db {"));
    assert!(out.contains("provider = \"postgresql\""));
    assert!(out.contains("model Users {"));
    assert!(out.contains("@id"));
    assert!(out.contains("@@map(\"users\")"));
}

#[test]
fn pulled_datasources_round_trip_through_typed_providers() {
    for (provider, url, name) in [
        (
            DatabaseProvider::Postgres,
            "postgres://localhost/db",
            "postgresql",
        ),
        (DatabaseProvider::Mysql, "mysql://localhost/db", "mysql"),
        (DatabaseProvider::Sqlite, "sqlite:test.db", "sqlite"),
    ] {
        let output = serialize_live_schema(&LiveSchema::default(), provider, url);
        let datasource = common::parse(&output).unwrap().datasource.unwrap();
        assert_eq!(datasource.provider, name);
        assert_eq!(datasource.url, url);
        let parsed = datasource
            .provider
            .parse::<nautilus_schema::ir::DatabaseProvider>()
            .unwrap();
        assert_eq!(DatabaseProvider::from(parsed), provider);
    }
}

#[test]
fn serialises_postgres_extensions_in_datasource_block() {
    let mut live = LiveSchema::default();
    live.extensions.insert(
        "uuid-ossp".to_string(),
        LiveExtension {
            version: "1.1".to_string(),
            schema: "public".to_string(),
        },
    );
    live.extensions.insert(
        "pg_trgm".to_string(),
        LiveExtension {
            version: "1.6".to_string(),
            schema: "public".to_string(),
        },
    );

    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");
    let datasource = common::parse(&out)
        .unwrap()
        .datasource
        .expect("datasource IR");

    assert!(
        out.contains("extensions = [pg_trgm, \"uuid-ossp\"]"),
        "{out}"
    );
    let names: Vec<&str> = datasource
        .extensions
        .iter()
        .map(|e| e.name.as_str())
        .collect();
    assert_eq!(names, vec!["pg_trgm", "uuid-ossp"]);
}

#[test]
fn serialises_jsonb_columns_without_degrading_to_json() {
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("events".to_string()),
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
                name: "payload".to_string(),
                col_type: "jsonb".to_string(),
                nullable: false,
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

    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");
    let schema = common::parse(&out).expect("schema should parse");
    let field = schema
        .models
        .get("Events")
        .expect("Events model missing")
        .fields
        .iter()
        .find(|field| field.logical_name == "payload")
        .expect("payload field missing");

    assert!(
        out.lines()
            .any(|line| line.contains("payload") && line.contains("Jsonb")),
        "{out}"
    );
    assert!(matches!(
        field.field_type,
        ResolvedFieldType::Scalar(ScalarType::Jsonb)
    ));
}

#[test]
fn serialises_pgvector_columns_with_dimension() {
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("embeddings".to_string()),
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
                name: "vector".to_string(),
                col_type: "vector(1536)".to_string(),
                nullable: false,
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

    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");
    let schema = common::parse(&out).expect("schema should parse");
    let field = schema
        .models
        .get("Embeddings")
        .expect("Embeddings model missing")
        .fields
        .iter()
        .find(|field| field.logical_name == "vector")
        .expect("vector field missing");

    assert!(
        out.lines()
            .any(|line| line.contains("vector") && line.contains("Vector(1536)")),
        "{out}"
    );
    assert!(matches!(
        field.field_type,
        ResolvedFieldType::Scalar(ScalarType::Vector { dimension: 1536 })
    ));
}

#[test]
fn serialises_postgis_columns() {
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("places".to_string()),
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
                name: "geom".to_string(),
                col_type: "geometry".to_string(),
                nullable: false,
                default_value: None,
                generated_expr: None,
                computed_kind: None,
                check_expr: None,
                auto_increment: false,
                self_updating: false,
            },
            LiveColumn {
                name: "geog".to_string(),
                col_type: "geography(Point,4326)".to_string(),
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

    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");
    let schema = common::parse(&out).expect("schema should parse");
    let model = schema.models.get("Places").expect("Places model missing");

    assert!(
        out.lines()
            .any(|line| line.contains("geom") && line.contains("Geometry")),
        "{out}"
    );
    assert!(
        out.lines()
            .any(|line| line.contains("geog") && line.contains("Geography")),
        "{out}"
    );
    assert!(matches!(
        model
            .fields
            .iter()
            .find(|field| field.logical_name == "geom")
            .expect("geom field missing")
            .field_type,
        ResolvedFieldType::Scalar(ScalarType::Geometry)
    ));
    assert!(matches!(
        model
            .fields
            .iter()
            .find(|field| field.logical_name == "geog")
            .expect("geog field missing")
            .field_type,
        ResolvedFieldType::Scalar(ScalarType::Geography)
    ));
}

#[test]
fn serialises_nullable_column() {
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("posts".to_string()),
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
                name: "body".to_string(),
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

    let out = serialize_live_schema(&live, DatabaseProvider::Sqlite, "sqlite:test.db");

    assert!(out.contains("String?"));
}

#[test]
fn serialises_nullable_array_without_optional_marker() {
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("posts".to_string()),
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
                name: "tags".to_string(),
                col_type: "text[]".to_string(),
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

    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");

    assert!(out.contains("String[]"));
    assert!(!out.contains("String[]?"));
}

#[test]
fn serialises_not_null_array_with_not_null_marker() {
    let column = |name: &str, col_type: &str, nullable: bool| LiveColumn {
        name: name.to_string(),
        col_type: col_type.to_string(),
        nullable,
        default_value: None,
        generated_expr: None,
        computed_kind: None,
        check_expr: None,
        auto_increment: false,
        self_updating: false,
    };
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("posts".to_string()),
        columns: vec![
            column("id", "integer", false),
            column("tags", "text[]", false),
            column("scores", "integer[]", true),
        ],
        primary_key: vec!["id".to_string()],
        indexes: vec![],
        check_constraints: vec![],
        foreign_keys: vec![],
    }]);

    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");

    let line = |field: &str| {
        out.lines()
            .map(|line| line.split_whitespace().collect::<Vec<_>>())
            .find(|words| words.first() == Some(&field))
            .unwrap_or_else(|| panic!("no {field} in\n{out}"))
    };
    assert_eq!(line("tags"), ["tags", "String[]!"]);
    assert_eq!(line("scores"), ["scores", "Int[]"]);
    let pulled = common::parse(&out).unwrap();
    let fields = &pulled.models["Posts"].fields;
    assert!(fields[1].is_array && fields[1].is_required);
    assert!(fields[2].is_array && !fields[2].is_required);
}

#[test]
fn serialises_composite_pk() {
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("order_items".to_string()),
        columns: vec![
            LiveColumn {
                name: "order_id".to_string(),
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
                name: "product_id".to_string(),
                col_type: "integer".to_string(),
                nullable: false,
                default_value: None,
                generated_expr: None,
                computed_kind: None,
                check_expr: None,
                auto_increment: false,
                self_updating: false,
            },
        ],
        primary_key: vec!["order_id".to_string(), "product_id".to_string()],
        indexes: vec![],
        check_constraints: vec![],
        foreign_keys: vec![],
    }]);

    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");

    assert!(out.contains("@@id([order_id, product_id])"));
    let lines: Vec<&str> = out.lines().collect();
    let has_standalone_id = lines.iter().any(|l| {
        let trimmed = l.trim();
        trimmed.contains("@id") && !trimmed.starts_with("@@id")
    });
    assert!(!has_standalone_id, "should not have per-column @id:\n{out}");
}

#[test]
fn serialises_indexes() {
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("users".to_string()),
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
        indexes: vec![
            LiveIndex {
                name: "idx_users_email".to_string(),
                columns: vec!["email".to_string()],
                orders: Vec::new(),
                unique: true,
                kind: LiveIndexKind::Unknown(None),
                predicate: None,
            },
            LiveIndex {
                name: "idx_users_name".to_string(),
                columns: vec!["name".to_string()],
                orders: Vec::new(),
                unique: false,
                kind: LiveIndexKind::Unknown(None),
                predicate: None,
            },
        ],
        check_constraints: vec![],
        foreign_keys: vec![],
    }]);

    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");

    assert!(out.contains("@@unique([email])"));
    assert!(out.contains("@@index([name])"));
}

#[test]
fn serialises_index_type_and_map() {
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("users".to_string()),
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
                name: "created_at".to_string(),
                col_type: "timestamp".to_string(),
                nullable: false,
                default_value: None,
                generated_expr: None,
                computed_kind: None,
                check_expr: None,
                auto_increment: false,
                self_updating: false,
            },
        ],
        primary_key: vec!["id".to_string()],
        indexes: vec![LiveIndex {
            name: "idx_users_created".to_string(),
            columns: vec!["created_at".to_string()],
            orders: Vec::new(),
            unique: false,
            kind: LiveIndexKind::Basic(BasicIndexType::Brin),
            predicate: None,
        }],
        check_constraints: vec![],
        foreign_keys: vec![],
    }]);

    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");

    assert!(out.contains("@@index([created_at], type: Brin, map: \"idx_users_created\")"));
}

#[test]
fn serialises_pgvector_index_options() {
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("embeddings".to_string()),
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
                name: "embedding".to_string(),
                col_type: "vector(3)".to_string(),
                nullable: false,
                default_value: None,
                generated_expr: None,
                computed_kind: None,
                check_expr: None,
                auto_increment: false,
                self_updating: false,
            },
        ],
        primary_key: vec!["id".to_string()],
        indexes: vec![LiveIndex {
            name: "idx_embeddings_embedding".to_string(),
            columns: vec!["embedding".to_string()],
            orders: Vec::new(),
            unique: false,
            kind: LiveIndexKind::Pgvector(PgvectorIndex {
                method: PgvectorMethod::Hnsw,
                opclass: Some(PgvectorOpClass::CosineOps),
                options: PgvectorIndexOptions {
                    m: Some(16),
                    ef_construction: Some(64),
                    lists: None,
                },
            }),
            predicate: None,
        }],
        check_constraints: vec![],
        foreign_keys: vec![],
    }]);

    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");

    assert!(
        out.contains(
            "@@index([embedding], type: Hnsw, opclass: vector_cosine_ops, m: 16, ef_construction: 64)"
        ),
        "actual output:\n{}",
        out
    );
}

#[test]
fn serialises_default_value() {
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("config".to_string()),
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
                name: "active".to_string(),
                col_type: "boolean".to_string(),
                nullable: false,
                default_value: Some("true".to_string()),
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

    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");

    assert!(out.contains("@default(true)"));
}

#[test]
fn serialises_autoincrement_default() {
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("users".to_string()),
        columns: vec![LiveColumn {
            name: "id".to_string(),
            col_type: "integer".to_string(),
            nullable: false,
            default_value: Some("nextval('users_id_seq')".to_string()),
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

    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");

    assert!(out.contains("@default(autoincrement())"));
}

#[test]
fn serialises_computed_column() {
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("orders".to_string()),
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
                name: "total".to_string(),
                col_type: "integer".to_string(),
                nullable: true,
                default_value: None,
                generated_expr: Some("price * quantity".to_string()),
                computed_kind: Some(ComputedKind::Stored),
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

    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");

    assert!(out.contains("@computed(price * quantity, Stored)"));
    assert!(!out.contains("@default"));
}

#[test]
fn serialises_column_check_constraint() {
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("products".to_string()),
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
                col_type: "integer".to_string(),
                nullable: false,
                default_value: None,
                generated_expr: None,
                computed_kind: None,
                check_expr: Some("price > 0".to_string()),
                auto_increment: false,
                self_updating: false,
            },
        ],
        primary_key: vec!["id".to_string()],
        indexes: vec![],
        check_constraints: vec![],
        foreign_keys: vec![],
    }]);

    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");

    assert!(out.contains("@check(price > 0)"));
}

#[test]
fn serialises_table_check_constraint() {
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("events".to_string()),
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
                name: "start_date".to_string(),
                col_type: "timestamp".to_string(),
                nullable: false,
                default_value: None,
                generated_expr: None,
                computed_kind: None,
                check_expr: None,
                auto_increment: false,
                self_updating: false,
            },
            LiveColumn {
                name: "end_date".to_string(),
                col_type: "timestamp".to_string(),
                nullable: false,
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
        check_constraints: vec!["start_date < end_date".to_string()],
        foreign_keys: vec![],
    }]);

    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");

    assert!(out.contains("@@check(start_date < end_date)"));
}

#[test]
fn serialises_and_reparses_computed_column_with_sql_string_literal() {
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("users".to_string()),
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
                name: "first_name".to_string(),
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
                name: "last_name".to_string(),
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
                name: "display_name".to_string(),
                col_type: "text".to_string(),
                nullable: true,
                default_value: None,
                generated_expr: Some("first_name || ' ' || last_name".to_string()),
                computed_kind: Some(ComputedKind::Stored),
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

    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");
    let ir = common::parse(&out).unwrap();
    let users = ir.models.get("Users").unwrap();
    let display_name = users.find_field("display_name").unwrap();

    assert!(matches!(
        &display_name.computed,
        Some((expr, ComputedKind::Stored)) if expr == r#""first_name" || ' ' || "last_name""#
    ));
}

#[test]
fn serialises_and_reparses_check_constraints_with_sql_string_literals() {
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("accounts".to_string()),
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
                name: "status".to_string(),
                col_type: "text".to_string(),
                nullable: false,
                default_value: None,
                generated_expr: None,
                computed_kind: None,
                check_expr: Some("status IN ['Draft', 'PUBLISHED']".to_string()),
                auto_increment: false,
                self_updating: false,
            },
            LiveColumn {
                name: "role".to_string(),
                col_type: "text".to_string(),
                nullable: false,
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
        check_constraints: vec!["role IN ['ADMIN', 'User']".to_string()],
        foreign_keys: vec![],
    }]);

    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");
    let ir = common::parse(&out).unwrap();
    let accounts = ir.models.get("Accounts").unwrap();
    let status = accounts.find_field("status").unwrap();

    assert_eq!(
        status.check.as_deref(),
        Some(r#""status" IN ('Draft', 'PUBLISHED')"#)
    );
    assert_eq!(
        accounts.check_constraints,
        vec![r#""role" IN ('ADMIN', 'User')"#]
    );
}

#[test]
fn serialises_and_reparses_postgres_composites_and_arrays() {
    let mut live = LiveSchema::default();

    live.enums.insert(
        "status".to_string(),
        vec!["ACTIVE".to_string(), "INACTIVE".to_string()],
    );
    live.composite_types.insert(
        "address".to_string(),
        LiveCompositeType {
            name: "address".to_string(),
            fields: vec![
                LiveCompositeField {
                    name: "street".to_string(),
                    col_type: "text".to_string(),
                },
                LiveCompositeField {
                    name: "zip_code".to_string(),
                    col_type: "integer".to_string(),
                },
                LiveCompositeField {
                    name: "status".to_string(),
                    col_type: "status".to_string(),
                },
            ],
        },
    );
    live.tables.insert(
        TableName::new("profiles".to_string()),
        LiveTable {
            name: TableName::new("profiles".to_string()),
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
                    name: "primary_address".to_string(),
                    col_type: "address".to_string(),
                    nullable: false,
                    default_value: None,
                    generated_expr: None,
                    computed_kind: None,
                    check_expr: None,
                    auto_increment: false,
                    self_updating: false,
                },
                LiveColumn {
                    name: "previous_addresses".to_string(),
                    col_type: "address[]".to_string(),
                    nullable: false,
                    default_value: None,
                    generated_expr: None,
                    computed_kind: None,
                    check_expr: None,
                    auto_increment: false,
                    self_updating: false,
                },
                LiveColumn {
                    name: "status_history".to_string(),
                    col_type: "status[]".to_string(),
                    nullable: false,
                    default_value: None,
                    generated_expr: None,
                    computed_kind: None,
                    check_expr: None,
                    auto_increment: false,
                    self_updating: false,
                },
                LiveColumn {
                    name: "lucky_numbers".to_string(),
                    col_type: "integer[]".to_string(),
                    nullable: false,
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
        },
    );

    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");
    let ir = common::parse(&out).unwrap();

    let address = ir.composite_types.get("Address").unwrap();
    assert_eq!(address.fields.len(), 3);
    assert!(matches!(
        &address.fields[2].field_type,
        ResolvedFieldType::Enum { enum_name, .. } if enum_name == "Status"
    ));

    let profiles = ir.models.get("Profiles").unwrap();

    let primary_address = profiles.find_field("primary_address").unwrap();
    assert!(matches!(
        &primary_address.field_type,
        ResolvedFieldType::CompositeType { type_name, .. } if type_name == "Address"
    ));
    assert!(!primary_address.is_array);

    let previous_addresses = profiles.find_field("previous_addresses").unwrap();
    assert!(matches!(
        &previous_addresses.field_type,
        ResolvedFieldType::CompositeType { type_name, .. } if type_name == "Address"
    ));
    assert!(previous_addresses.is_array);

    let status_history = profiles.find_field("status_history").unwrap();
    assert!(matches!(
        &status_history.field_type,
        ResolvedFieldType::Enum { enum_name, .. } if enum_name == "Status"
    ));
    assert!(status_history.is_array);

    let lucky_numbers = profiles.find_field("lucky_numbers").unwrap();
    assert!(matches!(
        &lucky_numbers.field_type,
        ResolvedFieldType::Scalar(ScalarType::Int)
    ));
    assert!(lucky_numbers.is_array);
}

#[test]
fn serialises_varchar_lengths() {
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("users".to_string()),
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
                name: "username".to_string(),
                col_type: "varchar(30)".to_string(),
                nullable: false,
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

    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");

    assert!(out.contains("VarChar(30)"));
}

#[test]
fn serialises_relation_actions_with_schema_casing() {
    let live = common::make_live_schema(vec![
        LiveTable {
            name: TableName::new("users".to_string()),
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
        },
        LiveTable {
            name: TableName::new("posts".to_string()),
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
                    name: "user_id".to_string(),
                    col_type: "integer".to_string(),
                    nullable: false,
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
            foreign_keys: vec![LiveForeignKey {
                constraint_name: "fk_posts_user_id".to_string(),
                columns: vec!["user_id".to_string()],
                referenced_table: TableName::new("users".to_string()),
                referenced_columns: vec!["id".to_string()],
                on_delete: Some("CASCADE".to_string()),
                on_update: Some("SET NULL".to_string()),
            }],
        },
    ]);

    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");

    assert!(out.contains("onDelete: Cascade"));
    assert!(out.contains("onUpdate: SetNull"));
}

#[test]
fn serialises_one_to_one_back_reference_as_optional_scalar() {
    let live = common::make_live_schema(vec![
        LiveTable {
            name: TableName::new("users".to_string()),
            columns: vec![LiveColumn {
                name: "id".to_string(),
                col_type: "uuid".to_string(),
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
        },
        LiveTable {
            name: TableName::new("profiles".to_string()),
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
                    name: "user_id".to_string(),
                    col_type: "uuid".to_string(),
                    nullable: false,
                    default_value: None,
                    generated_expr: None,
                    computed_kind: None,
                    check_expr: None,
                    auto_increment: false,
                    self_updating: false,
                },
            ],
            primary_key: vec!["id".to_string()],
            indexes: vec![LiveIndex {
                name: "idx_profiles_user_id".to_string(),
                columns: vec!["user_id".to_string()],
                orders: Vec::new(),
                unique: true,
                kind: LiveIndexKind::Basic(BasicIndexType::BTree),
                predicate: None,
            }],
            check_constraints: vec![],
            foreign_keys: vec![LiveForeignKey {
                constraint_name: "fk_profiles_user_id".to_string(),
                columns: vec!["user_id".to_string()],
                referenced_table: TableName::new("users".to_string()),
                referenced_columns: vec!["id".to_string()],
                on_delete: Some("CASCADE".to_string()),
                on_update: None,
            }],
        },
    ]);

    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");

    assert!(out.contains("\n  profile  Profiles?\n"));
    assert!(!out.contains("\n  profiles  Profiles[]\n"));
}

#[test]
fn serialises_mixed_case_postgres_enum_columns_and_defaults() {
    let mut live = LiveSchema::default();
    live.enums.insert(
        "ToneType".to_string(),
        vec![
            "FORMAL".to_string(),
            "INFORMAL".to_string(),
            "FRIENDLY".to_string(),
        ],
    );
    live.tables.insert(
        TableName::new("Agent".to_string()),
        LiveTable {
            name: TableName::new("Agent".to_string()),
            columns: vec![
                LiveColumn {
                    name: "id".to_string(),
                    col_type: "uuid".to_string(),
                    nullable: false,
                    default_value: Some("gen_random_uuid()".to_string()),
                    generated_expr: None,
                    computed_kind: None,
                    check_expr: None,
                    auto_increment: false,
                    self_updating: false,
                },
                LiveColumn {
                    name: "tone".to_string(),
                    col_type: "tonetype".to_string(),
                    nullable: false,
                    default_value: Some("'FRIENDLY'".to_string()),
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
        },
    );

    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");
    let ir = common::parse(&out).unwrap();
    let agent = ir.models.get("Agent").unwrap();
    let tone = agent.find_field("tone").unwrap();

    assert!(matches!(
        &tone.field_type,
        ResolvedFieldType::Enum { enum_name, .. } if enum_name == "ToneType"
    ));
    assert!(matches!(
        &tone.default_value,
        Some(DefaultValue::EnumVariant(variant)) if variant == "FRIENDLY"
    ));
}

#[test]
fn serialises_uuidv7_default() {
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("users".to_string()),
        columns: vec![LiveColumn {
            name: "id".to_string(),
            col_type: "uuid".to_string(),
            nullable: false,
            default_value: Some("uuidv7()".to_string()),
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

    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");
    let ir = common::parse(&out).unwrap();
    let users = ir.models.get("Users").unwrap();
    let id = users.find_field("id").unwrap();

    assert!(out.contains("@default(uuidv7())"));
    assert!(matches!(
        &id.default_value,
        Some(DefaultValue::Function(call)) if call.name == "uuidv7"
    ));
}

#[test]
fn serialises_ambiguous_relations_with_explicit_names() {
    let live = common::make_live_schema(vec![
        LiveTable {
            name: TableName::new("App".to_string()),
            columns: vec![
                LiveColumn {
                    name: "id".to_string(),
                    col_type: "uuid".to_string(),
                    nullable: false,
                    default_value: None,
                    generated_expr: None,
                    computed_kind: None,
                    check_expr: None,
                    auto_increment: false,
                    self_updating: false,
                },
                LiveColumn {
                    name: "current_version_id".to_string(),
                    col_type: "uuid".to_string(),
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
            indexes: vec![LiveIndex {
                name: "idx_App_current_version_id".to_string(),
                columns: vec!["current_version_id".to_string()],
                orders: Vec::new(),
                unique: true,
                kind: LiveIndexKind::Basic(BasicIndexType::BTree),
                predicate: None,
            }],
            check_constraints: vec![],
            foreign_keys: vec![LiveForeignKey {
                constraint_name: "App_current_version_id_fkey".to_string(),
                columns: vec!["current_version_id".to_string()],
                referenced_table: TableName::new("History".to_string()),
                referenced_columns: vec!["id".to_string()],
                on_delete: Some("SET NULL".to_string()),
                on_update: Some("CASCADE".to_string()),
            }],
        },
        LiveTable {
            name: TableName::new("History".to_string()),
            columns: vec![
                LiveColumn {
                    name: "id".to_string(),
                    col_type: "uuid".to_string(),
                    nullable: false,
                    default_value: None,
                    generated_expr: None,
                    computed_kind: None,
                    check_expr: None,
                    auto_increment: false,
                    self_updating: false,
                },
                LiveColumn {
                    name: "app_id".to_string(),
                    col_type: "uuid".to_string(),
                    nullable: false,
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
            foreign_keys: vec![LiveForeignKey {
                constraint_name: "History_app_id_fkey".to_string(),
                columns: vec!["app_id".to_string()],
                referenced_table: TableName::new("App".to_string()),
                referenced_columns: vec!["id".to_string()],
                on_delete: Some("CASCADE".to_string()),
                on_update: Some("CASCADE".to_string()),
            }],
        },
    ]);

    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");
    let ir = common::parse(&out).unwrap();

    let app = ir.models.get("App").unwrap();
    let current_version = app.find_field("current_version").unwrap();
    let histories = app.find_field("histories").unwrap();
    let history = ir.models.get("History").unwrap();
    let app_field = history.find_field("app").unwrap();
    let app_current_version = history.find_field("app_current_version").unwrap();

    assert!(matches!(
        &current_version.field_type,
        ResolvedFieldType::Relation(rel) if rel.name.as_deref() == Some("App_current_version")
    ));
    assert!(matches!(
        &histories.field_type,
        ResolvedFieldType::Relation(rel) if rel.name.as_deref() == Some("History_app")
    ));
    assert!(matches!(
        &app_field.field_type,
        ResolvedFieldType::Relation(rel) if rel.name.as_deref() == Some("History_app")
    ));
    assert!(matches!(
        &app_current_version.field_type,
        ResolvedFieldType::Relation(rel) if rel.name.as_deref() == Some("App_current_version")
    ));
}

#[test]
fn serialises_self_relations_with_explicit_names() {
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("Folder".to_string()),
        columns: vec![
            LiveColumn {
                name: "id".to_string(),
                col_type: "uuid".to_string(),
                nullable: false,
                default_value: None,
                generated_expr: None,
                computed_kind: None,
                check_expr: None,
                auto_increment: false,
                self_updating: false,
            },
            LiveColumn {
                name: "parent_id".to_string(),
                col_type: "uuid".to_string(),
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
        foreign_keys: vec![LiveForeignKey {
            constraint_name: "Folder_parent_id_fkey".to_string(),
            columns: vec!["parent_id".to_string()],
            referenced_table: TableName::new("Folder".to_string()),
            referenced_columns: vec!["id".to_string()],
            on_delete: Some("CASCADE".to_string()),
            on_update: Some("CASCADE".to_string()),
        }],
    }]);

    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");
    let ir = common::parse(&out).unwrap();
    let folder = ir.models.get("Folder").unwrap();
    let parent = folder.find_field("parent").unwrap();
    let folders = folder.find_field("folders").unwrap();

    assert!(matches!(
        &parent.field_type,
        ResolvedFieldType::Relation(rel) if rel.name.as_deref() == Some("Folder_parent")
    ));
    assert!(matches!(
        &folders.field_type,
        ResolvedFieldType::Relation(rel) if rel.name.is_none()
    ));
}

#[test]
fn serialises_custom_model_and_field_case_with_maps() {
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("APICollection".to_string()),
        columns: vec![
            LiveColumn {
                name: "id".to_string(),
                col_type: "uuid".to_string(),
                nullable: false,
                default_value: None,
                generated_expr: None,
                computed_kind: None,
                check_expr: None,
                auto_increment: false,
                self_updating: false,
            },
            LiveColumn {
                name: "created_at".to_string(),
                col_type: "timestamp".to_string(),
                nullable: false,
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

    let out = serialize_live_schema_with_options(
        &live,
        DatabaseProvider::Postgres,
        "postgres://localhost/db",
        PullNamingOptions {
            model_case: PullNameCase::Snake,
            field_case: PullNameCase::Pascal,
        },
    );

    assert!(out.contains("model api_collection {"));
    assert!(out.contains("CreatedAt  DateTime  @map(\"created_at\")"));
    assert!(out.contains("@@map(\"APICollection\")"));
}

#[test]
fn serialises_relations_with_logical_names_under_custom_case() {
    let live = common::make_live_schema(vec![
        LiveTable {
            name: TableName::new("Users".to_string()),
            columns: vec![LiveColumn {
                name: "id".to_string(),
                col_type: "uuid".to_string(),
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
        },
        LiveTable {
            name: TableName::new("BlogPosts".to_string()),
            columns: vec![
                LiveColumn {
                    name: "id".to_string(),
                    col_type: "uuid".to_string(),
                    nullable: false,
                    default_value: None,
                    generated_expr: None,
                    computed_kind: None,
                    check_expr: None,
                    auto_increment: false,
                    self_updating: false,
                },
                LiveColumn {
                    name: "author_id".to_string(),
                    col_type: "uuid".to_string(),
                    nullable: false,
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
            foreign_keys: vec![LiveForeignKey {
                constraint_name: "BlogPosts_author_id_fkey".to_string(),
                columns: vec!["author_id".to_string()],
                referenced_table: TableName::new("Users".to_string()),
                referenced_columns: vec!["id".to_string()],
                on_delete: Some("CASCADE".to_string()),
                on_update: Some("CASCADE".to_string()),
            }],
        },
    ]);

    let out = serialize_live_schema_with_options(
        &live,
        DatabaseProvider::Postgres,
        "postgres://localhost/db",
        PullNamingOptions {
            model_case: PullNameCase::Snake,
            field_case: PullNameCase::Pascal,
        },
    );

    assert!(out.contains("model blog_posts {"));
    assert!(out.contains("AuthorId  Uuid  @map(\"author_id\")"));
    assert!(out.contains(
        "Author  users  @relation(fields: [AuthorId], references: [Id], onDelete: Cascade, onUpdate: Cascade)"
    ));
}

#[test]
fn serialises_reserved_field_name_with_safe_logical_identifier() {
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("AppAgent".to_string()),
        columns: vec![
            LiveColumn {
                name: "id".to_string(),
                col_type: "uuid".to_string(),
                nullable: false,
                default_value: None,
                generated_expr: None,
                computed_kind: None,
                check_expr: None,
                auto_increment: false,
                self_updating: false,
            },
            LiveColumn {
                name: "model".to_string(),
                col_type: "text".to_string(),
                nullable: false,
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

    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");
    let ir = common::parse(&out).unwrap();
    let app_agent = ir.models.get("AppAgent").unwrap();

    assert!(out.contains("model_  String  @map(\"model\")"));
    assert!(app_agent.find_field("model_").is_some());
    assert!(app_agent.find_field("model").is_none());
}

/// MySQL keeps an enum inline in the column type, so a pulled schema used to
/// degrade the column to a plain string — and pushing that back proposed a
/// destructive downgrade to `varchar`.
#[test]
fn mysql_inline_enums_are_lifted_into_declarations() {
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("posts".to_string()),
        columns: vec![
            LiveColumn {
                name: "id".to_string(),
                col_type: "int".to_string(),
                nullable: false,
                default_value: None,
                generated_expr: None,
                computed_kind: None,
                check_expr: None,
                auto_increment: false,
                self_updating: false,
            },
            LiveColumn {
                name: "status".to_string(),
                col_type: "enum('DRAFT','PUBLISHED')".to_string(),
                nullable: false,
                default_value: Some("'DRAFT'".to_string()),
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

    let out = serialize_live_schema(&live, DatabaseProvider::Mysql, "env(\"DATABASE_URL\")");

    assert!(
        out.contains("enum PostsStatus {")
            && out.contains("  DRAFT")
            && out.contains("  PUBLISHED"),
        "the inline enum must become a declaration:\n{out}"
    );
    assert!(
        out.contains("PostsStatus"),
        "the column must reference the lifted enum:\n{out}"
    );
    assert!(
        out.contains("@default(DRAFT)"),
        "an enum default is a bare variant, not a string:\n{out}"
    );
}

/// A pulled schema is a file people commit, so the datasource must point at the
/// variable rather than embed a connection string carrying the password.
#[test]
fn an_env_reference_is_written_verbatim_into_the_datasource() {
    let live = common::make_live_schema(vec![]);

    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "env(\"DATABASE_URL\")");
    assert!(
        out.contains("url      = env(\"DATABASE_URL\")"),
        "expected an unquoted env() reference:\n{out}"
    );
    assert!(
        !out.contains("\"env("),
        "the reference must not be quoted as a literal:\n{out}"
    );

    let literal =
        serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");
    assert!(
        literal.contains("url      = \"postgres://localhost/db\""),
        "a literal URL is still quoted:\n{literal}"
    );
}

#[test]
fn pulls_a_mysql_auto_increment_key_back_as_autoincrement() {
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("Flagged".to_string()),
        columns: vec![
            LiveColumn {
                name: "id".to_string(),
                col_type: "int".to_string(),
                nullable: false,
                // MySQL leaves COLUMN_DEFAULT empty on an AUTO_INCREMENT column,
                // so there is no default expression to infer the key from.
                default_value: None,
                generated_expr: None,
                computed_kind: None,
                check_expr: None,
                auto_increment: true,
                self_updating: false,
            },
            LiveColumn {
                name: "active".to_string(),
                col_type: "boolean".to_string(),
                nullable: false,
                default_value: Some("1".to_string()),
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

    let schema = serialize_live_schema(&live, DatabaseProvider::Mysql, "DATABASE_URL");

    assert!(
        schema.contains("@default(autoincrement())"),
        "a pulled MySQL key must keep its generated id: {schema}"
    );
    assert!(
        schema.contains("@default(true)"),
        "a pulled boolean default must be a boolean literal: {schema}"
    );
    assert!(
        !schema.contains("@default(1)"),
        "a boolean column must not be pulled as a number default: {schema}"
    );
}

#[test]
fn pulls_a_mysql_on_update_column_back_as_updated_at() {
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("Doc".to_string()),
        columns: vec![
            LiveColumn {
                name: "id".to_string(),
                col_type: "int".to_string(),
                nullable: false,
                default_value: None,
                generated_expr: None,
                computed_kind: None,
                check_expr: None,
                auto_increment: true,
                self_updating: false,
            },
            LiveColumn {
                name: "created_at".to_string(),
                col_type: "datetime(6)".to_string(),
                nullable: false,
                default_value: Some("CURRENT_TIMESTAMP(6)".to_string()),
                generated_expr: None,
                computed_kind: None,
                check_expr: None,
                auto_increment: false,
                self_updating: false,
            },
            LiveColumn {
                name: "updated_at".to_string(),
                col_type: "datetime(6)".to_string(),
                nullable: false,
                default_value: Some("CURRENT_TIMESTAMP(6)".to_string()),
                generated_expr: None,
                computed_kind: None,
                check_expr: None,
                auto_increment: false,
                self_updating: true,
            },
        ],
        primary_key: vec!["id".to_string()],
        indexes: vec![],
        check_constraints: vec![],
        foreign_keys: vec![],
    }]);

    let schema = serialize_live_schema(&live, DatabaseProvider::Mysql, "DATABASE_URL");

    assert!(
        schema.contains("updated_at") && schema.contains("@updatedAt"),
        "an ON UPDATE column must be pulled back as @updatedAt: {schema}"
    );
    assert_eq!(
        schema.matches("@default(now())").count(),
        1,
        "only the plain CURRENT_TIMESTAMP column keeps @default(now()): {schema}"
    );
    nautilus_schema::validate_schema_source(&schema).unwrap_or_else(|e| {
        panic!(
            "pulled schema does not validate: {:?}
{}",
            e, schema
        )
    });
}

#[test]
fn serialises_partial_index_predicate_with_logical_field_names() {
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("tasks".to_string()),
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
                name: "is_done".to_string(),
                col_type: "boolean".to_string(),
                nullable: false,
                default_value: None,
                generated_expr: None,
                computed_kind: None,
                check_expr: None,
                auto_increment: false,
                self_updating: false,
            },
        ],
        primary_key: vec!["id".to_string()],
        indexes: vec![LiveIndex {
            name: "idx_tasks_is_done".to_string(),
            columns: vec!["is_done".to_string()],
            orders: Vec::new(),
            unique: false,
            kind: LiveIndexKind::Basic(BasicIndexType::BTree),
            predicate: Some("is_done = false".to_string()),
        }],
        check_constraints: vec![],
        foreign_keys: vec![],
    }]);

    let schema = serialize_live_schema_with_options(
        &live,
        DatabaseProvider::Postgres,
        "env(\"DATABASE_URL\")",
        PullNamingOptions {
            field_case: PullNameCase::Pascal,
            ..PullNamingOptions::default()
        },
    );

    assert!(
        schema.contains("where: IsDone = FALSE"),
        "expected the predicate on logical names, got:\n{}",
        schema
    );

    let parsed = nautilus_schema::validate_schema_source(&schema)
        .unwrap_or_else(|e| panic!("pulled schema does not re-parse: {:?}\n{}", e, schema));
    let model = parsed
        .ir
        .models
        .values()
        .find(|m| m.db_name == "tasks")
        .unwrap();
    assert_eq!(
        model.indexes[0].predicate.as_deref(),
        Some("\"is_done\" = FALSE")
    );
}

fn unmodellable_column(name: &str, col_type: &str, nullable: bool) -> LiveColumn {
    LiveColumn {
        name: name.to_string(),
        col_type: col_type.to_string(),
        nullable,
        default_value: None,
        generated_expr: None,
        computed_kind: None,
        check_expr: None,
        auto_increment: false,
        self_updating: false,
    }
}

#[test]
fn pull_preserves_keyless_tables_and_their_foreign_keys() {
    let live = common::make_live_schema(vec![
        LiveTable {
            name: TableName::new("legacy"),
            columns: vec![unmodellable_column("code", "integer", false)],
            primary_key: vec![],
            indexes: vec![LiveIndex {
                name: "legacy_code_key".to_string(),
                columns: vec!["code".to_string()],
                orders: Vec::new(),
                unique: true,
                kind: LiveIndexKind::Basic(BasicIndexType::BTree),
                predicate: None,
            }],
            check_constraints: vec![],
            foreign_keys: vec![],
        },
        LiveTable {
            name: TableName::new("entry"),
            columns: vec![
                unmodellable_column("id", "integer", false),
                unmodellable_column("legacy_code", "integer", false),
                unmodellable_column("note", "varchar(10)", true),
            ],
            primary_key: vec!["id".to_string()],
            indexes: vec![],
            check_constraints: vec![],
            foreign_keys: vec![LiveForeignKey {
                constraint_name: "entry_legacy_code_fkey".to_string(),
                columns: vec!["legacy_code".to_string()],
                referenced_table: TableName::new("legacy"),
                referenced_columns: vec!["code".to_string()],
                on_delete: Some("RESTRICT".to_string()),
                on_update: Some("CASCADE".to_string()),
            }],
        },
    ]);

    for (provider, url) in [
        (DatabaseProvider::Postgres, "postgresql://localhost/db"),
        (DatabaseProvider::Sqlite, "sqlite:test.db"),
    ] {
        let schema = serialize_live_schema(&live, provider, url);
        let ir = common::parse(&schema).unwrap_or_else(|e| panic!("{e}\n{schema}"));
        assert!(ir.models["Legacy"].is_ignored, "{schema}");
        assert!(!ir.models["Entry"].is_ignored, "{schema}");
        let changes = nautilus_migrate::SchemaDiff::compute(&live, &ir, provider);
        assert!(changes.is_empty(), "{changes:?}\n{schema}");
    }
}

#[test]
fn pull_does_not_schedule_type_changes_for_legacy_columns() {
    for (provider, url, cases) in [
        (
            DatabaseProvider::Mysql,
            "mysql://localhost/db",
            &[
                ("body", "text", None),
                ("count", "tinyint", None),
                ("legacy_date", "datetime", None),
                ("short_date", "datetime(3)", None),
                ("moment", "timestamp", None),
                ("clock", "time", None),
                ("bits", "varbinary(10)", None),
                ("picture", "longblob", None),
                ("small_body", "tinytext", None),
                ("medium_body", "mediumtext", None),
                ("long_body", "longtext", None),
                ("new_date", "datetime(6)", None),
                ("new_clock", "time(6)", None),
            ][..],
        ),
        (
            DatabaseProvider::Sqlite,
            "sqlite:legacy.db",
            &[
                ("enabled", "boolean", None),
                ("total", "bigint", None),
                ("amount", "numeric(10,2)", None),
            ][..],
        ),
        (
            DatabaseProvider::Postgres,
            "postgresql://localhost/db",
            &[("started_at", "timestamptz", Some("now()"))][..],
        ),
    ] {
        let id_type = if provider == DatabaseProvider::Mysql {
            "int"
        } else {
            "integer"
        };
        let mut columns = vec![unmodellable_column("id", id_type, false)];
        columns.extend(cases.iter().map(|(name, sql_type, default)| LiveColumn {
            default_value: default.map(str::to_string),
            ..unmodellable_column(name, sql_type, true)
        }));
        let live = common::make_live_schema(vec![LiveTable {
            name: TableName::new("legacy"),
            columns,
            primary_key: vec!["id".to_string()],
            indexes: vec![],
            check_constraints: vec![],
            foreign_keys: vec![],
        }]);

        let schema = serialize_live_schema(&live, provider, url);
        let ir = common::parse(&schema).unwrap_or_else(|e| panic!("{e}\n{schema}"));
        let changes = nautilus_migrate::SchemaDiff::compute(&live, &ir, provider);
        assert!(changes.is_empty(), "{provider:?}: {changes:?}\n{schema}");
        assert!(!ir.models["Legacy"].is_ignored, "{schema}");
        if provider == DatabaseProvider::Mysql {
            let legacy = &ir.models["Legacy"];
            assert!(legacy.find_field("body").unwrap().is_ignored, "{schema}");
            assert!(
                !legacy.find_field("new_date").unwrap().is_ignored,
                "{schema}"
            );
            assert!(
                !legacy.find_field("new_clock").unwrap().is_ignored,
                "{schema}"
            );
        }
    }
}

#[test]
fn pull_marks_an_unmodellable_nullable_column_ignored() {
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("device".to_string()),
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
            unmodellable_column("name", "text", false),
            unmodellable_column("uptime", "money", true),
        ],
        primary_key: vec!["id".to_string()],
        indexes: vec![LiveIndex {
            name: "idx_device_uptime".to_string(),
            columns: vec!["uptime".to_string()],
            orders: Vec::new(),
            unique: false,
            kind: LiveIndexKind::Basic(BasicIndexType::BTree),
            predicate: None,
        }],
        check_constraints: vec!["uptime > 0".to_string()],
        foreign_keys: vec![],
    }]);

    let schema = serialize_live_schema(&live, DatabaseProvider::Postgres, "env(\"DATABASE_URL\")");

    assert!(schema.contains("@ignore"), "got:\n{}", schema);
    assert!(
        !schema.contains("@@ignore"),
        "a nullable unmodellable column must not force @@ignore:\n{}",
        schema
    );
    assert!(
        !schema.contains("@@index([uptime])"),
        "an index over an ignored column must not be declared:\n{}",
        schema
    );
    assert!(
        !schema.contains("@@check"),
        "a check over an ignored column must not be declared:\n{}",
        schema
    );

    nautilus_schema::validate_schema_source(&schema)
        .unwrap_or_else(|e| panic!("pulled schema does not validate: {:?}\n{}", e, schema));
}

#[test]
fn pull_marks_a_table_with_a_required_unmodellable_column_ignored() {
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("legacy_audit".to_string()),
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
            unmodellable_column("span", "money", false),
        ],
        primary_key: vec!["id".to_string()],
        indexes: vec![],
        check_constraints: vec![],
        foreign_keys: vec![],
    }]);

    let schema = serialize_live_schema(&live, DatabaseProvider::Postgres, "env(\"DATABASE_URL\")");

    assert!(schema.contains("@@ignore"), "got:\n{}", schema);
    nautilus_schema::validate_schema_source(&schema)
        .unwrap_or_else(|e| panic!("pulled schema does not validate: {:?}\n{}", e, schema));
}

#[test]
fn unparseable_checks_are_pulled_as_raw_predicates_that_reparse() {
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("device".to_string()),
        columns: vec![
            LiveColumn {
                name: "id".to_string(),
                col_type: "integer".to_string(),
                nullable: false,
                default_value: None,
                generated_expr: None,
                computed_kind: None,
                check_expr: None,
                auto_increment: true,
                self_updating: false,
            },
            LiveColumn {
                name: "notes".to_string(),
                col_type: "text".to_string(),
                nullable: true,
                default_value: None,
                generated_expr: None,
                computed_kind: None,
                check_expr: Some("notes IS NULL OR length(notes) > 3".to_string()),
                auto_increment: false,
                self_updating: false,
            },
        ],
        primary_key: vec!["id".to_string()],
        indexes: vec![],
        check_constraints: vec!["upper(name) LIKE 'DEV%'".to_string()],
        foreign_keys: vec![],
    }]);

    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");

    assert!(
        out.contains("@check(\"notes IS NULL OR length(notes) > 3\")"),
        "{out}"
    );
    assert!(
        out.contains("@@check(\"upper(name) LIKE 'DEV%'\")"),
        "{out}"
    );

    let ir = common::parse(&out).expect("pulled schema must reparse");
    let (_, model) = ir
        .models
        .iter()
        .find(|(_, m)| m.db_name == "device")
        .expect("device model");
    assert_eq!(
        model.check_constraints,
        vec!["upper(name) LIKE 'DEV%'".to_string()]
    );
    let notes = model
        .fields
        .iter()
        .find(|f| f.db_name == "notes")
        .expect("notes field");
    assert_eq!(
        notes.check.as_deref(),
        Some("notes IS NULL OR length(notes) > 3")
    );
}

#[test]
fn raw_predicates_are_written_back_as_sql_in_lists() {
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("tasks".to_string()),
        columns: vec![LiveColumn {
            name: "id".to_string(),
            col_type: "integer".to_string(),
            nullable: false,
            default_value: None,
            generated_expr: None,
            computed_kind: None,
            check_expr: None,
            auto_increment: true,
            self_updating: false,
        }],
        primary_key: vec!["id".to_string()],
        indexes: vec![],
        check_constraints: vec!["status IN ['A', 'B'] AND notes IS NOT NULL".to_string()],
        foreign_keys: vec![],
    }]);

    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");

    assert!(
        out.contains("@@check(\"status IN ('A', 'B') AND notes IS NOT NULL\")"),
        "{out}"
    );
    common::parse(&out).expect("pulled schema must reparse");
}

#[test]
fn serialises_names_carrying_a_quote_so_the_schema_reparses() {
    let live = common::make_live_schema(vec![LiveTable {
        name: TableName::new("we\"ird".to_string()),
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

    let out = serialize_live_schema(
        &live,
        DatabaseProvider::Postgres,
        "postgres://localhost/test",
    );

    assert!(out.contains("@@map(\"we\\\"ird\")"), "{out}");

    let ir = common::parse(&out).expect("schema should reparse");
    assert!(ir.models.values().any(|m| m.db_name == "we\"ird"));
}
