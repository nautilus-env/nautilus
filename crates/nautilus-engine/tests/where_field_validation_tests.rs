mod common;

use common::{call_rpc_response, sqlite_state};
use nautilus_protocol::{
    PROTOCOL_VERSION, QUERY_COUNT, QUERY_DELETE_MANY, QUERY_FIND_MANY, QUERY_UPDATE_MANY,
    error::ERR_INVALID_FILTER,
};
use serde_json::json;

const SCHEMA: &str = r#"
datasource db {
  provider = "sqlite"
  url      = "sqlite::memory:"
}

model User {
  id    Int    @id @default(autoincrement())
  email String @unique @map("email_address")
  posts Post[]
}

model Post {
  id       Int    @id @default(autoincrement())
  title    String
  authorId Int
  author   User   @relation(fields: [authorId], references: [id])
}
"#;

fn assert_unknown_field(response: nautilus_protocol::RpcResponse, field: &str) {
    let error = response.error.expect("an unknown field should be refused");
    assert_eq!(error.code, ERR_INVALID_FILTER, "{}", error.message);
    assert!(
        error.message.contains(&format!("'{field}'")),
        "message should name '{field}': {}",
        error.message
    );
}

#[tokio::test]
async fn unknown_fields_in_where_are_refused_before_querying() {
    let (state, temp_dir) = sqlite_state("where-field-validation", SCHEMA).await;

    for (args, field) in [
        (json!({ "where": { "nonexistent": "x" } }), "nonexistent"),
        (
            json!({ "where": { "OR": [{ "email": "a" }, { "bogus": 1 }] } }),
            "bogus",
        ),
        (
            json!({ "where": { "posts": { "some": { "missing": 1 } } } }),
            "missing",
        ),
    ] {
        let response = call_rpc_response(
            &state,
            QUERY_FIND_MANY,
            json!({ "protocolVersion": PROTOCOL_VERSION, "model": "User", "args": args }),
        )
        .await;
        assert_unknown_field(response, field);
    }

    let count = call_rpc_response(
        &state,
        QUERY_COUNT,
        json!({ "protocolVersion": PROTOCOL_VERSION, "model": "User", "args": { "where": { "nope": 1 } } }),
    )
    .await;
    assert_unknown_field(count, "nope");

    let update = call_rpc_response(
        &state,
        QUERY_UPDATE_MANY,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "User",
            "filter": { "nope": 1 },
            "data": { "email": "b" }
        }),
    )
    .await;
    assert_unknown_field(update, "nope");

    let delete = call_rpc_response(
        &state,
        QUERY_DELETE_MANY,
        json!({ "protocolVersion": PROTOCOL_VERSION, "model": "User", "filter": { "nope": 1 } }),
    )
    .await;
    assert_unknown_field(delete, "nope");

    drop(state);
    drop(temp_dir);
}

#[tokio::test]
async fn known_fields_by_schema_or_column_name_still_filter() {
    let (state, temp_dir) = sqlite_state("where-field-validation", SCHEMA).await;

    for where_ in [
        json!({ "email": "a@example.com" }),
        json!({ "email_address": "a@example.com" }),
        json!({ "posts": { "none": { "title": "draft" } } }),
    ] {
        let response = call_rpc_response(
            &state,
            QUERY_FIND_MANY,
            json!({ "protocolVersion": PROTOCOL_VERSION, "model": "User", "args": { "where": where_ } }),
        )
        .await;
        assert!(response.error.is_none(), "{where_}: {:?}", response.error);
    }

    drop(state);
    drop(temp_dir);
}
