//! List fields written and read back: native arrays on PostgreSQL, JSON storage
//! on SQLite and MySQL. Invalid list inputs must leave every row readable.
//!
//! On PostgreSQL a `Decimal`, `Uuid` or `DateTime` list used to be bound as
//! `text[]`, which is assigned to no `numeric[]`, `uuid[]` or `timestamp[]`
//! column, and an empty list of any type was bound the same way; reading such a
//! column back failed on its element type. A `String` list holding a
//! UUID-shaped string was written as JSON text, quotes included. An enum list
//! was bound as `text[]` too, which an enum array column does not accept, and
//! read back it failed on its element type. A `Float` or `Decimal` list sent as
//! JSON numbers bound an integer as an integer and a fraction as a float, so a
//! list holding both failed. SQLite keeps each list as the JSON the client sent.

mod common;

use common::{call_rpc_json, call_rpc_response, parse_ir, sqlite_state};
use nautilus_engine::EngineState;
use nautilus_migrate::{DatabaseProvider, DdlGenerator};
use nautilus_protocol::{
    PROTOCOL_VERSION, QUERY_AGGREGATE, QUERY_CREATE, QUERY_CREATE_MANY, QUERY_FIND_MANY,
    QUERY_FIND_UNIQUE, QUERY_UPDATE, QUERY_UPDATE_MANY, QUERY_UPSERT,
};
use serde_json::{Value, json};

const PARCEL_A: &str = "0b6f5c3e-2a1d-4c8e-9f7a-1e2d3c4b5a60";
const PARCEL_B: &str = "7d9e8f1a-3b2c-4d5e-8f6a-7b8c9d0e1f23";

/// The schema of one run. On PostgreSQL the enum becomes a type of the database
/// rather than of the table, so each run names its own.
fn schema_source(provider: &str, table: &str, status_enum: &str) -> String {
    // Providers without native arrays store their lists as JSON.
    let store = if provider != "postgresql" {
        " @store(json)"
    } else {
        ""
    };
    format!(
        r#"
datasource db {{
  provider = "{provider}"
  url = env("DATABASE_URL")
}}

enum {status_enum} {{
  PENDING
  SHIPPED
  DELIVERED
}}

model Order {{
  id         Int              @id
  unitPrices Decimal(10, 2)[] @map("unit_prices"){store}
  weights    Float[]{store}
  parcelIds  Uuid[]           @map("parcel_ids"){store}
  shippedAt  DateTime[]       @map("shipped_at"){store}
  notes      String[]{store}
  history    {status_enum}[]{store}
  @@map("{table}")
}}
"#
    )
}

/// A list of numbers as floats. PostgreSQL returns the elements of a `Float`
/// list as floats, `1.0` where the client sent `1`, and SQLite returns the JSON
/// the client sent.
fn floats(list: &Value) -> Value {
    match list.as_array() {
        Some(items) => items.iter().map(|item| json!(item.as_f64())).collect(),
        None => list.clone(),
    }
}

/// The array columns of one returned row, by field name.
fn arrays(row: &Value, table: &str) -> Value {
    json!({
        "unitPrices": row[format!("{table}__unit_prices")],
        "weights": floats(&row[format!("{table}__weights")]),
        "parcelIds": row[format!("{table}__parcel_ids")],
        "shippedAt": row[format!("{table}__shipped_at")],
        "notes": row[format!("{table}__notes")],
        "history": row[format!("{table}__history")],
    })
}

async fn stored(state: &EngineState, table: &str, id: i32) -> Value {
    let found = call_rpc_json(
        state,
        QUERY_FIND_UNIQUE,
        json!({ "protocolVersion": PROTOCOL_VERSION, "model": "Order", "filter": { "id": id } }),
    )
    .await;
    arrays(&found["data"][0], table)
}

/// The array columns a row written with `data` reads back as.
fn as_read(data: &Value) -> Value {
    let mut read = data.clone();
    read["weights"] = floats(&data["weights"]);
    read
}

