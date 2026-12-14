//! `@omit` fields and the `omit` argument: left out of reads, of included rows
//! at every depth and of the rows a write returns, brought back by `omit` or
//! `select`, and still read where the engine needs them as a key.

mod common;

use common::{call_rpc_json, call_rpc_response, keyed_result, parse_ir, sqlite_state};

use nautilus_engine::transport::Outgoing;
use nautilus_engine::{EngineState, handlers};
use nautilus_migrate::{DatabaseProvider, DdlGenerator};
use nautilus_protocol::{
    PROTOCOL_VERSION, ProtocolError, QUERY_CREATE, QUERY_CREATE_MANY, QUERY_DELETE,
    QUERY_FIND_FIRST, QUERY_FIND_MANY, QUERY_FIND_UNIQUE, QUERY_UPDATE, QUERY_UPSERT, RpcId,
    RpcRequest, TRANSACTION_BATCH,
};
use serde_json::{Value as JsonValue, json};
use tokio::sync::mpsc;

/// The tables of [`schema`], in an order they can be dropped in.
const TABLES: [&str; 5] = [
    "_PostToTag",
    "om_profiles",
    "om_posts",
    "om_tags",
    "om_users",
];

fn schema(provider: &str) -> String {
    format!(
        r#"
datasource db {{
  provider = "{provider}"
  url      = env("DATABASE_URL")
}}

model User {{
  id       Int      @id
  email    String   @unique
  name     String
  password String   @omit
  token    String?  @omit @map("api_token")
  posts    Post[]
  profile  Profile?

  @@map("om_users")
}}

model Profile {{
  id     Int    @id
  userId Int    @unique @omit @map("user_id")
  bio    String
  user   User   @relation(fields: [userId], references: [id])

  @@map("om_profiles")
}}

model Post {{
  id       Int    @id
  title    String
  body     String @omit
  authorId Int    @omit @map("author_id")
  author   User   @relation(fields: [authorId], references: [id])
  tags     Tag[]

  @@map("om_posts")
}}

model Tag {{
  id     Int    @id
  label  String
  secret String @omit @map("A")
  posts  Post[]

  @@map("om_tags")
}}
"#
    )
}

async fn call(state: &EngineState, method: &str, model: &str, params: JsonValue) -> JsonValue {
    let mut params = params;
    params["protocolVersion"] = json!(PROTOCOL_VERSION);
    params["model"] = json!(model);
    call_rpc_json(state, method, params).await
}

async fn find_many(state: &EngineState, model: &str, args: JsonValue) -> Vec<JsonValue> {
    call(state, QUERY_FIND_MANY, model, json!({ "args": args })).await["data"]
        .as_array()
        .expect("data should be an array")
        .clone()
}

/// The keys of a row object, sorted.
fn keys(row: &JsonValue) -> Vec<&str> {
    let mut keys: Vec<&str> = row
        .as_object()
        .expect("a row object")
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    keys
}

const USER_COLUMNS: [&str; 3] = ["om_users__email", "om_users__id", "om_users__name"];

/// Users 1 and 2; posts 10 and 11 are user 1's, 20 user 2's; tags 1 and 2 on
/// post 10. User 1 has a profile.
async fn seed(state: &EngineState) {
    for (id, email, name) in [(1, "ada@x.io", "Ada"), (2, "bob@x.io", "Bob")] {
        call(
            state,
            QUERY_CREATE,
            "User",
            json!({ "data": { "id": id, "email": email, "name": name,
                              "password": format!("hash-{id}"), "token": format!("tok-{id}") },
                    "returnData": false }),
        )
        .await;
    }
    call(
        state,
        QUERY_CREATE,
        "Profile",
        json!({ "data": { "id": 1, "userId": 1, "bio": "hi" }, "returnData": false }),
    )
    .await;
    for (id, label) in [(1, "rust"), (2, "sql")] {
        call(
            state,
            QUERY_CREATE,
            "Tag",
            json!({ "data": { "id": id, "label": label, "secret": format!("s{id}") },
                    "returnData": false }),
        )
        .await;
    }
    for post in [
        json!({ "id": 10, "title": "a1", "body": "b10", "authorId": 1,
                "tags": { "connect": [{ "id": 1 }, { "id": 2 }] } }),
        json!({ "id": 11, "title": "a2", "body": "b11", "authorId": 1 }),
        json!({ "id": 20, "title": "b1", "body": "b20", "authorId": 2 }),
    ] {
        call(
            state,
            QUERY_CREATE,
            "Post",
            json!({ "data": post, "returnData": false }),
        )
        .await;
    }
}

