//! `findUnique` answers with the one row a unique filter identifies: the
//! filter must be a plain equality on the primary key or a unique constraint,
//! and `args` may shape that row with `select`, `include` and `omit`.

mod common;

use common::{call_rpc_json, call_rpc_response, sqlite_state};
use nautilus_engine::EngineState;
use nautilus_protocol::{
    PROTOCOL_VERSION, QUERY_CREATE, QUERY_FIND_UNIQUE, QUERY_FIND_UNIQUE_OR_THROW,
};
use serde_json::{Value as JsonValue, json};

fn schema() -> &'static str {
    r#"
datasource db {
  provider = "sqlite"
  url      = env("DATABASE_URL")
}

model User {
  id    Int    @id
  email String @unique
  name  String
  posts Post[]

  @@map("fu_users")
}

model Post {
  id       Int    @id
  title    String
  authorId Int    @map("author_id")
  author   User   @relation(fields: [authorId], references: [id])

  @@map("fu_posts")
}
"#
}

async fn seeded() -> (EngineState, tempfile::TempDir) {
    let (state, dir) = sqlite_state("find-unique", schema()).await;
    for user in [
        json!({ "id": 1, "email": "ann@x.io", "name": "Ann" }),
        json!({ "id": 2, "email": "ANN@x.io", "name": "Ann" }),
    ] {
        create(&state, "User", user).await;
    }
    for post in [
        json!({ "id": 10, "title": "a", "authorId": 1 }),
        json!({ "id": 11, "title": "b", "authorId": 1 }),
    ] {
        create(&state, "Post", post).await;
    }
    (state, dir)
}

async fn create(state: &EngineState, model: &str, data: JsonValue) {
    call_rpc_json(
        state,
        QUERY_CREATE,
        json!({ "protocolVersion": PROTOCOL_VERSION, "model": model, "data": data }),
    )
    .await;
}

fn params(filter: JsonValue, args: Option<JsonValue>) -> JsonValue {
    let mut params = json!({
        "protocolVersion": PROTOCOL_VERSION,
        "model": "User",
        "filter": filter,
    });
    if let Some(args) = args {
        params["args"] = args;
    }
    params
}

async fn rows(state: &EngineState, filter: JsonValue, args: Option<JsonValue>) -> Vec<JsonValue> {
    call_rpc_json(state, QUERY_FIND_UNIQUE, params(filter, args)).await["data"]
        .as_array()
        .expect("data should be an array")
        .clone()
}

async fn refusal(state: &EngineState, filter: JsonValue, args: Option<JsonValue>) -> String {
    let response = call_rpc_response(state, QUERY_FIND_UNIQUE, params(filter.clone(), args)).await;
    response
        .error
        .unwrap_or_else(|| panic!("{filter} should be refused"))
        .message
}

#[tokio::test]
async fn a_plain_equality_on_a_unique_field_finds_its_row() {
    let (state, _dir) = seeded().await;
    for filter in [
        json!({ "email": "ann@x.io" }),
        json!({ "email": { "eq": "ann@x.io" } }),
        json!({ "id": 1 }),
        json!({ "where": { "id": 1 } }),
    ] {
        let found = rows(&state, filter.clone(), None).await;
        assert_eq!(found.len(), 1, "{filter}");
        assert_eq!(found[0]["fu_users__id"], 1, "{filter}");
    }
    assert!(
        rows(&state, json!({ "email": "nobody@x.io" }), None)
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn a_filter_that_can_match_several_rows_is_refused() {
    let (state, _dir) = seeded().await;
    for (filter, expected) in [
        (
            json!({ "email": { "contains": "x.io" } }),
            "must be a value to equal",
        ),
        (
            json!({ "email": { "eq": "ANN@X.IO", "mode": "insensitive" } }),
            "must be a value to equal",
        ),
        (json!({ "email": null }), "must be a value to equal"),
        (
            json!({ "email": { "eq": null } }),
            "must be a value to equal",
        ),
        (json!({ "id": { "gt": 0 } }), "must be a value to equal"),
        (json!({ "name": "Ann" }), "does not match the primary key"),
        (
            json!({ "id": 1, "name": "Ann" }),
            "does not match the primary key",
        ),
    ] {
        let message = refusal(&state, filter.clone(), None).await;
        assert!(message.contains(expected), "{filter}: {message}");
    }
}

#[tokio::test]
async fn args_shape_the_row_of_a_unique_filter() {
    let (state, _dir) = seeded().await;

    let selected = rows(
        &state,
        json!({ "email": "ann@x.io" }),
        Some(json!({ "select": { "name": true } })),
    )
    .await;
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0]["fu_users__name"], "Ann");
    assert!(selected[0].get("fu_users__email").is_none());

    let included = rows(
        &state,
        json!({ "id": 1 }),
        Some(json!({ "include": { "posts": true } })),
    )
    .await;
    assert_eq!(included.len(), 1);
    assert_eq!(
        included[0]["posts_json"]
            .as_array()
            .expect("included posts")
            .len(),
        2
    );

    let omitted = rows(
        &state,
        json!({ "id": 2 }),
        Some(json!({ "omit": { "email": true } })),
    )
    .await;
    assert_eq!(omitted.len(), 1);
    assert!(omitted[0].get("fu_users__email").is_none());
    assert_eq!(omitted[0]["fu_users__name"], "Ann");

    let none = rows(
        &state,
        json!({ "id": 3 }),
        Some(json!({ "include": { "posts": true } })),
    )
    .await;
    assert!(none.is_empty());

    for (args, expected) in [
        (
            json!({ "orderBy": { "id": "asc" } }),
            "'orderBy' does not apply",
        ),
        (json!({ "take": 2 }), "'take' does not apply"),
        (json!(["select"]), "args must be an object"),
    ] {
        let message = refusal(&state, json!({ "id": 1 }), Some(args.clone())).await;
        assert!(message.contains(expected), "{args}: {message}");
    }
    let message = refusal(
        &state,
        json!({ "email": { "contains": "x" } }),
        Some(json!({ "include": { "posts": true } })),
    )
    .await;
    assert!(message.contains("must be a value to equal"), "{message}");
}

#[tokio::test]
async fn find_unique_or_throw_with_args() {
    let (state, _dir) = seeded().await;
    let found = call_rpc_json(
        &state,
        QUERY_FIND_UNIQUE_OR_THROW,
        params(
            json!({ "id": 1 }),
            Some(json!({ "select": { "email": true } })),
        ),
    )
    .await;
    assert_eq!(found["data"][0]["fu_users__email"], "ann@x.io");

    let response = call_rpc_response(
        &state,
        QUERY_FIND_UNIQUE_OR_THROW,
        params(
            json!({ "id": 9 }),
            Some(json!({ "select": { "email": true } })),
        ),
    )
    .await;
    let error = response.error.expect("no row should be an error");
    assert!(error.message.contains("no record found"), "{error:?}");
}