/// `decimal_numbers` is how a `Decimal` list sent as the JSON numbers `[1, 2.5]`
/// reads back.
async fn arrays_round_trip(state: &EngineState, table: &str, decimal_numbers: Value) {
    let full = json!({
        "unitPrices": ["1.50", "20.25"],
        "weights": [1, 2.5],
        "parcelIds": [PARCEL_A, PARCEL_B],
        "shippedAt": ["2026-01-02T03:04:05Z", "2026-02-03T04:05:06Z"],
        "notes": ["fragile", PARCEL_A],
        "history": ["PENDING", "SHIPPED"],
    });
    let full_read = as_read(&full);
    let empty = json!({
        "unitPrices": [],
        "weights": [],
        "parcelIds": [],
        "shippedAt": [],
        "notes": [],
        "history": [],
    });

    let mut data = full.clone();
    data["id"] = json!(1);
    let created = call_rpc_json(
        state,
        QUERY_CREATE,
        json!({ "protocolVersion": PROTOCOL_VERSION, "model": "Order", "data": data }),
    )
    .await;
    assert_eq!(arrays(&created["data"][0], table), full_read);
    assert_eq!(stored(state, table, 1).await, full_read);

    let mut data = empty.clone();
    data["id"] = json!(2);
    let created = call_rpc_json(
        state,
        QUERY_CREATE,
        json!({ "protocolVersion": PROTOCOL_VERSION, "model": "Order", "data": data }),
    )
    .await;
    assert_eq!(arrays(&created["data"][0], table), empty);
    assert_eq!(stored(state, table, 2).await, empty);

    for (id, data, expected) in [(1, &empty, &empty), (2, &full, &full_read)] {
        let updated = call_rpc_json(
            state,
            QUERY_UPDATE,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "model": "Order",
                "filter": { "id": id },
                "data": data,
            }),
        )
        .await;
        assert_eq!(arrays(&updated["data"][0], table), *expected);
        assert_eq!(stored(state, table, id).await, *expected);
    }

    // `weights` was written integer first, so this list sends a fraction first.
    let updated = call_rpc_json(
        state,
        QUERY_UPDATE,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "Order",
            "filter": { "id": 1 },
            "data": { "unitPrices": [1, 2.5], "weights": [2.5, 1] },
        }),
    )
    .await;
    let mut numbers = empty.clone();
    numbers["unitPrices"] = decimal_numbers;
    numbers["weights"] = json!([2.5, 1.0]);
    assert_eq!(arrays(&updated["data"][0], table), numbers);
    assert_eq!(stored(state, table, 1).await, numbers);

    // One statement whose rows hold an empty and a filled list in each column.
    let mut first = full.clone();
    first["id"] = json!(3);
    let mut second = empty.clone();
    second["id"] = json!(4);
    call_rpc_json(
        state,
        QUERY_CREATE_MANY,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "Order",
            "data": [first, second],
        }),
    )
    .await;
    assert_eq!(stored(state, table, 3).await, full_read);
    assert_eq!(stored(state, table, 4).await, empty);

    // Row 3 holds filled lists and row 4 empty ones, so each upsert updates an
    // existing row to the other shape.
    for (id, update, expected) in [(3, &empty, &empty), (4, &full, &full_read)] {
        let mut create = empty.clone();
        create["id"] = json!(id);
        let upserted = call_rpc_json(
            state,
            QUERY_UPSERT,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "model": "Order",
                "filter": { "id": id },
                "create": create,
                "update": update,
                "returnData": true,
            }),
        )
        .await;
        assert_eq!(arrays(&upserted["data"][0], table), *expected);
        assert_eq!(stored(state, table, id).await, *expected);
    }

    let rows = call_rpc_json(
        state,
        QUERY_FIND_MANY,
        json!({ "protocolVersion": PROTOCOL_VERSION, "model": "Order", "args": {} }),
    )
    .await;
    assert_eq!(rows["data"].as_array().expect("rows missing").len(), 4);
    invalid_list_inputs_leave_rows_unchanged(state, table).await;
}

