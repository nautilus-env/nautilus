//! A PostgreSQL `NUMERIC` or MySQL `DECIMAL` column holds decimals past
//! `rust_decimal`'s 28 fractional digits and 2^96: the engine writes, reads,
//! compares and computes them exactly.

#[allow(dead_code)]
mod common;

use common::{call_rpc_json, parse_ir};

use nautilus_engine::{EnginePoolOptions, EngineState};
use nautilus_migrate::{DatabaseProvider, DdlGenerator};
use nautilus_protocol::{
    PROTOCOL_VERSION, QUERY_AGGREGATE, QUERY_CREATE, QUERY_FIND_MANY, QUERY_RAW, QUERY_UPDATE,
    QUERY_UPDATE_MANY,
};
use serde_json::{Value as JsonValue, json};

const THIRTY_DIGITS: &str = "12345678901234567890.1234567891";
const THIRTY_THREE_DIGITS: &str = "123456789012345678901234567890123";

fn schema(provider: &str) -> String {
    let list = if provider == "postgresql" {
        "Decimal(38, 0)[]"
    } else {
        "Decimal(38, 0)[] @store(json)"
    };
    format!(
        r#"
datasource db {{
  provider = "{provider}"
  url      = env("DATABASE_URL")
}}

model Ledger {{
  id     Int              @id
  amount Decimal(38, 10)?
  units  Decimal(38, 0)?
  lots   {list}
}}
"#
    )
}

async fn call(state: &EngineState, method: &str, body: JsonValue) -> JsonValue {
    let mut params = json!({ "protocolVersion": PROTOCOL_VERSION, "model": "Ledger" });
    for (key, value) in body.as_object().unwrap() {
        params[key] = value.clone();
    }
    call_rpc_json(state, method, params).await
}

async fn field(state: &EngineState, id: i64, field: &str) -> JsonValue {
    let found = call(
        state,
        QUERY_FIND_MANY,
        json!({ "args": { "where": { "id": id } } }),
    )
    .await;
    found["data"][0][format!("Ledger__{field}")].clone()
}

