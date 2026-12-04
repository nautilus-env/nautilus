mod common;

use common::{call_rpc_json, call_rpc_response, parse_ir, sqlite_state};
use nautilus_engine::EngineState;
use nautilus_migrate::{
    DatabaseProvider, DdlGenerator, SchemaDiff, SchemaInspector, serialize_live_schema,
};
use nautilus_protocol::{
    PROTOCOL_VERSION, QUERY_AGGREGATE, QUERY_CREATE, QUERY_CREATE_MANY, QUERY_FIND_MANY,
    QUERY_GROUP_BY, QUERY_RAW, QUERY_UPDATE, error::ERR_INVALID_REQUEST_PARAMS,
};
use serde_json::{Value, json};

fn schema(provider: &str) -> String {
    let storage = if provider == "postgresql" {
        ""
    } else {
        "@store(json)"
    };
    format!(
        r#"
datasource db {{
  provider = "{provider}"
  url = env("DATABASE_URL")
}}

enum ShipmentStage {{
  READY @map("SENT")
  SENT @map("arrived")
  DELAYED @map("It's  slow \\ :: $$")
}}

model Shipment {{
  id Int @id
  stage ShipmentStage @default(DELAYED)
  history ShipmentStage[] @default([READY, SENT]) {storage}
  @@map("mapped_enum_shipments")
}}
"#
    )
}

async fn exercise(state: &EngineState) {
    let created = call_rpc_json(
        state,
        QUERY_CREATE,
        json!({
            "protocolVersion": PROTOCOL_VERSION, "model": "Shipment", "data": {"id": 1}
        }),
    )
    .await;
    assert_eq!(
        created["data"][0]["mapped_enum_shipments__stage"],
        "DELAYED"
    );
    assert_eq!(
        created["data"][0]["mapped_enum_shipments__history"],
        json!(["READY", "SENT"])
    );

    let physical_label = call_rpc_json(
        state,
        QUERY_RAW,
        json!({
            "protocolVersion": PROTOCOL_VERSION, "sql": "SELECT stage FROM mapped_enum_shipments"
        }),
    )
    .await;
    assert_eq!(physical_label["data"][0]["stage"], r"It's  slow \ :: $$");

    let updated = call_rpc_json(
        state,
        QUERY_UPDATE,
        json!({
            "protocolVersion": PROTOCOL_VERSION, "model": "Shipment", "filter": {"id": 1},
            "data": {"stage": "READY", "history": {"push": "DELAYED"}}
        }),
    )
    .await;
    assert_eq!(updated["data"][0]["mapped_enum_shipments__stage"], "READY");
    assert_eq!(
        updated["data"][0]["mapped_enum_shipments__history"],
        json!(["READY", "SENT", "DELAYED"])
    );

    let matches = call_rpc_json(
        state,
        QUERY_FIND_MANY,
        json!({
            "protocolVersion": PROTOCOL_VERSION, "model": "Shipment",
            "args": {"where": {"stage": {"in": ["READY"]}, "history": {"has": "DELAYED"}}}
        }),
    )
    .await;
    assert_eq!(matches["data"], updated["data"]);

    for invalid in [json!("arrived"), json!(1)] {
        let response = call_rpc_response(state, QUERY_CREATE, json!({
            "protocolVersion": PROTOCOL_VERSION, "model": "Shipment", "data": {"id": 2, "stage": invalid}
        })).await;
        assert_eq!(
            response.error.expect("reject a non-variant").code,
            ERR_INVALID_REQUEST_PARAMS,
        );
    }
}

#[tokio::test]
async fn sqlite_mapped_enum_roundtrip() {
    let (state, _dir) = sqlite_state("mapped-enums", &schema("sqlite")).await;
    exercise(&state).await;
}