const BY_ID: fn() -> JsonValue = || json!([{ "id": "asc" }]);

async fn reads_leave_out_omit_fields(state: &EngineState) {
    let users = find_many(state, "User", json!({ "orderBy": BY_ID() })).await;
    assert_eq!(users.len(), 2);
    for user in &users {
        assert_eq!(keys(user), USER_COLUMNS);
    }

    let first = call(
        state,
        QUERY_FIND_FIRST,
        "User",
        json!({ "args": { "where": { "id": 2 } } }),
    )
    .await;
    assert_eq!(keys(&first["data"][0]), USER_COLUMNS);

    let unique = call(
        state,
        QUERY_FIND_UNIQUE,
        "User",
        json!({ "filter": { "id": 1 } }),
    )
    .await;
    assert_eq!(keys(&unique["data"][0]), USER_COLUMNS);
    assert_eq!(unique["data"][0]["om_users__name"], "Ada");

    let filtered = find_many(
        state,
        "User",
        json!({ "where": { "password": "hash-2" }, "orderBy": [{ "token": "desc" }] }),
    )
    .await;
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0]["om_users__id"], 2);
    assert_eq!(keys(&filtered[0]), USER_COLUMNS);
}

async fn a_query_brings_omit_fields_back_or_leaves_others_out(state: &EngineState) {
    let rows = find_many(
        state,
        "User",
        json!({
            "select": {"api_token": true}, "where": {"id": 1}
        }),
    )
    .await;
    assert_eq!(
        rows,
        [json!({"om_users__id": 1, "om_users__api_token": "tok-1"})]
    );
    let cases = [
        (
            json!({ "password": false }),
            vec![
                "om_users__email",
                "om_users__id",
                "om_users__name",
                "om_users__password",
            ],
        ),
        (
            json!({ "password": false, "token": false, "email": true }),
            vec![
                "om_users__api_token",
                "om_users__id",
                "om_users__name",
                "om_users__password",
            ],
        ),
        (
            json!({ "api_token": false, "name": true }),
            vec!["om_users__api_token", "om_users__email", "om_users__id"],
        ),
        (
            json!({ "password": true, "email": false }),
            USER_COLUMNS.to_vec(),
        ),
    ];
    for (omit, expected) in cases {
        let users = find_many(state, "User", json!({ "where": { "id": 1 }, "omit": omit })).await;
        assert_eq!(keys(&users[0]), expected, "{omit}");
    }

    let users = find_many(
        state,
        "User",
        json!({ "where": { "id": 1 }, "omit": { "password": false, "token": false } }),
    )
    .await;
    assert_eq!(users[0]["om_users__password"], "hash-1");
    assert_eq!(users[0]["om_users__api_token"], "tok-1");

    let selected = find_many(
        state,
        "User",
        json!({ "where": { "id": 2 }, "select": { "password": true } }),
    )
    .await;
    assert_eq!(keys(&selected[0]), ["om_users__id", "om_users__password"]);
    assert_eq!(selected[0]["om_users__password"], "hash-2");
}