async fn invalid_list_inputs_leave_rows_unchanged(state: &EngineState, table: &str) {
    let before = stored(state, table, 1).await;
    let empty = json!({
        "unitPrices": [], "weights": [], "parcelIds": [],
        "shippedAt": [], "notes": [], "history": [],
    });
    for field in [
        "unitPrices",
        "weights",
        "parcelIds",
        "shippedAt",
        "notes",
        "history",
    ] {
        for invalid in [
            json!({"increment": 1}),
            json!({"set": 1.5}),
            json!({"set": [4.5], "push": 1}),
            json!({}),
            json!(2.5),
            json!("wrong"),
        ] {
            let mut create = empty.clone();
            create["id"] = json!(5);
            create[field] = invalid.clone();
            for (method, params) in [
                (QUERY_CREATE, json!({"data": create})),
                (
                    QUERY_CREATE_MANY,
                    json!({"data": [{"id": 6, "unitPrices": [], "weights": [], "parcelIds": [], "shippedAt": [], "notes": [], "history": []}, create]}),
                ),
                (
                    QUERY_UPDATE,
                    json!({"filter": {"id": 1}, "data": {field: invalid}}),
                ),
                (
                    QUERY_UPDATE_MANY,
                    json!({"filter": {}, "data": {field: invalid}}),
                ),
                (
                    QUERY_UPSERT,
                    json!({"filter": {"id": 1}, "create": {"id": 1, "unitPrices": [], "weights": [], "parcelIds": [], "shippedAt": [], "notes": [], "history": []}, "update": {field: invalid}, "returnData": true}),
                ),
                (
                    QUERY_UPSERT,
                    json!({"filter": {"id": 5}, "create": create, "update": {}, "returnData": true}),
                ),
            ] {
                let mut params = params;
                params["protocolVersion"] = json!(PROTOCOL_VERSION);
                params["model"] = json!("Order");
                let error = call_rpc_response(state, method, params)
                    .await
                    .error
                    .unwrap_or_else(|| panic!("{method} accepted {field}: {invalid}"));
                assert_eq!(error.code, 9003, "{method}: {error:?}");
                assert!(error.message.contains("takes an array value"), "{error:?}");
                assert_eq!(stored(state, table, 1).await, before);
            }
        }
        for filter in [
            json!(2.5),
            json!([2.5]),
            json!({"eq": 2.5}),
            json!({"gt": 2.5}),
            json!({"in": [2.5]}),
            json!({"isNull": true}),
        ] {
            let response = call_rpc_response(
                state,
                QUERY_FIND_MANY,
                json!({
                    "protocolVersion": PROTOCOL_VERSION, "model": "Order",
                    "args": {"where": {"AND": [{field: filter}]}},
                }),
            )
            .await;
            let error = response.error.expect("list predicate should fail");
            assert_eq!(error.code, 2001, "{error:?}");
            assert!(
                error.message.contains("has, hasEvery, hasSome, isEmpty"),
                "{error:?}"
            );
        }
    }
    for operator in ["avg", "sum", "min", "max"] {
        let response = call_rpc_response(
            state,
            QUERY_AGGREGATE,
            json!({
                "protocolVersion": PROTOCOL_VERSION, "model": "Order", operator: {"weights": true},
            }),
        )
        .await;
        assert_eq!(
            response.error.expect("list aggregate should fail").code,
            9003
        );
    }
    let rows = call_rpc_json(
        state,
        QUERY_FIND_MANY,
        json!({
            "protocolVersion": PROTOCOL_VERSION, "model": "Order", "args": {},
        }),
    )
    .await;
    assert_eq!(
        rows["data"].as_array().unwrap().len(),
        4,
        "invalid creates must store no rows"
    );
}