async fn on_server(provider: DatabaseProvider, name: &str, url_env: &str) {
    let url = std::env::var(url_env).unwrap_or_else(|_| panic!("set {url_env}"));
    let ir = parse_ir(&schema(name));
    let state = EngineState::new(ir.clone(), url.clone(), None)
        .await
        .unwrap();
    let ddl = DdlGenerator::new(provider);
    state
        .execute_ddl_sql(ddl.generate_drop_tables(&ir).unwrap())
        .await
        .unwrap();
    state
        .execute_ddl_sql(ddl.generate_create_tables(&ir).unwrap())
        .await
        .unwrap();
    exercise(&state).await;

    let mut live = SchemaInspector::new(provider, &url)
        .inspect()
        .await
        .unwrap();
    live.tables
        .retain(|table, _| table.name == "mapped_enum_shipments");
    live.enums.retain(|name, _| name == "shipmentstage");
    live.extensions.clear();
    let diff = SchemaDiff::compute(&live, &ir, provider);
    assert!(diff.is_empty(), "{diff:?}");

    let pulled = serialize_live_schema(&live, provider, "env(\"DATABASE_URL\")");
    assert!(pulled.contains("  arrived\n"), "{pulled}");
    assert!(pulled.contains("@map(\"It's  slow"), "{pulled}");
    let diff = SchemaDiff::compute(&live, &parse_ir(&pulled), provider);
    assert!(diff.is_empty(), "{diff:?}");
    state
        .execute_ddl_sql(ddl.generate_drop_tables(&ir).unwrap())
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
async fn postgres_mapped_enum_roundtrip() {
    on_server(
        DatabaseProvider::Postgres,
        "postgresql",
        "NAUTILUS_TEST_POSTGRES_URL",
    )
    .await;
}

#[tokio::test]
#[ignore = "requires MySQL; set NAUTILUS_TEST_MYSQL_URL"]
async fn mysql_mapped_enum_roundtrip() {
    on_server(DatabaseProvider::Mysql, "mysql", "NAUTILUS_TEST_MYSQL_URL").await;
}

/// An enum whose labels sort as text in another order than the declaration:
/// `LARGE`, `SMALL`, `huge`, `m` in binary order, `huge`, `LARGE`, `m`,
/// `SMALL` without case.
fn order_schema(provider: &str) -> String {
    let storage = if provider == "postgresql" {
        ""
    } else {
        "@store(json)"
    };
    format!(
        r#"
datasource db {{
  provider = "{provider}"
  url = env("DATABASE_URL")
}}

enum Size {{
  SMALL
  MEDIUM @map("m")
  LARGE
  huge
}}

type Packing {{
  size Size
}}

model Item {{
  id    Int      @id
  size  Size
  maybe Size?
  box   Packing? {storage}
  @@map("enum_order_items")
}}
"#
    )
}

async fn rows(state: &EngineState, method: &str, args: Value) -> Value {
    call_rpc_json(
        state,
        method,
        json!({ "protocolVersion": PROTOCOL_VERSION, "model": "Item", "args": args }),
    )
    .await["data"]
        .clone()
}

async fn ids(state: &EngineState, args: Value) -> Vec<i64> {
    rows(state, QUERY_FIND_MANY, args)
        .await
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["enum_order_items__id"].as_i64().unwrap())
        .collect()
}