async fn includes_leave_out_omit_fields_at_every_depth(state: &EngineState) {
    for (take, expected) in [(None, vec![2, 1]), (Some(1), vec![2]), (Some(-1), vec![1])] {
        let mut tags = json!({"orderBy": [{"secret": "desc"}]});
        if let Some(take) = take {
            tags["take"] = json!(take);
        }
        let posts = find_many(
            state,
            "Post",
            json!({
                "where": {"id": 10}, "include": {"tags": tags}
            }),
        )
        .await;
        let rows = posts[0]["tags_json"].as_array().unwrap();
        assert_eq!(
            rows.iter()
                .map(|row| row["id"].as_i64().unwrap())
                .collect::<Vec<_>>(),
            expected
        );
        assert_eq!(keys(&rows[0]), ["id", "label"]);
    }

    let users = find_many(
        state,
        "User",
        json!({ "orderBy": BY_ID(), "include": {
            "profile": true,
            "posts": { "orderBy": BY_ID(), "include": { "tags": { "orderBy": BY_ID() }, "author": true } }
        } }),
    )
    .await;
    assert_eq!(
        keys(&users[0]),
        [
            "om_users__email",
            "om_users__id",
            "om_users__name",
            "posts_json",
            "profile_json"
        ]
    );
    let posts = users[0]["posts_json"].as_array().unwrap();
    assert_eq!(posts.len(), 2);
    assert_eq!(keys(&posts[0]), ["author_json", "id", "tags_json", "title"]);
    assert_eq!(posts[0]["id"], 10);
    assert_eq!(posts[1]["id"], 11);
    assert_eq!(keys(&posts[0]["author_json"]), ["email", "id", "name"]);
    assert_eq!(posts[0]["author_json"]["id"], 1);
    let tags = posts[0]["tags_json"].as_array().unwrap();
    assert_eq!(tags.len(), 2);
    assert_eq!(keys(&tags[0]), ["id", "label"]);
    assert_eq!(keys(&users[0]["profile_json"]), ["bio", "id"]);
    assert_eq!(users[1]["profile_json"], JsonValue::Null);
    assert_eq!(users[1]["posts_json"][0]["id"], 20);

    let users = find_many(
        state,
        "User",
        json!({ "where": { "id": 1 }, "include": {
            "posts": { "orderBy": BY_ID(), "omit": { "body": false, "title": true, "authorId": false } }
        } }),
    )
    .await;
    let posts = users[0]["posts_json"].as_array().unwrap();
    assert_eq!(keys(&posts[0]), ["authorId", "body", "id"]);
    assert_eq!(posts[0]["body"], "b10");
    assert_eq!(posts[0]["authorId"], 1);

    let posts = find_many(
        state,
        "Post",
        json!({ "orderBy": BY_ID(), "include": { "author": true } }),
    )
    .await;
    assert_eq!(
        keys(&posts[0]),
        ["author_json", "om_posts__id", "om_posts__title"]
    );
    let authors: Vec<&JsonValue> = posts
        .iter()
        .map(|post| &post["author_json"]["id"])
        .collect();
    assert_eq!(authors, [&json!(1), &json!(1), &json!(2)]);

    let per_parent = find_many(
        state,
        "Post",
        json!({ "orderBy": BY_ID(), "include": { "author": { "skip": 0, "omit": { "password": false } } } }),
    )
    .await;
    assert_eq!(
        keys(&per_parent[2]),
        ["author_json", "om_posts__id", "om_posts__title"]
    );
    assert_eq!(
        keys(&per_parent[2]["author_json"]),
        ["email", "id", "name", "password"]
    );
    assert_eq!(per_parent[2]["author_json"]["password"], "hash-2");

    let profiles = find_many(
        state,
        "User",
        json!({ "orderBy": BY_ID(), "include": { "profile": { "skip": 0 } } }),
    )
    .await;
    assert_eq!(keys(&profiles[0]["profile_json"]), ["bio", "id"]);
    assert_eq!(profiles[1]["profile_json"], JsonValue::Null);

    let tags = find_many(
        state,
        "Tag",
        json!({ "orderBy": BY_ID(), "include": { "posts": { "omit": { "authorId": false } } } }),
    )
    .await;
    assert_eq!(
        keys(&tags[0]),
        ["om_tags__id", "om_tags__label", "posts_json"]
    );
    assert_eq!(keys(&tags[0]["posts_json"][0]), ["authorId", "id", "title"]);
}