#[tokio::test]
async fn sqlite_json_arrays_round_trip() {
    let (state, _dir) = sqlite_state(
        "native-arrays",
        &schema_source("sqlite", "orders", "OrderStatus"),
    )
    .await;
    arrays_round_trip(&state, "orders", json!([1, 2.5])).await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
async fn postgres_native_arrays_round_trip() {
    let url = std::env::var("NAUTILUS_TEST_POSTGRES_URL")
        .expect("set NAUTILUS_TEST_POSTGRES_URL for the PostgreSQL array tests");
    let run = uuid::Uuid::new_v4().simple().to_string();
    let table = format!("native_arrays_{run}");
    let status_enum = format!("OrderStatus{run}");
    let schema = parse_ir(&schema_source("postgresql", &table, &status_enum));
    let ddl = DdlGenerator::new(DatabaseProvider::Postgres)
        .generate_create_tables(&schema)
        .unwrap();
    let state = EngineState::new(schema, url, None).await.unwrap();
    state.execute_ddl_sql(ddl).await.unwrap();
    arrays_round_trip(&state, &table, json!(["1.00", "2.50"])).await;
    state
        .execute_ddl_sql(vec![
            format!("DROP TABLE \"{table}\""),
            format!("DROP TYPE \"{}\"", status_enum.to_lowercase()),
        ])
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
async fn postgres_composite_arrays_round_trip() {
    let url = std::env::var("NAUTILUS_TEST_POSTGRES_URL").expect("set NAUTILUS_TEST_POSTGRES_URL");
    let run = uuid::Uuid::new_v4().simple().to_string();
    let table = format!("deliveries_{run}");
    let address_type = format!("Address_{run}");
    let ir = parse_ir(&format!(
        r#"
datasource db {{
  provider = "postgresql"
  url = env("DATABASE_URL")
}}

type Address {{
  streetName String @map("street_name")
  unit Int?
  verified Boolean
  @@map("{address_type}")
}}

model Delivery {{
  id Int @id
  addresses Address[]
  @@map("{table}")
}}
"#
    ));
    let ddl = DdlGenerator::new(DatabaseProvider::Postgres)
        .generate_create_tables(&ir)
        .unwrap();
    let state = EngineState::new(ir, url, None).await.unwrap();
    state.execute_ddl_sql(ddl).await.unwrap();

    let addresses = json!([
        { "streetName": "Main, \"North\" \\ 東京", "unit": null, "verified": false },
        { "streetName": "", "unit": 42, "verified": true }
    ]);
    let column = format!("{table}__addresses");
    let created = call_rpc_json(
        &state,
        QUERY_CREATE_MANY,
        json!({ "protocolVersion": PROTOCOL_VERSION, "model": "Delivery", "data": [
            { "id": 1, "addresses": addresses }, { "id": 2, "addresses": [] }
        ] }),
    )
    .await;
    assert_eq!(created["data"][0][&column], addresses);
    assert_eq!(created["data"][1][&column], json!([]));

    let updated = call_rpc_json(
        &state,
        QUERY_UPDATE,
        json!({ "protocolVersion": PROTOCOL_VERSION, "model": "Delivery",
                "filter": { "id": 2 }, "data": { "addresses": { "set": addresses } } }),
    )
    .await;
    assert_eq!(updated["data"][0][&column], addresses);

    for bad in [json!([null]), json!(["invalid"])] {
        let result = call_rpc_response(
            &state,
            QUERY_UPDATE,
            json!({ "protocolVersion": PROTOCOL_VERSION,
                "model": "Delivery", "filter": { "id": 2 }, "data": { "addresses": bad }
            }),
        )
        .await;
        assert_eq!(
            result.error.expect("invalid element should fail").code,
            9003
        );
    }
    let found = call_rpc_json(
        &state,
        QUERY_FIND_UNIQUE,
        json!({ "protocolVersion": PROTOCOL_VERSION, "model": "Delivery", "filter": { "id": 2 } }),
    )
    .await;
    assert_eq!(found["data"][0][&column], addresses);

    state
        .execute_ddl_sql(vec![
            format!("DROP TABLE \"{table}\""),
            format!("DROP TYPE \"{address_type}\""),
        ])
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires MySQL; set NAUTILUS_TEST_MYSQL_URL"]
async fn mysql_json_arrays_round_trip() {
    let url = std::env::var("NAUTILUS_TEST_MYSQL_URL").expect("set NAUTILUS_TEST_MYSQL_URL");
    let table = format!("json_arrays_{}", uuid::Uuid::new_v4().simple());
    let schema = parse_ir(&schema_source("mysql", &table, "OrderStatus"));
    let ddl = DdlGenerator::new(DatabaseProvider::Mysql)
        .generate_create_tables(&schema)
        .unwrap();
    let state = EngineState::new(schema, url, None).await.unwrap();
    state.execute_ddl_sql(ddl).await.unwrap();
    arrays_round_trip(&state, &table, json!([1, 2.5])).await;
    state
        .execute_ddl_sql(vec![format!("DROP TABLE `{table}`")])
        .await
        .unwrap();
}
