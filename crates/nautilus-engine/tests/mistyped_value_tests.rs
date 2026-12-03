//! Values of an integer, float, boolean or UUID field spelled as another JSON
//! type, refused before they reach a statement already prepared for the
//! field's own type.

mod common;

use common::{call_rpc_json, call_rpc_response, parse_ir, sqlite_state};

use nautilus_engine::{EnginePoolOptions, EngineState};
use nautilus_migrate::{DatabaseProvider, DdlGenerator};
use nautilus_protocol::{
    PROTOCOL_VERSION, QUERY_CREATE, QUERY_DELETE_MANY, QUERY_FIND_MANY, QUERY_UPDATE,
    error::ERR_INVALID_REQUEST_PARAMS,
};
use serde_json::{Value as JsonValue, json};

fn schema(provider: &str) -> String {
    format!(
        r#"
datasource db {{
  provider = "{provider}"
  url      = env("DATABASE_URL")
}}

model Reading {{
  id    Int      @id
  big   BigInt?
  qty   Int?
  ratio Float?
  flag  Boolean?
  token Uuid?
}}
"#
    )
}

async fn call(state: &EngineState, method: &str, params: JsonValue) -> JsonValue {
    let mut body = json!({ "protocolVersion": PROTOCOL_VERSION, "model": "Reading" });
    for (key, value) in params.as_object().unwrap() {
        body[key] = value.clone();
    }
    call_rpc_json(state, method, body).await
}

async fn refusal(state: &EngineState, method: &str, params: JsonValue) -> String {
    let mut body = json!({ "protocolVersion": PROTOCOL_VERSION, "model": "Reading" });
    for (key, value) in params.as_object().unwrap() {
        body[key] = value.clone();
    }
    let error = call_rpc_response(state, method, body)
        .await
        .error
        .unwrap_or_else(|| panic!("{method} with {params} should be refused"));
    assert_eq!(error.code, ERR_INVALID_REQUEST_PARAMS, "{}", error.message);
    error.message
}

async fn stored(state: &EngineState) -> Vec<JsonValue> {
    let found = call(
        state,
        QUERY_FIND_MANY,
        json!({ "args": { "orderBy": [{ "id": "asc" }] } }),
    )
    .await;
    found["data"].as_array().unwrap().clone()
}

/// Each field is written once with its own type, which prepares the insert,
/// update and filter statements, and then with text of the parameter's byte
/// width, which PostgreSQL read as a number through those statements. A server
/// database is reached through one connection, so the statements are always
/// in its cache.
async fn mistyped_values(state: &EngineState) {
    let cases = [
        ("big", json!(5), json!("12345678"), "BigInt"),
        ("qty", json!(5), json!("1234"), "Int"),
        ("qty", json!(5), json!("3.5"), "Int"),
        ("ratio", json!(1.5), json!("12345678"), "Float"),
        ("flag", json!(true), json!("f"), "Boolean"),
        ("flag", json!(true), json!(2), "Boolean"),
        (
            "token",
            json!("123e4567-e89b-12d3-a456-426614174000"),
            json!("0123456789abcdef"),
            "Uuid",
        ),
    ];
    for (index, (field, valid, wrong, type_name)) in cases.iter().enumerate() {
        let (field, id) = (*field, index as i64 + 1);
        let expected = format!("is not a valid {type_name} value");
        call(
            state,
            QUERY_CREATE,
            json!({ "data": { "id": id, field: valid } }),
        )
        .await;
        call(
            state,
            QUERY_UPDATE,
            json!({ "filter": { "id": id }, "data": { field: valid } }),
        )
        .await;
        call(
            state,
            QUERY_FIND_MANY,
            json!({ "args": { "where": { field: valid } } }),
        )
        .await;

        for (method, params) in [
            (
                QUERY_CREATE,
                json!({ "data": { "id": id + 100, field: wrong } }),
            ),
            (
                QUERY_UPDATE,
                json!({ "filter": { "id": id }, "data": { field: wrong } }),
            ),
            (
                QUERY_FIND_MANY,
                json!({ "args": { "where": { field: wrong } } }),
            ),
            (
                QUERY_FIND_MANY,
                json!({ "args": { "where": { field: { "in": [valid, wrong] } } } }),
            ),
            (QUERY_DELETE_MANY, json!({ "filter": { field: wrong } })),
        ] {
            let message = refusal(state, method, params).await;
            assert!(
                message.contains(&expected),
                "{method} {field} = {wrong}: {message}"
            );
        }
    }

    let rows = stored(state).await;
    assert_eq!(
        rows.len(),
        cases.len(),
        "a refused create left a row behind"
    );
    for (row, (field, valid, _, _)) in rows.iter().zip(&cases) {
        assert_eq!(&row[format!("Reading__{field}")], valid, "{row}");
    }
}

#[tokio::test]
async fn sqlite_refuses_values_spelled_as_another_type() {
    let (state, _dir) = sqlite_state("mistyped-values", &schema("sqlite")).await;
    mistyped_values(&state).await;
}

async fn on_server(provider: DatabaseProvider, schema_provider: &str, url: String) {
    let drop_table = if schema_provider == "mysql" {
        "DROP TABLE IF EXISTS `Reading`"
    } else {
        "DROP TABLE IF EXISTS \"Reading\""
    };
    let ir = parse_ir(&schema(schema_provider));
    let one_connection = EnginePoolOptions::new().max_connections(1);
    let state = EngineState::new_with_engine_pool_options(ir.clone(), url, None, one_connection)
        .await
        .unwrap();
    state
        .execute_ddl_sql(vec![drop_table.to_string()])
        .await
        .unwrap();
    let ddl = DdlGenerator::new(provider)
        .generate_create_tables(&ir)
        .unwrap();
    state.execute_ddl_sql(ddl).await.unwrap();
    mistyped_values(&state).await;
    state
        .execute_ddl_sql(vec![drop_table.to_string()])
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
async fn postgres_refuses_values_spelled_as_another_type() {
    let url = std::env::var("NAUTILUS_TEST_POSTGRES_URL")
        .expect("set NAUTILUS_TEST_POSTGRES_URL for the PostgreSQL tests");
    on_server(DatabaseProvider::Postgres, "postgresql", url).await;
}

#[tokio::test]
#[ignore = "requires MySQL; set NAUTILUS_TEST_MYSQL_URL"]
async fn mysql_refuses_values_spelled_as_another_type() {
    let url = std::env::var("NAUTILUS_TEST_MYSQL_URL")
        .expect("set NAUTILUS_TEST_MYSQL_URL for the MySQL tests");
    on_server(DatabaseProvider::Mysql, "mysql", url).await;
}