/// SQLite and MySQL deduplicate in the engine, which needs the column in the
/// rows even when the result leaves it out.
async fn distinct_on_an_omit_field(state: &EngineState) {
    let rows = find_many(
        state,
        "Post",
        json!({
            "distinct": ["authorId"],
            "orderBy": [{"id": "asc"}, {"author_id": "desc"}],
            "select": {"id": true},
        }),
    )
    .await;
    assert_eq!(
        rows,
        [json!({"om_posts__id": 20}), json!({"om_posts__id": 10})]
    );

    let posts = find_many(
        state,
        "Post",
        json!({ "distinct": ["authorId"], "orderBy": [{ "authorId": "asc" }, { "id": "asc" }] }),
    )
    .await;
    let ids: Vec<&JsonValue> = posts.iter().map(|post| &post["om_posts__id"]).collect();
    assert_eq!(ids, [&json!(10), &json!(20)]);
    assert_eq!(keys(&posts[0]), ["om_posts__id", "om_posts__title"]);

    let posts = find_many(
        state,
        "Post",
        json!({
            "distinct": ["authorId"],
            "orderBy": [{"authorId": "desc"}, {"id": "asc"}],
            "take": 1,
        }),
    )
    .await;
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0]["om_posts__id"], 20);
}

async fn distinct_on_an_unselected_field(state: &EngineState) {
    let posts = find_many(
        state,
        "Post",
        json!({
            "distinct": ["authorId"],
            "select": {"id": true},
            "orderBy": [{"authorId": "asc"}, {"id": "asc"}]
        }),
    )
    .await;

    assert_eq!(
        posts,
        [json!({"om_posts__id": 10}), json!({"om_posts__id": 20})]
    );
}

async fn distinct_with_zero_take_returns_no_rows(state: &EngineState) {
    let rows = find_many(state, "Post", json!({"distinct": ["authorId"], "take": 0})).await;

    assert!(rows.is_empty());
}

async fn distinct_validates_fields_before_running_sql(state: &EngineState) {
    let rows = find_many(state, "Post", json!({"distinct": ["author_id"]})).await;
    assert_eq!(rows.len(), 2);

    for field in ["missing", "author"] {
        let response = call_rpc_response(
            state,
            QUERY_FIND_MANY,
            json!({"protocolVersion": PROTOCOL_VERSION, "model": "Post",
                   "args": {"distinct": [field]}}),
        )
        .await;
        let error = response.error.unwrap();
        assert_eq!(
            error.code,
            ProtocolError::InvalidParams(String::new()).code()
        );
        assert!(error.message.contains(field), "{}", error.message);
    }
}

async fn streamed_chunks_leave_out_omit_fields(state: &EngineState) {
    for args in [
        json!({ "orderBy": BY_ID() }),
        json!({ "orderBy": BY_ID(), "include": { "profile": true } }),
    ] {
        let (tx, mut rx) = mpsc::channel(8);
        let last = handlers::handle_request(
            state,
            RpcRequest {
                jsonrpc: "2.0".to_string(),
                id: Some(RpcId::Number(7)),
                method: QUERY_FIND_MANY.to_string(),
                params: serde_json::value::to_raw_value(&json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "model": "User",
                    "args": args,
                    "chunkSize": 1
                }))
                .unwrap(),
                trace_context: None,
            },
            tx,
        )
        .await;
        let first = rx
            .recv()
            .await
            .and_then(Outgoing::into_response)
            .expect("a partial chunk");
        for response in [first, last] {
            let result = keyed_result(
                serde_json::from_slice(response.result.expect("a result").as_bytes()).unwrap(),
            );
            let row = &result["data"][0];
            assert!(row.get("om_users__password").is_none(), "{args}: {row}");
            assert!(row.get("om_users__api_token").is_none(), "{args}: {row}");
        }
    }
}

