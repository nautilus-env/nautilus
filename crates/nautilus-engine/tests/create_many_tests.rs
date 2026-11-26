mod common;

use common::{call_rpc_response, keyed_result, sqlite_state};
use nautilus_protocol::{PROTOCOL_VERSION, QUERY_CREATE_MANY};
use serde_json::json;

fn schema_source() -> &'static str {
    r#"
datasource db {
  provider = "sqlite"
  url      = "sqlite::memory:"
}

model User {
  id        Int      @id @default(autoincrement())
  email     String
  nickname  String?
  createdAt DateTime @default(now()) @map("created_at")
}
"#
}

fn updated_at_schema_source() -> &'static str {
    r#"
datasource db {
  provider = "sqlite"
  url      = "sqlite::memory:"
}

model User {
  id        Int      @id @default(autoincrement())
  email     String
  updatedAt DateTime @updatedAt @map("updated_at")
}
"#
}

#[tokio::test]
async fn create_many_writes_rows_that_leave_different_fields_to_their_defaults() {
    let (state, temp_dir) = sqlite_state("create-many-tests", schema_source()).await;

    let response = call_rpc_response(
        &state,
        QUERY_CREATE_MANY,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "User",
            "data": [
                { "email": "alice@example.com" },
                { "email": "bob@example.com", "nickname": "Bobby" },
                { "email": "carol@example.com", "nickname": null },
                { "id": 10, "email": "dave@example.com" }
            ]
        }),
    )
    .await;

    if let Some(error) = response.error {
        panic!("createMany failed ({}): {}", error.code, error.message);
    }
    let payload = keyed_result(
        serde_json::from_slice(response.result.expect("missing rpc result").as_bytes())
            .expect("failed to parse rpc result"),
    );
    let rows = payload["data"].as_array().expect("inserted rows");
    let picked: Vec<_> = rows
        .iter()
        .map(|row| (row["User__id"].clone(), row["User__nickname"].clone()))
        .collect();
    assert_eq!(
        picked,
        vec![
            (json!(1), json!(null)),
            (json!(2), json!("Bobby")),
            (json!(3), json!(null)),
            (json!(10), json!(null)),
        ]
    );
    assert!(rows.iter().all(|row| row["User__created_at"].is_string()));

    drop(state);
    drop(temp_dir);
}

#[tokio::test]
async fn create_many_treats_null_function_defaults_like_omitted_fields() {
    let (state, temp_dir) = sqlite_state("create-many-tests", schema_source()).await;

    let response = call_rpc_response(
        &state,
        QUERY_CREATE_MANY,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "User",
            "returnData": true,
            "data": [
                { "email": "alice@example.com" },
                { "email": "bob@example.com", "createdAt": null }
            ]
        }),
    )
    .await;

    if let Some(error) = response.error {
        panic!(
            "createMany unexpectedly failed ({}): {}",
            error.code, error.message
        );
    }

    let payload = keyed_result(
        serde_json::from_slice(response.result.expect("missing rpc result").as_bytes())
            .expect("failed to parse rpc result"),
    );

    assert_eq!(payload["count"], json!(2));
    let rows = payload["data"]
        .as_array()
        .expect("createMany should return inserted rows");
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert!(
            row["User__created_at"].is_string(),
            "created_at should be populated by the server default: {row:?}"
        );
    }

    drop(state);
    drop(temp_dir);
}

#[tokio::test]
async fn create_many_populates_updated_at_for_missing_and_null_values() {
    let (state, temp_dir) = sqlite_state("create-many-tests", updated_at_schema_source()).await;

    let response = call_rpc_response(
        &state,
        QUERY_CREATE_MANY,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "User",
            "returnData": true,
            "data": [
                { "email": "alice@example.com" },
                { "email": "bob@example.com", "updatedAt": null }
            ]
        }),
    )
    .await;

    if let Some(error) = response.error {
        panic!(
            "createMany unexpectedly failed ({}): {}",
            error.code, error.message
        );
    }

    let payload = keyed_result(
        serde_json::from_slice(response.result.expect("missing rpc result").as_bytes())
            .expect("failed to parse rpc result"),
    );

    assert_eq!(payload["count"], json!(2));
    let rows = payload["data"]
        .as_array()
        .expect("createMany should return inserted rows");
    assert_eq!(rows.len(), 2);
    for row in rows {
        let updated_at = row["User__updated_at"]
            .as_str()
            .expect("updated_at should be returned as a string");
        nautilus_core::parse_datetime(updated_at)
            .expect("updated_at should be a valid RFC3339 timestamp");
    }

    drop(state);
    drop(temp_dir);
}

fn unique_email_schema_source() -> &'static str {
    r#"
datasource db {
  provider = "sqlite"
  url      = "sqlite::memory:"
}

model User {
  id    Int    @id @default(autoincrement())
  email String @unique
}
"#
}

async fn count_rows(state: &nautilus_engine::EngineState) -> u64 {
    let response = call_rpc_response(
        state,
        nautilus_protocol::QUERY_COUNT,
        json!({ "protocolVersion": PROTOCOL_VERSION, "model": "User" }),
    )
    .await;
    let result = response.result.expect("count should succeed");
    let body: serde_json::Value = serde_json::from_slice(result.as_bytes()).unwrap();
    body["count"]
        .as_u64()
        .unwrap_or_else(|| body.as_u64().expect("count"))
}

#[tokio::test]
async fn create_many_splits_rows_beyond_the_bind_parameter_limit() {
    let (state, temp_dir) = sqlite_state("create-many-tests", unique_email_schema_source()).await;
    let rows: Vec<_> = (0..40_000)
        .map(|i| json!({ "email": format!("user{i}@example.com") }))
        .collect();

    let response = call_rpc_response(
        &state,
        QUERY_CREATE_MANY,
        json!({ "protocolVersion": PROTOCOL_VERSION, "model": "User", "data": rows }),
    )
    .await;

    assert!(response.error.is_none(), "{:?}", response.error);
    assert_eq!(count_rows(&state).await, 40_000);

    drop(state);
    drop(temp_dir);
}

#[tokio::test]
async fn a_failing_later_chunk_rolls_back_the_earlier_ones() {
    let (state, temp_dir) = sqlite_state("create-many-tests", unique_email_schema_source()).await;
    let mut rows: Vec<_> = (0..40_000)
        .map(|i| json!({ "email": format!("user{i}@example.com") }))
        .collect();
    rows.push(json!({ "email": "user0@example.com" }));

    let response = call_rpc_response(
        &state,
        QUERY_CREATE_MANY,
        json!({ "protocolVersion": PROTOCOL_VERSION, "model": "User", "data": rows }),
    )
    .await;

    assert!(response.error.is_some(), "the duplicate email should fail");
    assert_eq!(count_rows(&state).await, 0);

    drop(state);
    drop(temp_dir);
}
