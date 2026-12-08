//! A SQLite `Decimal` column has no precision or scale of its own and holds a
//! float or an integer: the engine applies the declared type and refuses what
//! the column would not keep as written.

mod common;

use common::{call_rpc_json, call_rpc_response, sqlite_state};

use nautilus_engine::EngineState;
use nautilus_protocol::{
    PROTOCOL_VERSION, QUERY_AGGREGATE, QUERY_CREATE, QUERY_CREATE_MANY, QUERY_FIND_MANY, QUERY_RAW,
    QUERY_UPDATE, QUERY_UPDATE_MANY, error::ERR_INVALID_REQUEST_PARAMS,
};
use serde_json::{Value as JsonValue, json};

const SCHEMA: &str = r#"
datasource db {
  provider = "sqlite"
  url      = env("DATABASE_URL")
}

model Price {
  id     Int            @id
  amount Decimal(10, 2)?
  whole  Decimal(20, 0)?
  wide   Decimal(38, 4)?
  scaled Decimal(20, 2)?
}
"#;

fn params(body: JsonValue) -> JsonValue {
    let mut params = json!({ "protocolVersion": PROTOCOL_VERSION, "model": "Price" });
    for (key, value) in body.as_object().unwrap() {
        params[key] = value.clone();
    }
    params
}

async fn call(state: &EngineState, method: &str, body: JsonValue) -> JsonValue {
    call_rpc_json(state, method, params(body)).await
}

async fn refusal(state: &EngineState, method: &str, body: JsonValue) -> (i32, String) {
    let response = call_rpc_response(state, method, params(body.clone())).await;
    let error = response
        .error
        .unwrap_or_else(|| panic!("{method} with {body} should be refused"));
    (error.code, error.message)
}

async fn create(state: &EngineState, id: i64, field: &str, value: &str) -> JsonValue {
    let created = call(
        state,
        QUERY_CREATE,
        json!({ "data": { "id": id, field: value } }),
    )
    .await;
    created["data"][0][format!("Price__{field}")].clone()
}

async fn stored(state: &EngineState, id: i64, field: &str) -> JsonValue {
    let found = call(
        state,
        QUERY_FIND_MANY,
        json!({ "args": { "where": { "id": id } } }),
    )
    .await;
    found["data"][0][format!("Price__{field}")].clone()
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
        .map(|row| row["Price__id"].clone())
        .collect()
}

#[tokio::test]
async fn sqlite_decimal_rounds_to_its_scale_and_refuses_past_its_precision() {
    let (state, _dir) = sqlite_state("decimal-scale", SCHEMA).await;

    for (id, written, read) in [
        (1, "123.456", "123.46"),
        (2, "0.125", "0.13"),
        (3, "-0.125", "-0.13"),
        (4, "99999999.99", "99999999.99"),
        (5, "-99999999.994", "-99999999.99"),
    ] {
        assert_eq!(create(&state, id, "amount", written).await, json!(read));
        assert_eq!(stored(&state, id, "amount").await, json!(read));
    }

    call(
        &state,
        QUERY_UPDATE,
        json!({ "filter": { "id": 1 }, "data": { "amount": "1.239" } }),
    )
    .await;
    assert_eq!(stored(&state, 1, "amount").await, json!("1.24"));
    call(
        &state,
        QUERY_CREATE_MANY,
        json!({ "data": [{ "id": 6, "amount": "7.777" }], "returnData": false }),
    )
    .await;
    assert_eq!(stored(&state, 6, "amount").await, json!("7.78"));

    for amount in ["100000000", "99999999.995", "-100000000.00"] {
        let (code, message) = refusal(
            &state,
            QUERY_CREATE,
            json!({ "data": { "id": 7, "amount": amount } }),
        )
        .await;
        assert_eq!(code, ERR_INVALID_REQUEST_PARAMS, "{message}");
        assert!(
            message.contains("out of range for Decimal(10, 2) field 'amount'")
                && message.contains("less than 10^8"),
            "{message}"
        );
    }
    assert_eq!(
        ids(&state, json!({ "id": 7 })).await,
        Vec::<JsonValue>::new()
    );
}

#[tokio::test]
async fn sqlite_decimal_refuses_digits_the_column_would_not_keep() {
    let (state, _dir) = sqlite_state("decimal-digits", SCHEMA).await;

    for (id, field, written, read) in [
        (1, "wide", "12345678901.2345", "12345678901.2345"),
        (2, "wide", "12345678901234567.0000", "12345678901234567"),
        (3, "whole", "123456789012345678", "123456789012345678"),
        (4, "whole", "9223372036854775807", "9223372036854775807"),
        (5, "whole", "-9223372036854775808", "-9223372036854775808"),
        (6, "whole", "12345678901234500000", "12345678901234500000"),
    ] {
        assert_eq!(create(&state, id, field, written).await, json!(read));
        assert_eq!(stored(&state, id, field).await, json!(read));
    }

    let typed = call_rpc_json(
        &state,
        QUERY_RAW,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "sql": r#"SELECT typeof("wide") AS stored FROM "Price" WHERE "id" = 2"#
        }),
    )
    .await;
    assert_eq!(typed["data"][0]["stored"], json!("integer"));

    assert_eq!(
        ids(&state, json!({ "wide": "12345678901234567.00" })).await,
        [json!(2)]
    );
    assert_eq!(
        ids(&state, json!({ "whole": "123456789012345678" })).await,
        [json!(3)]
    );

    for (field, written) in [
        ("wide", "1234567890123.4567"),
        ("wide", "123456789012345.6"),
        ("wide", "1234567890123456789.12"),
        ("whole", "9223372036854775808"),
        ("whole", "12345678901234567890"),
    ] {
        let (code, message) = refusal(
            &state,
            QUERY_CREATE,
            json!({ "data": { "id": 10, field: written } }),
        )
        .await;
        assert_eq!(code, ERR_INVALID_REQUEST_PARAMS, "{message}");
        assert!(
            message.contains(&format!(
                "{written} has more digits than SQLite keeps for Decimal field '{field}'"
            )),
            "{message}"
        );
    }
    assert_eq!(
        ids(&state, json!({ "id": 10 })).await,
        Vec::<JsonValue>::new()
    );
}