async fn writes_return_rows_without_omit_fields(state: &EngineState) {
    let created = call(
        state,
        QUERY_CREATE,
        "User",
        json!({ "data": { "id": 3, "email": "cy@x.io", "name": "Cy", "password": "hash-3" } }),
    )
    .await;
    assert_eq!(keys(&created["data"][0]), USER_COLUMNS);

    let created = call(
        state,
        QUERY_CREATE,
        "User",
        json!({ "data": { "id": 4, "email": "di@x.io", "name": "Di", "password": "hash-4" },
                "omit": { "password": false, "name": true } }),
    )
    .await;
    assert_eq!(
        keys(&created["data"][0]),
        ["om_users__email", "om_users__id", "om_users__password"]
    );
    assert_eq!(created["data"][0]["om_users__password"], "hash-4");

    let updated = call(
        state,
        QUERY_UPDATE,
        "User",
        json!({ "filter": { "id": 3 }, "data": { "password": "hash-3b" } }),
    )
    .await;
    assert_eq!(keys(&updated["data"][0]), USER_COLUMNS);
    let updated = call(
        state,
        QUERY_UPDATE,
        "User",
        json!({ "filter": { "id": 3 }, "data": { "token": "tok-3" }, "omit": { "token": false } }),
    )
    .await;
    assert_eq!(updated["data"][0]["om_users__api_token"], "tok-3");
    assert!(updated["data"][0].get("om_users__password").is_none());

    for (id, expected) in [(5, "hash-5"), (5, "hash-5b")] {
        let upserted = call(
            state,
            QUERY_UPSERT,
            "User",
            json!({ "filter": { "id": id },
                    "create": { "id": id, "email": "ed@x.io", "name": "Ed", "password": expected },
                    "update": { "password": expected } }),
        )
        .await;
        assert_eq!(keys(&upserted["data"][0]), USER_COLUMNS);
        let upserted = call(
            state,
            QUERY_UPSERT,
            "User",
            json!({ "filter": { "id": id },
                    "create": { "id": id, "email": "ed@x.io", "name": "Ed", "password": expected },
                    "update": { "password": expected },
                    "omit": { "password": false } }),
        )
        .await;
        assert_eq!(upserted["data"][0]["om_users__password"], expected);
    }

    let many = call(
        state,
        QUERY_CREATE_MANY,
        "Tag",
        json!({ "data": [{ "id": 3, "label": "go", "secret": "s3" },
                         { "id": 4, "label": "c", "secret": "s4" }] }),
    )
    .await;
    for tag in many["data"].as_array().unwrap() {
        assert_eq!(keys(tag), ["om_tags__id", "om_tags__label"]);
    }

    let deleted = call(
        state,
        QUERY_DELETE,
        "Tag",
        json!({ "filter": { "id": 4 }, "omit": { "secret": false } }),
    )
    .await;
    assert_eq!(
        keys(&deleted["data"][0]),
        ["om_tags__A", "om_tags__id", "om_tags__label"]
    );
    let deleted = call(state, QUERY_DELETE, "Tag", json!({ "filter": { "id": 3 } })).await;
    assert_eq!(keys(&deleted["data"][0]), ["om_tags__id", "om_tags__label"]);

    let stored = find_many(
        state,
        "User",
        json!({ "where": { "id": { "in": [3, 4, 5] } }, "orderBy": BY_ID(), "omit": { "password": false } }),
    )
    .await;
    let passwords: Vec<&JsonValue> = stored
        .iter()
        .map(|user| &user["om_users__password"])
        .collect();
    assert_eq!(
        passwords,
        [&json!("hash-3b"), &json!("hash-4"), &json!("hash-5b")]
    );

    let nested = call(
        state,
        QUERY_CREATE,
        "User",
        json!({ "data": { "id": 6, "email": "fa@x.io", "name": "Fa", "password": "hash-6",
                          "posts": { "create": [{ "id": 60, "title": "f", "body": "b60" }] } } }),
    )
    .await;
    assert_eq!(keys(&nested["data"][0]), USER_COLUMNS);
    let post = find_many(
        state,
        "Post",
        json!({ "where": { "id": 60 }, "omit": { "authorId": false, "body": false } }),
    )
    .await;
    assert_eq!(post[0]["om_posts__author_id"], 6);
    assert_eq!(post[0]["om_posts__body"], "b60");
}