async fn ids(state: &EngineState, filter: JsonValue) -> Vec<JsonValue> {
    let found = call(
        state,
        QUERY_FIND_MANY,
        json!({ "args": { "where": filter, "orderBy": [{ "id": "asc" }] } }),
    )
    .await;
    found["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["Ledger__id"].clone())
        .collect()
}

async fn wide_decimals(state: &EngineState, provider: DatabaseProvider) {
    for (id, column, written, read) in [
        (1, "amount", THIRTY_DIGITS, THIRTY_DIGITS),
        (
            2,
            "units",
            "99999999999999999999999999999",
            "99999999999999999999999999999",
        ),
        (3, "units", "1e30", "1000000000000000000000000000000"),
        (
            4,
            "amount",
            "0.1234567890123456789012345678901234567890",
            "0.1234567890",
        ),
    ] {
        let created = call(
            state,
            QUERY_CREATE,
            json!({ "data": { "id": id, column: written } }),
        )
        .await;
        assert_eq!(created["data"][0][format!("Ledger__{column}")], json!(read));
        assert_eq!(field(state, id, column).await, json!(read), "{written}");
    }

    let table = match provider {
        DatabaseProvider::Mysql => "`Ledger`",
        _ => "\"Ledger\"",
    };
    state
        .execute_ddl_sql(vec![format!(
            "INSERT INTO {table} (id, units) VALUES (5, {THIRTY_THREE_DIGITS})"
        )])
        .await
        .unwrap();
    assert_eq!(field(state, 5, "units").await, json!(THIRTY_THREE_DIGITS));
    let totals = call(
        state,
        QUERY_AGGREGATE,
        json!({ "args": { "sum": { "units": true }, "max": { "units": true } } }),
    )
    .await;
    assert_eq!(
        totals["data"][0]["_sum"]["units"],
        json!("124556789012345678901234567890122")
    );
    assert_eq!(
        totals["data"][0]["_max"]["units"],
        json!(THIRTY_THREE_DIGITS)
    );

    call(
        state,
        QUERY_CREATE,
        json!({ "data": { "id": 6, "units": "10000000000000000000000000000" } }),
    )
    .await;
    let multiplied = call(
        state,
        QUERY_UPDATE,
        json!({ "filter": { "id": 6 }, "data": { "units": { "multiply": 10 } } }),
    )
    .await;
    assert_eq!(
        multiplied["data"][0]["Ledger__units"],
        json!("100000000000000000000000000000")
    );
    call(
        state,
        QUERY_UPDATE_MANY,
        json!({ "filter": { "id": 6 }, "data": { "units": { "increment": "1" } } }),
    )
    .await;
    assert_eq!(
        field(state, 6, "units").await,
        json!("100000000000000000000000000001")
    );
    call(
        state,
        QUERY_UPDATE,
        json!({ "filter": { "id": 1 }, "data": { "amount": { "increment": "0.0000000001" } } }),
    )
    .await;
    assert_eq!(
        field(state, 1, "amount").await,
        json!("12345678901234567890.1234567892")
    );

    assert_eq!(
        ids(state, json!({ "units": THIRTY_THREE_DIGITS })).await,
        [json!(5)]
    );
    assert_eq!(
        ids(
            state,
            json!({ "units": { "gt": "99999999999999999999999999999" } })
        )
        .await,
        [json!(3), json!(5), json!(6)]
    );
    let mut listed: Vec<JsonValue> = (0..12)
        .map(|offset| json!(format!("10000000000000000000000000000{offset:02}")))
        .collect();
    listed.push(json!(THIRTY_THREE_DIGITS));
    listed.push(json!("100000000000000000000000000001"));
    listed.push(json!("12.5"));
    assert_eq!(
        ids(state, json!({ "units": { "in": listed } })).await,
        [json!(3), json!(5), json!(6)]
    );
    assert_eq!(
        ids(
            state,
            json!({ "amount": "12345678901234567890.1234567892" })
        )
        .await,
        [json!(1)]
    );

    let lots = json!(["1", THIRTY_THREE_DIGITS, "-5"]);
    call(
        state,
        QUERY_CREATE,
        json!({ "data": { "id": 7, "lots": lots } }),
    )
    .await;
    assert_eq!(field(state, 7, "lots").await, lots);

    let placeholder = match provider {
        DatabaseProvider::Mysql => "?",
        _ => "$1",
    };
    let raw = call_rpc_json(
        state,
        QUERY_RAW,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "sql": format!("SELECT units FROM {table} WHERE units = {placeholder}"),
            "params": [THIRTY_THREE_DIGITS],
            "paramTypes": ["Decimal"],
        }),
    )
    .await;
    assert_eq!(raw["data"], json!([{ "units": THIRTY_THREE_DIGITS }]));
}

async fn on_server(provider: DatabaseProvider, schema_provider: &str, url: String) {
    let drop_table = match provider {
        DatabaseProvider::Mysql => "DROP TABLE IF EXISTS `Ledger`",
        _ => "DROP TABLE IF EXISTS \"Ledger\"",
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
    wide_decimals(&state, provider).await;
    state
        .execute_ddl_sql(vec![drop_table.to_string()])
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
async fn postgres_keeps_every_digit_of_decimals_past_rust_decimal() {
    let url = std::env::var("NAUTILUS_TEST_POSTGRES_URL")
        .expect("set NAUTILUS_TEST_POSTGRES_URL for the PostgreSQL tests");
    on_server(DatabaseProvider::Postgres, "postgresql", url).await;
}

#[tokio::test]
#[ignore = "requires MySQL; set NAUTILUS_TEST_MYSQL_URL"]
async fn mysql_keeps_every_digit_of_decimals_past_rust_decimal() {
    let url = std::env::var("NAUTILUS_TEST_MYSQL_URL")
        .expect("set NAUTILUS_TEST_MYSQL_URL for the MySQL tests");
    on_server(DatabaseProvider::Mysql, "mysql", url).await;
}