/// Every provider sorts, pages, compares and aggregates an enum in the order
/// it is declared in.
async fn exercise_order(state: &EngineState) {
    let data: Vec<Value> = [
        (1, "LARGE", None),
        (2, "SMALL", Some("huge")),
        (3, "MEDIUM", Some("SMALL")),
        (4, "SMALL", None),
        (5, "LARGE", Some("MEDIUM")),
        (6, "huge", Some("LARGE")),
        (7, "MEDIUM", None),
        (8, "huge", Some("SMALL")),
    ]
    .into_iter()
    .map(|(id, size, maybe)| json!({ "id": id, "size": size, "maybe": maybe, "box": { "size": size } }))
    .collect();
    call_rpc_json(
        state,
        QUERY_CREATE_MANY,
        json!({ "protocolVersion": PROTOCOL_VERSION, "model": "Item", "data": data }),
    )
    .await;

    let by_size = json!([{ "size": "asc" }, { "id": "asc" }]);
    let declared = vec![2, 4, 3, 7, 1, 5, 6, 8];
    assert_eq!(ids(state, json!({ "orderBy": by_size })).await, declared);
    assert_eq!(
        ids(
            state,
            json!({ "orderBy": [{ "box.size": "asc" }, { "id": "asc" }] })
        )
        .await,
        declared
    );
    assert_eq!(
        ids(
            state,
            json!({ "orderBy": by_size, "cursor": { "id": 7 }, "take": 3 })
        )
        .await,
        [7, 1, 5]
    );
    assert_eq!(
        ids(
            state,
            json!({ "orderBy": by_size, "cursor": { "id": 5 }, "take": -3 })
        )
        .await,
        [7, 1, 5]
    );
    assert_eq!(
        ids(
            state,
            json!({ "orderBy": [{ "size": "desc" }, { "id": "asc" }], "cursor": { "id": 3 }, "take": 3 })
        )
        .await,
        [3, 7, 2]
    );
    assert_eq!(
        ids(state, json!({ "distinct": ["size"], "orderBy": by_size })).await,
        [2, 3, 1, 6]
    );

    let filtered = |filter: Value| json!({ "where": filter, "orderBy": [{ "id": "asc" }] });
    assert_eq!(
        ids(state, filtered(json!({ "size": { "gt": "MEDIUM" } }))).await,
        [1, 5, 6, 8]
    );
    assert_eq!(
        ids(state, filtered(json!({ "size": { "lte": "SMALL" } }))).await,
        [2, 4]
    );
    assert!(
        ids(state, filtered(json!({ "size": { "gt": "huge" } })))
            .await
            .is_empty()
    );
    assert_eq!(
        ids(state, filtered(json!({ "maybe": { "lt": "LARGE" } }))).await,
        [3, 5, 8]
    );
    assert_eq!(
        ids(
            state,
            filtered(json!({ "NOT": [{ "maybe": { "gt": "huge" } }] }))
        )
        .await,
        [2, 3, 5, 6, 8]
    );

    let groups = rows(
        state,
        QUERY_GROUP_BY,
        json!({ "by": ["size"], "count": true, "orderBy": [{ "size": "desc" }] }),
    )
    .await;
    let sizes: Vec<&str> = groups
        .as_array()
        .unwrap()
        .iter()
        .map(|group| group["size"].as_str().unwrap())
        .collect();
    assert_eq!(sizes, ["huge", "LARGE", "MEDIUM", "SMALL"]);

    let both = json!({ "size": true, "maybe": true });
    let totals = rows(state, QUERY_AGGREGATE, json!({ "min": both, "max": both })).await;
    assert_eq!(
        totals[0]["_min"],
        json!({ "size": "SMALL", "maybe": "SMALL" })
    );
    assert_eq!(
        totals[0]["_max"],
        json!({ "size": "huge", "maybe": "huge" })
    );

    let having = rows(
        state,
        QUERY_GROUP_BY,
        json!({
            "by": ["maybe"],
            "min": { "size": true },
            "having": { "_min": { "size": { "gt": "SMALL" } } },
            "orderBy": [{ "maybe": "asc" }],
        }),
    )
    .await;
    assert_eq!(
        having,
        json!([
            { "maybe": "SMALL", "_min": { "size": "MEDIUM" } },
            { "maybe": "MEDIUM", "_min": { "size": "LARGE" } },
            { "maybe": "LARGE", "_min": { "size": "huge" } },
        ])
    );

    let by_extreme = rows(
        state,
        QUERY_GROUP_BY,
        json!({
            "by": ["size"],
            "max": { "maybe": true },
            "orderBy": [{ "_max": { "maybe": "asc" } }, { "size": "asc" }],
        }),
    )
    .await;
    assert_eq!(
        by_extreme,
        json!([
            { "size": "MEDIUM", "_max": { "maybe": "SMALL" } },
            { "size": "LARGE", "_max": { "maybe": "MEDIUM" } },
            { "size": "huge", "_max": { "maybe": "LARGE" } },
            { "size": "SMALL", "_max": { "maybe": "huge" } },
        ])
    );
}

#[tokio::test]
async fn sqlite_enums_sort_by_declaration() {
    let (state, _dir) = sqlite_state("enum-order", &order_schema("sqlite")).await;
    exercise_order(&state).await;
}

async fn order_on_server(provider: DatabaseProvider, name: &str, url_env: &str) {
    let url = std::env::var(url_env).unwrap_or_else(|_| panic!("set {url_env}"));
    let ir = parse_ir(&order_schema(name));
    let state = EngineState::new(ir.clone(), url, None).await.unwrap();
    let ddl = DdlGenerator::new(provider);
    state
        .execute_ddl_sql(ddl.generate_drop_tables(&ir).unwrap())
        .await
        .unwrap();
    state
        .execute_ddl_sql(ddl.generate_create_tables(&ir).unwrap())
        .await
        .unwrap();
    exercise_order(&state).await;
    state
        .execute_ddl_sql(ddl.generate_drop_tables(&ir).unwrap())
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
async fn postgres_enums_sort_by_declaration() {
    order_on_server(
        DatabaseProvider::Postgres,
        "postgresql",
        "NAUTILUS_TEST_POSTGRES_URL",
    )
    .await;
}

#[tokio::test]
#[ignore = "requires MySQL; set NAUTILUS_TEST_MYSQL_URL"]
async fn mysql_enums_sort_by_declaration() {
    order_on_server(DatabaseProvider::Mysql, "mysql", "NAUTILUS_TEST_MYSQL_URL").await;
}