async fn invalid_omit_is_rejected(state: &EngineState) {
    let reads = [
        (json!({ "select": { "name": false } }), "select must enable"),
        (json!({ "select": {} }), "select must enable"),
        (
            json!({ "omit": { "api_token": false, "token": true } }),
            "conflicting values",
        ),
        (json!({ "include": ["posts.absent"] }), "unknown relation"),
        (json!({ "include": ["posts", true] }), "relation paths"),
        (json!({ "include": ["posts."] }), "empty relation name"),
        (
            json!({ "include": [format!("{}posts", "posts.author.".repeat(32))] }),
            "exceeds 64 relations",
        ),
        (json!({ "omit": { "id": true } }), "cannot leave out 'id'"),
        (
            json!({ "omit": { "posts": true } }),
            "omit names 'posts', which is not a scalar field",
        ),
        (
            json!({ "omit": { "_count": true } }),
            "omit names '_count', which is not a scalar field",
        ),
        (
            json!({ "omit": { "nope": true } }),
            "omit names unknown field 'nope'",
        ),
        (
            json!({ "omit": { "email": 1 } }),
            "omit.email must be true or false",
        ),
        (json!({ "omit": ["email"] }), "omit must be an object"),
        (
            json!({ "select": { "email": true }, "omit": { "name": true } }),
            "'select' and 'omit' cannot be used together",
        ),
        (
            json!({ "include": { "posts": { "omit": { "id": true } } } }),
            "include.posts.omit cannot leave out 'id'",
        ),
        (
            json!({ "include": { "posts": { "omit": { "author": true } } } }),
            "include.posts.omit names 'author', which is not a scalar field",
        ),
        (
            json!({ "include": { "posts": { "omit": { "password": false } } } }),
            "include.posts.omit names unknown field 'password'",
        ),
    ];
    for (args, expected) in reads {
        let response = call_rpc_response(
            state,
            QUERY_FIND_MANY,
            json!({ "protocolVersion": PROTOCOL_VERSION, "model": "User", "args": args }),
        )
        .await;
        let error = response
            .error
            .unwrap_or_else(|| panic!("findMany accepted {args}"));
        assert!(error.message.contains(expected), "{args}: {error:?}");
    }

    let response = call_rpc_response(
        state,
        QUERY_CREATE,
        json!({ "protocolVersion": PROTOCOL_VERSION, "model": "User",
                "data": { "id": 9, "email": "zz@x.io", "name": "Zz", "password": "p" },
                "omit": { "id": true } }),
    )
    .await;
    let error = response.error.expect("create accepted an omit of the key");
    assert!(error.message.contains("cannot leave out 'id'"), "{error:?}");
    assert!(
        find_many(state, "User", json!({ "where": { "id": 9 } }))
            .await
            .is_empty(),
        "a refused omit must not write the row"
    );

    let response = call_rpc_response(
        state,
        QUERY_UPDATE,
        json!({ "protocolVersion": PROTOCOL_VERSION, "model": "User",
                "filter": { "id": 1 }, "data": { "name": "Nope" }, "omit": { "posts": true } }),
    )
    .await;
    assert!(response.error.is_some());
    let user = find_many(state, "User", json!({ "where": { "id": 1 } })).await;
    assert_eq!(user[0]["om_users__name"], "Ada");
}

