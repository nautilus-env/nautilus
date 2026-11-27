//! `skip` reaches every provider as a bound `OFFSET` (on PostgreSQL up to
//! 1,000): each statement that pages binds its own offset, whether it comes
//! from the plan cache, a relation include, a cursor, a count, a group or a
//! stream.

mod common;

use common::{call_rpc_json, keyed_result, parse_ir, sqlite_state};

use nautilus_engine::transport::Outgoing;
use nautilus_engine::{EngineState, handlers};
use nautilus_migrate::{DatabaseProvider, DdlGenerator};
use nautilus_protocol::{
    ENGINE_METRICS, PROTOCOL_VERSION, QUERY_COUNT, QUERY_CREATE, QUERY_FIND_MANY, QUERY_GROUP_BY,
    RpcId, RpcRequest, RpcResponse, TRANSACTION_COMMIT, TRANSACTION_START,
};
use serde_json::{Value as JsonValue, json};
use tokio::sync::mpsc;

/// The tables of [`schema`], in an order they can be dropped in.
const TABLES: [&str; 2] = ["offset_posts", "offset_authors"];

const AUTHORS: i64 = 12;

fn schema(provider: &str) -> String {
    format!(
        r#"
datasource db {{
  provider = "{provider}"
  url      = env("DATABASE_URL")
}}

model Author {{
  id    Int    @id
  rank  Int
  posts Post[]

  @@map("offset_authors")
}}

model Post {{
  id       Int    @id
  authorId Int
  author   Author @relation(fields: [authorId], references: [id])

  @@map("offset_posts")
}}
"#
    )
}

async fn call(state: &EngineState, method: &str, model: &str, args: JsonValue) -> JsonValue {
    call_rpc_json(
        state,
        method,
        json!({ "protocolVersion": PROTOCOL_VERSION, "model": model, "args": args }),
    )
    .await
}

/// Authors 1–12 with `rank = id % 3`; author `n` writes posts `10n + 1` and
/// `10n + 2`.
async fn seed(state: &EngineState) {
    for id in 1..=AUTHORS {
        call_rpc_json(
            state,
            QUERY_CREATE,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "model": "Author",
                "data": { "id": id, "rank": id % 3 }
            }),
        )
        .await;
        for post in [10 * id + 1, 10 * id + 2] {
            call_rpc_json(
                state,
                QUERY_CREATE,
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "model": "Post",
                    "data": { "id": post, "authorId": id }
                }),
            )
            .await;
        }
    }
}

fn ids(result: &JsonValue, key: &str) -> Vec<i64> {
    result["data"]
        .as_array()
        .expect("data should be an array")
        .iter()
        .map(|row| row[key].as_i64().expect("id should be an integer"))
        .collect()
}

fn author_ids(result: &JsonValue) -> Vec<i64> {
    ids(result, "offset_authors__id")
}

/// Ids `from..=to`, clipped to the seeded authors.
fn span(from: i64, to: i64) -> Vec<i64> {
    (from..=to.min(AUTHORS)).collect()
}

fn plan_cache_lookups(metrics: &JsonValue) -> u64 {
    let section = &metrics["planCache"]["findMany"];
    section["hits"].as_u64().unwrap() + section["misses"].as_u64().unwrap()
}

async fn pages_of_one_listing(state: &EngineState) {
    let page = |skip: u32| {
        call(
            state,
            QUERY_FIND_MANY,
            "Author",
            json!({
                "where": { "rank": { "gte": 0 } },
                "orderBy": [{ "id": "asc" }],
                "take": 3,
                "skip": skip
            }),
        )
    };
    for skip in [9, 9, 9, 9, 9, 0, 3, 6, 10] {
        let ids = author_ids(&page(skip).await);
        assert_eq!(
            ids,
            span(i64::from(skip) + 1, i64::from(skip) + 3),
            "skip {skip}"
        );
    }

    let metrics = || {
        call_rpc_json(
            state,
            ENGINE_METRICS,
            json!({ "protocolVersion": PROTOCOL_VERSION }),
        )
    };
    let before = plan_cache_lookups(&metrics().await);
    for skip in [1_001, 5_000] {
        assert!(author_ids(&page(skip).await).is_empty(), "skip {skip}");
    }
    let deep_lookups = plan_cache_lookups(&metrics().await) - before;
    if state.dialect().binds_offset(5_000) {
        assert_eq!(deep_lookups, 2, "a bound offset replays the cached plan");
    } else {
        assert_eq!(
            deep_lookups, 0,
            "a written-in offset bypasses the plan cache"
        );
    }

    let tail = call(
        state,
        QUERY_FIND_MANY,
        "Author",
        json!({ "orderBy": [{ "id": "asc" }], "skip": 10 }),
    )
    .await;
    assert_eq!(author_ids(&tail), [11, 12], "skip without take");
}

