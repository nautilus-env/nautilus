mod common;

use common::{call_rpc_json, call_rpc_response, parse_ir, sqlite_state};
use nautilus_engine::EngineState;
use nautilus_migrate::{
    DatabaseProvider, DdlGenerator, SchemaDiff, SchemaInspector, serialize_live_schema,
};
use nautilus_protocol::{
    PROTOCOL_VERSION, QUERY_CREATE, QUERY_FIND_MANY, QUERY_RAW, QUERY_UPDATE,
    error::ERR_INVALID_REQUEST_PARAMS,
};
use serde_json::json;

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