/// Protocol 2 names the columns once, without the omitted ones; read keyed it
/// is what protocol 1 writes.
async fn both_row_formats_leave_out_the_same_columns(state: &EngineState) {
    let args = json!({ "where": { "id": 1 }, "include": { "posts": { "orderBy": BY_ID() } } });
    let compact = call_rpc_response(
        state,
        QUERY_FIND_MANY,
        json!({ "protocolVersion": 2, "model": "User", "args": args }),
    )
    .await;
    let compact: JsonValue =
        serde_json::from_slice(compact.result.expect("a result").as_bytes()).unwrap();
    assert_eq!(
        compact["columns"],
        json!([
            "om_users__id",
            "om_users__email",
            "om_users__name",
            { "name": "posts_json", "many": true, "columns": ["id", "title"] }
        ])
    );
    let keyed = call_rpc_json(
        state,
        QUERY_FIND_MANY,
        json!({ "protocolVersion": 1, "model": "User", "args": args }),
    )
    .await;
    assert_eq!(keyed_result(compact), keyed);
}

async fn the_plan_cache_keeps_projections_apart(state: &EngineState) {
    for omit in [
        None,
        Some(json!({ "password": false })),
        None,
        Some(json!({ "password": false })),
        Some(json!({ "name": true })),
    ] {
        let mut args = json!({ "where": { "email": "bob@x.io" } });
        if let Some(omit) = &omit {
            args["omit"] = omit.clone();
        }
        let users = find_many(state, "User", args).await;
        let expected = match &omit {
            None => USER_COLUMNS.to_vec(),
            Some(omit) if omit.get("name").is_some() => vec!["om_users__email", "om_users__id"],
            Some(_) => vec![
                "om_users__email",
                "om_users__id",
                "om_users__name",
                "om_users__password",
            ],
        };
        assert_eq!(keys(&users[0]), expected, "{omit:?}");
    }
}

async fn a_batch_honours_each_operations_omit(state: &EngineState) {
    let result = call_rpc_json(
        state,
        TRANSACTION_BATCH,
        json!({ "protocolVersion": PROTOCOL_VERSION, "operations": [
            { "method": QUERY_FIND_MANY, "params": { "protocolVersion": PROTOCOL_VERSION, "model": "User",
              "args": { "where": { "id": 1 } } } },
            { "method": QUERY_FIND_MANY, "params": { "protocolVersion": PROTOCOL_VERSION, "model": "User",
              "args": { "where": { "id": 1 }, "omit": { "password": false } } } },
            { "method": QUERY_UPDATE, "params": { "protocolVersion": PROTOCOL_VERSION, "model": "User",
              "filter": { "id": 2 }, "data": { "name": "Bobby" }, "omit": { "token": false } } }
        ] }),
    )
    .await;
    let results = result["results"].as_array().unwrap();
    assert_eq!(keys(&results[0]["data"][0]), USER_COLUMNS);
    assert_eq!(results[1]["data"][0]["om_users__password"], "hash-1");
    assert_eq!(results[2]["data"][0]["om_users__api_token"], "tok-2");
    assert!(results[2]["data"][0].get("om_users__password").is_none());
}

async fn run(state: &EngineState) {
    seed(state).await;
    reads_leave_out_omit_fields(state).await;
    a_query_brings_omit_fields_back_or_leaves_others_out(state).await;
    includes_leave_out_omit_fields_at_every_depth(state).await;
    distinct_on_an_omit_field(state).await;
    distinct_on_an_unselected_field(state).await;
    distinct_with_zero_take_returns_no_rows(state).await;
    distinct_validates_fields_before_running_sql(state).await;
    streamed_chunks_leave_out_omit_fields(state).await;
    both_row_formats_leave_out_the_same_columns(state).await;
    the_plan_cache_keeps_projections_apart(state).await;
    a_batch_honours_each_operations_omit(state).await;
    writes_return_rows_without_omit_fields(state).await;
    invalid_omit_is_rejected(state).await;
}