async fn pages_beside_other_clauses(state: &EngineState) {
    let with_posts = call(
        state,
        QUERY_FIND_MANY,
        "Author",
        json!({
            "orderBy": [{ "id": "asc" }],
            "take": 2,
            "skip": 4,
            "include": {
                "posts": { "orderBy": [{ "id": "asc" }], "take": 1, "skip": 1 }
            }
        }),
    )
    .await;
    assert_eq!(author_ids(&with_posts), [5, 6]);
    let second_posts: Vec<Vec<i64>> = with_posts["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|author| {
            author["posts_json"]
                .as_array()
                .expect("posts should be an array")
                .iter()
                .map(|post| post["id"].as_i64().unwrap())
                .collect()
        })
        .collect();
    assert_eq!(second_posts, [vec![52], vec![62]]);

    let after_cursor = call(
        state,
        QUERY_FIND_MANY,
        "Author",
        json!({
            "where": { "rank": { "gte": 0 } },
            "cursor": { "id": 5 },
            "orderBy": [{ "id": "asc" }],
            "take": 2,
            "skip": 1
        }),
    )
    .await;
    assert_eq!(author_ids(&after_cursor), [6, 7]);

    let second_rank = call(
        state,
        QUERY_FIND_MANY,
        "Author",
        json!({
            "distinct": ["rank"],
            "orderBy": [{ "rank": "asc" }, { "id": "asc" }],
            "take": 1,
            "skip": 1
        }),
    )
    .await;
    assert_eq!(author_ids(&second_rank), [1], "first author of rank 1");

    let counted = call(
        state,
        QUERY_COUNT,
        "Author",
        json!({ "where": { "rank": 1 }, "take": 2, "skip": 3 }),
    )
    .await;
    assert_eq!(
        counted,
        json!({ "count": 1 }),
        "rank 1 holds authors 1, 4, 7 and 10"
    );

    let groups = call(
        state,
        QUERY_GROUP_BY,
        "Author",
        json!({
            "by": ["rank"],
            "count": { "_all": true },
            "orderBy": [{ "rank": "asc" }],
            "take": 1,
            "skip": 2
        }),
    )
    .await;
    assert_eq!(
        groups,
        json!({ "data": [{ "rank": 2, "_count": { "_all": 4 } }] })
    );
}

async fn pages_streamed_and_in_a_transaction(state: &EngineState) {
    let (sender, mut partials) = mpsc::channel(8);
    let last = handlers::handle_request(
        state,
        RpcRequest {
            jsonrpc: "2.0".to_string(),
            id: Some(RpcId::String("stream".to_string())),
            method: QUERY_FIND_MANY.to_string(),
            params: serde_json::value::to_raw_value(&json!({
                "protocolVersion": PROTOCOL_VERSION,
                "model": "Author",
                "args": { "orderBy": [{ "id": "asc" }], "take": 3, "skip": 7 },
                "chunkSize": 2
            }))
            .unwrap(),
            trace_context: None,
        },
        sender,
    )
    .await;
    let first = partials
        .recv()
        .await
        .and_then(Outgoing::into_response)
        .expect("missing partial chunk");
    assert_eq!(first.partial, Some(true));
    assert_eq!(author_ids(&result_of(first)), [8, 9]);
    assert_eq!(author_ids(&result_of(last)), [10]);

    let started = call_rpc_json(
        state,
        TRANSACTION_START,
        json!({ "protocolVersion": PROTOCOL_VERSION }),
    )
    .await;
    let transaction = started["id"].as_str().expect("transaction id").to_string();
    for skip in [8, 2] {
        let page = call_rpc_json(
            state,
            QUERY_FIND_MANY,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "model": "Author",
                "args": { "orderBy": [{ "id": "asc" }], "take": 2, "skip": skip },
                "transactionId": transaction
            }),
        )
        .await;
        assert_eq!(author_ids(&page), span(skip + 1, skip + 2), "skip {skip}");
    }
    call_rpc_json(
        state,
        TRANSACTION_COMMIT,
        json!({ "protocolVersion": PROTOCOL_VERSION, "id": transaction }),
    )
    .await;
}

fn result_of(response: RpcResponse) -> JsonValue {
    if let Some(error) = response.error {
        panic!("RPC failed ({}): {}", error.code, error.message);
    }
    keyed_result(
        serde_json::from_slice(response.result.expect("missing result").as_bytes()).unwrap(),
    )
}

async fn run(state: &EngineState) {
    seed(state).await;
    pages_of_one_listing(state).await;
    pages_beside_other_clauses(state).await;
    pages_streamed_and_in_a_transaction(state).await;
}

#[tokio::test]
async fn sqlite_binds_every_offset() {
    let (state, _dir) = sqlite_state("offset-paging", &schema("sqlite")).await;
    run(&state).await;
}

/// Run on fresh tables of a server database, and leave nothing behind.
async fn on_server(provider: DatabaseProvider, schema_provider: &str, url: String) {
    let quote = if schema_provider == "mysql" { '`' } else { '"' };
    let drop_tables = || {
        TABLES
            .iter()
            .map(|table| format!("DROP TABLE IF EXISTS {quote}{table}{quote}"))
            .collect::<Vec<_>>()
    };
    let ir = parse_ir(&schema(schema_provider));
    let state = EngineState::new(ir.clone(), url, None).await.unwrap();
    state.execute_ddl_sql(drop_tables()).await.unwrap();
    let ddl = DdlGenerator::new(provider)
        .generate_create_tables(&ir)
        .unwrap();
    state.execute_ddl_sql(ddl).await.unwrap();
    run(&state).await;
    state.execute_ddl_sql(drop_tables()).await.unwrap();
}

#[tokio::test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
async fn postgres_binds_every_offset() {
    let url = std::env::var("NAUTILUS_TEST_POSTGRES_URL")
        .expect("set NAUTILUS_TEST_POSTGRES_URL for the PostgreSQL offset tests");
    on_server(DatabaseProvider::Postgres, "postgresql", url).await;
}

#[tokio::test]
#[ignore = "requires MySQL; set NAUTILUS_TEST_MYSQL_URL"]
async fn mysql_binds_every_offset() {
    let url = std::env::var("NAUTILUS_TEST_MYSQL_URL")
        .expect("set NAUTILUS_TEST_MYSQL_URL for the MySQL offset tests");
    on_server(DatabaseProvider::Mysql, "mysql", url).await;
}