#[tokio::test]
async fn sqlite_decimal_sums_read_to_the_digits_a_float_holds() {
    let (state, _dir) = sqlite_state("decimal-sums", SCHEMA).await;

    create(&state, 1, "amount", "0.10").await;
    create(&state, 2, "amount", "0.20").await;
    let aggregate = call(
        &state,
        QUERY_AGGREGATE,
        json!({ "args": { "sum": { "amount": true } } }),
    )
    .await;
    assert_eq!(aggregate["data"][0]["_sum"]["amount"], json!("0.3"));

    call(
        &state,
        QUERY_UPDATE,
        json!({ "filter": { "id": 1 }, "data": { "amount": { "increment": "0.2" } } }),
    )
    .await;
    assert_eq!(stored(&state, 1, "amount").await, json!("0.3"));
    assert_eq!(ids(&state, json!({ "amount": "0.3" })).await, [json!(1)]);
}

#[tokio::test]
async fn sqlite_decimal_arithmetic_rounds_to_its_scale_and_stops_at_its_precision() {
    let (state, _dir) = sqlite_state("decimal-arithmetic", SCHEMA).await;

    create(&state, 1, "amount", "10.00").await;
    create(&state, 2, "amount", "10.00").await;
    create(&state, 3, "amount", "99999999.00").await;
    create(&state, 4, "whole", "123456789012345678").await;

    for (id, operation, read) in [
        (1, json!({ "multiply": "1.23456" }), "12.35"),
        (2, json!({ "divide": 3 }), "3.33"),
    ] {
        call(
            &state,
            QUERY_UPDATE,
            json!({ "filter": { "id": id }, "data": { "amount": operation } }),
        )
        .await;
        assert_eq!(stored(&state, id, "amount").await, json!(read));
    }

    call(
        &state,
        QUERY_UPDATE,
        json!({ "filter": { "id": 4 }, "data": { "whole": { "increment": 1 } } }),
    )
    .await;
    assert_eq!(
        stored(&state, 4, "whole").await,
        json!("123456789012345679")
    );

    for (method, filter) in [
        (QUERY_UPDATE, json!({ "id": 3 })),
        (QUERY_UPDATE_MANY, json!({ "id": 3 })),
    ] {
        let (_, message) = refusal(
            &state,
            method,
            json!({ "filter": filter, "data": { "amount": { "increment": "0.996" } } }),
        )
        .await;
        assert!(message.contains("integer overflow"), "{method}: {message}");
    }
    assert_eq!(stored(&state, 3, "amount").await, json!("99999999"));
}

#[tokio::test]
async fn sqlite_decimal_arithmetic_checks_the_exact_result_before_writing() {
    let (state, _dir) = sqlite_state("decimal-arithmetic-exact", SCHEMA).await;
    create(&state, 1, "scaled", "1.25").await;
    create(&state, 2, "scaled", "123456789012345").await;

    for (method, filter) in [
        (QUERY_UPDATE, json!({ "id": 2 })),
        (QUERY_UPDATE_MANY, json!({ "id": { "in": [1, 2] } })),
    ] {
        let (_, message) = refusal(
            &state,
            method,
            json!({ "filter": filter, "data": { "scaled": { "increment": "0.12" } } }),
        )
        .await;
        assert!(message.contains("precision loss"), "{message}");
        assert_eq!(stored(&state, 1, "scaled").await, json!("1.25"));
        assert_eq!(stored(&state, 2, "scaled").await, json!("123456789012345"));
    }

    call(
        &state,
        QUERY_UPDATE,
        json!({
            "filter": { "id": 2 },
            "data": { "scaled": { "decrement": "123456789012344.88" } }
        }),
    )
    .await;
    assert_eq!(stored(&state, 2, "scaled").await, json!("0.12"));
}

#[tokio::test]
async fn sqlite_decimal_rounds_digits_past_rust_decimal_from_the_text_written() {
    let (state, _dir) = sqlite_state("decimal-wide-text", SCHEMA).await;

    for (id, written, read) in [
        (1, "0.1249999999999999999999999999999", "0.12"),
        (2, "-1.2350000000000000000000000000001", "-1.24"),
        (3, "99999999.994999999999999999999999999", "99999999.99"),
    ] {
        assert_eq!(create(&state, id, "amount", written).await, json!(read));
    }
    assert_eq!(
        ids(
            &state,
            json!({ "amount": { "lt": "0.1250000000000000000000000000001" } })
        )
        .await,
        [json!(1), json!(2)]
    );

    for (field, written, refused) in [
        (
            "amount",
            "99999999.995000000000000000000000000001",
            "is out of range for Decimal(10, 2) field 'amount'",
        ),
        (
            "whole",
            "123456789012345678901234567890",
            "is out of range for Decimal(20, 0) field 'whole'",
        ),
        (
            "wide",
            "1234567890123456789012345678901.5",
            "has more digits than SQLite keeps for Decimal field 'wide'",
        ),
    ] {
        let (code, message) = refusal(
            &state,
            QUERY_CREATE,
            json!({ "data": { "id": 10, field: written } }),
        )
        .await;
        assert_eq!(code, ERR_INVALID_REQUEST_PARAMS, "{message}");
        assert!(
            message.contains(&format!("{written} {refused}")),
            "{message}"
        );
    }
}