#[tokio::test]
async fn omit_uses_logical_names_when_another_field_has_the_same_column_name() {
    let source = r#"
datasource db { provider = "sqlite" url = "sqlite::memory:" }
model Person {
  id Int @id
  contact String @map("email")
  secret String @map("contact") @omit
  notes Note[]
}
model Note {
  id Int @id
  personId Int
  person Person @relation(fields: [personId], references: [id])
}
"#;
    let (state, _dir) = sqlite_state("omit-overlapping-names", source).await;
    let created = call(
        &state,
        QUERY_CREATE,
        "Person",
        json!({
            "data": {"id": 1, "contact": "visible", "secret": "hidden"},
            "omit": {"contact": false}
        }),
    )
    .await;
    let expected = json!({"Person__id": 1, "Person__email": "visible"});
    assert_eq!(created["data"][0], expected);
    for args in [
        json!({"omit": {"contact": false}}),
        json!({"select": {"email": true}}),
    ] {
        assert_eq!(
            find_many(&state, "Person", args).await,
            std::slice::from_ref(&expected)
        );
    }
    call(
        &state,
        QUERY_CREATE,
        "Note",
        json!({"data": {"id": 1, "personId": 1}}),
    )
    .await;
    let notes = find_many(
        &state,
        "Note",
        json!({
            "include": {"person": {"omit": {"contact": false}}}
        }),
    )
    .await;
    assert_eq!(
        notes[0]["person_json"],
        json!({"id": 1, "contact": "visible"})
    );
    let rows = find_many(&state, "Person", json!({"include": ["notes.person", "*"]})).await;
    assert_eq!(
        rows[0]["notes_json"][0]["person_json"]["contact"],
        "visible"
    );
}

#[tokio::test]
async fn sqlite_omit() {
    let (state, _dir) = sqlite_state("omit", &schema("sqlite")).await;
    run(&state).await;
}

/// Create fresh tables on a server database, run `test`, and leave nothing behind.
async fn on_server<F>(provider: DatabaseProvider, schema_provider: &str, url: String, test: F)
where
    F: AsyncFnOnce(&EngineState),
{
    let quote = if schema_provider == "mysql" { '`' } else { '"' };
    let drop_all = || {
        TABLES
            .iter()
            .map(|table| format!("DROP TABLE IF EXISTS {quote}{table}{quote}"))
            .collect::<Vec<_>>()
    };
    let ir = parse_ir(&schema(schema_provider));
    let state = EngineState::new(ir.clone(), url, None).await.unwrap();
    state.execute_ddl_sql(drop_all()).await.unwrap();
    let ddl = DdlGenerator::new(provider)
        .generate_create_tables(&ir)
        .unwrap();
    state.execute_ddl_sql(ddl).await.unwrap();
    test(&state).await;
    state.execute_ddl_sql(drop_all()).await.unwrap();
}

#[tokio::test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
async fn postgres_omit() {
    let url = std::env::var("NAUTILUS_TEST_POSTGRES_URL")
        .expect("set NAUTILUS_TEST_POSTGRES_URL for the PostgreSQL omit tests");
    on_server(
        DatabaseProvider::Postgres,
        "postgresql",
        url,
        async |state| run(state).await,
    )
    .await;
}

#[tokio::test]
#[ignore = "requires MySQL; set NAUTILUS_TEST_MYSQL_URL"]
async fn mysql_omit() {
    let url = std::env::var("NAUTILUS_TEST_MYSQL_URL")
        .expect("set NAUTILUS_TEST_MYSQL_URL for the MySQL omit tests");
    on_server(DatabaseProvider::Mysql, "mysql", url, async |state| {
        run(state).await
    })
    .await;
}
