//! The `source` argument of a read on PostgreSQL: a declared function that
//! returns a model's rows, read in place of the model's table by `findMany`,
//! `findFirst`, `count`, `aggregate`, `groupBy` and `explain`.

mod common;

use common::{call_rpc_json, call_rpc_response, parse_ir, sqlite_state};

use nautilus_engine::EngineState;
use nautilus_migrate::{DatabaseProvider, DdlGenerator};
use nautilus_protocol::error::ERR_INVALID_REQUEST_PARAMS;
use nautilus_protocol::{
    PROTOCOL_VERSION, QUERY_AGGREGATE, QUERY_COUNT, QUERY_CREATE, QUERY_EXPLAIN, QUERY_FIND_FIRST,
    QUERY_FIND_MANY, QUERY_GROUP_BY, TRANSACTION_ROLLBACK, TRANSACTION_START,
};
use serde_json::{Value as JsonValue, json};

const SCHEMA: &str = r#"
datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
}

enum P11Mood {
  Happy
  Grumpy
  @@map("p11_mood")
}

model P11Author {
  id    BigInt    @id @default(autoincrement())
  name  String
  posts P11Post[]
  @@map("p11_authors")
}

model P11Post {
  id       BigInt         @id @default(autoincrement())
  title    String
  mood     P11Mood
  score    Decimal(10, 2)
  authorId BigInt         @map("author_id")
  author   P11Author      @relation(fields: [authorId], references: [id])
  comments P11Comment[]
  secret   String?        @omit
  @@map("p11_posts")
}

model P11Comment {
  id     BigInt  @id @default(autoincrement())
  body   String
  postId BigInt  @map("post_id")
  post   P11Post @relation(fields: [postId], references: [id])
  @@map("p11_comments")
}

#[language(sql)]
#[volatility(Stable)]
function p11_posts_by_mood(wanted P11Mood, max_rows Int = 100) P11Post[] {
  "SELECT * FROM p11_posts WHERE mood = wanted ORDER BY id LIMIT max_rows"
}

#[language(sql)]
#[volatility(Stable)]
function p11_shouted() P11Post[] {
  "SELECT id, upper(title), mood, score, author_id, secret FROM p11_posts"
}

#[language(sql)]
function p11_post(post_id BigInt) P11Post {
  "SELECT * FROM p11_posts WHERE id = post_id"
}

#[language(sql)]
function p11_authors() P11Author[] {
  "SELECT * FROM p11_authors"
}

#[language(sql)]
function p11_title(prefix String) String {
  "SELECT prefix || '!'"
}
"#;

const POSTS_BY_MOOD: [&str; 2] = ["\"p11_mood\"", "integer"];

async fn call(state: &EngineState, method: &str, params: JsonValue) -> JsonValue {
    let mut params = params;
    params["protocolVersion"] = json!(PROTOCOL_VERSION);
    call_rpc_json(state, method, params).await
}

async fn call_error(state: &EngineState, method: &str, params: JsonValue) -> (i32, String) {
    let mut params = params;
    params["protocolVersion"] = json!(PROTOCOL_VERSION);
    let error = call_rpc_response(state, method, params)
        .await
        .error
        .unwrap_or_else(|| panic!("{method} should fail"));
    (error.code, error.message)
}

fn by_mood(mood: &str) -> JsonValue {
    json!({ "name": "p11_posts_by_mood", "argTypes": POSTS_BY_MOOD, "args": { "wanted": mood } })
}

async fn read(state: &EngineState, method: &str, model: &str, args: JsonValue) -> JsonValue {
    call(state, method, json!({ "model": model, "args": args })).await
}

fn titles(result: &JsonValue) -> Vec<String> {
    result["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["p11_posts__title"].as_str().unwrap().to_string())
        .collect()
}

async fn seed(state: &EngineState) {
    for name in ["ann", "bob"] {
        call(
            state,
            QUERY_CREATE,
            json!({ "model": "P11Author", "data": { "name": name } }),
        )
        .await;
    }
    for (title, mood, score, author) in [
        ("one", "Happy", "1.50", 1),
        ("two", "Grumpy", "2.00", 1),
        ("three", "Happy", "3.25", 2),
        ("four", "Happy", "4.00", 2),
    ] {
        call(
            state,
            QUERY_CREATE,
            json!({
                "model": "P11Post",
                "data": { "title": title, "mood": mood, "score": score, "authorId": author },
            }),
        )
        .await;
    }
    for (body, post) in [("a", 1), ("b", 1), ("c", 3)] {
        call(
            state,
            QUERY_CREATE,
            json!({ "model": "P11Comment", "data": { "body": body, "postId": post } }),
        )
        .await;
    }
}

async fn find_many_reads_the_function_rows(state: &EngineState) {
    let all = read(
        state,
        QUERY_FIND_MANY,
        "P11Post",
        json!({ "source": by_mood("Happy"), "orderBy": [{ "title": "asc" }] }),
    )
    .await;
    assert_eq!(titles(&all), ["four", "one", "three"]);
    assert!(all["data"][0].get("p11_posts__secret").is_none(), "{all}");

    let page = read(
        state,
        QUERY_FIND_MANY,
        "P11Post",
        json!({
            "source": by_mood("Happy"),
            "where": { "score": { "gt": "1.50" } },
            "orderBy": [{ "id": "desc" }],
            "take": 1,
            "skip": 1,
        }),
    )
    .await;
    assert_eq!(titles(&page), ["three"]);

    let limited = read(
        state,
        QUERY_FIND_MANY,
        "P11Post",
        json!({
            "source": {
                "name": "p11_posts_by_mood",
                "argTypes": POSTS_BY_MOOD,
                "args": { "wanted": "Happy", "max_rows": 1 },
            },
        }),
    )
    .await;
    assert_eq!(titles(&limited), ["one"]);

    let shouted = read(
        state,
        QUERY_FIND_MANY,
        "P11Post",
        json!({
            "source": { "name": "p11_shouted", "argTypes": [] },
            "where": { "title": { "startsWith": "T" } },
            "orderBy": [{ "title": "asc" }],
        }),
    )
    .await;
    assert_eq!(titles(&shouted), ["THREE", "TWO"]);

    let first = read(
        state,
        QUERY_FIND_FIRST,
        "P11Post",
        json!({ "source": by_mood("Grumpy") }),
    )
    .await;
    assert_eq!(titles(&first), ["two"]);
}

async fn relations_and_projections_follow_the_function_rows(state: &EngineState) {
    let included = read(
        state,
        QUERY_FIND_MANY,
        "P11Post",
        json!({
            "source": by_mood("Happy"),
            "where": { "comments": { "some": { "body": { "in": ["a", "c"] } } } },
            "orderBy": [{ "id": "asc" }],
            "include": { "author": true, "_count": { "select": { "comments": true } } },
        }),
    )
    .await;
    assert_eq!(titles(&included), ["one", "three"]);
    let rows = included["data"].as_array().unwrap();
    assert_eq!(rows[0]["author_json"]["name"], "ann", "{included}");
    assert_eq!(rows[1]["author_json"]["name"], "bob", "{included}");
    assert_eq!(rows[0]["_count"], json!({ "comments": 2 }), "{included}");
    assert_eq!(rows[1]["_count"], json!({ "comments": 1 }), "{included}");

    let selected = read(
        state,
        QUERY_FIND_MANY,
        "P11Post",
        json!({
            "source": by_mood("Grumpy"),
            "select": { "title": true },
        }),
    )
    .await;
    assert_eq!(
        selected["data"],
        json!([{ "p11_posts__id": 2, "p11_posts__title": "two" }])
    );

    let ordered_by_count = read(
        state,
        QUERY_FIND_MANY,
        "P11Post",
        json!({
            "source": by_mood("Happy"),
            "orderBy": [{ "comments": { "_count": "desc" } }, { "id": "asc" }],
        }),
    )
    .await;
    assert_eq!(titles(&ordered_by_count), ["one", "three", "four"]);
}

async fn a_cursor_pages_through_the_function_rows(state: &EngineState) {
    let after = read(
        state,
        QUERY_FIND_MANY,
        "P11Post",
        json!({
            "source": by_mood("Happy"),
            "orderBy": [{ "title": "asc" }],
            "cursor": { "id": 1 },
            "take": 2,
        }),
    )
    .await;
    assert_eq!(titles(&after), ["one", "three"]);

    let before = read(
        state,
        QUERY_FIND_MANY,
        "P11Post",
        json!({
            "source": by_mood("Happy"),
            "orderBy": [{ "title": "asc" }],
            "cursor": { "id": 1 },
            "take": -2,
        }),
    )
    .await;
    assert_eq!(titles(&before), ["four", "one"]);
}

async fn counts_and_aggregates_read_the_function_rows(state: &EngineState) {
    let count = read(
        state,
        QUERY_COUNT,
        "P11Post",
        json!({ "source": by_mood("Happy") }),
    )
    .await;
    assert_eq!(count["count"], 3, "{count}");
    let window = read(
        state,
        QUERY_COUNT,
        "P11Post",
        json!({ "source": by_mood("Happy"), "where": { "authorId": 2 }, "take": 1 }),
    )
    .await;
    assert_eq!(window["count"], 1, "{window}");

    let aggregate = read(
        state,
        QUERY_AGGREGATE,
        "P11Post",
        json!({ "source": by_mood("Happy"), "count": { "_all": true }, "sum": { "score": true } }),
    )
    .await;
    assert_eq!(
        aggregate["data"][0]["_count"],
        json!({ "_all": 3 }),
        "{aggregate}"
    );
    assert_eq!(
        aggregate["data"][0]["_sum"],
        json!({ "score": "8.75" }),
        "{aggregate}"
    );

    let groups = read(
        state,
        QUERY_GROUP_BY,
        "P11Post",
        json!({
            "source": by_mood("Happy"),
            "by": ["authorId"],
            "count": { "_all": true },
            "orderBy": [{ "authorId": "asc" }],
        }),
    )
    .await;
    assert_eq!(
        groups["data"],
        json!([
            { "authorId": 1, "_count": { "_all": 1 } },
            { "authorId": 2, "_count": { "_all": 2 } },
        ])
    );

    let explained = read(
        state,
        QUERY_EXPLAIN,
        "P11Post",
        json!({ "source": by_mood("Happy"), "take": 1 }),
    )
    .await;
    let sql = explained["sql"].as_str().unwrap();
    assert!(
        sql.contains("FROM \"p11_posts_by_mood\"(\"wanted\" => $1::\"p11_mood\") AS \"p11_posts\""),
        "{sql}"
    );
}

async fn a_single_row_function_gives_its_row_or_none(state: &EngineState) {
    let post =
        |id: i64| json!({ "name": "p11_post", "argTypes": ["bigint"], "args": { "post_id": id } });
    let found = read(
        state,
        QUERY_FIND_MANY,
        "P11Post",
        json!({ "source": post(2) }),
    )
    .await;
    assert_eq!(titles(&found), ["two"]);
    let missing = read(
        state,
        QUERY_FIND_MANY,
        "P11Post",
        json!({ "source": post(99) }),
    )
    .await;
    assert_eq!(missing["data"], json!([]), "a NULL row is no row");
    let counted = read(state, QUERY_COUNT, "P11Post", json!({ "source": post(99) })).await;
    assert_eq!(counted["count"], 0);
    let aggregate = read(
        state,
        QUERY_AGGREGATE,
        "P11Post",
        json!({ "source": post(99), "count": { "_all": true } }),
    )
    .await;
    assert_eq!(aggregate["data"][0]["_count"], json!({ "_all": 0 }));
}

async fn a_source_joins_the_transaction(state: &EngineState) {
    let started = call(state, TRANSACTION_START, json!({})).await;
    let tx = started["id"].as_str().unwrap().to_string();
    call(
        state,
        QUERY_CREATE,
        json!({
            "model": "P11Post",
            "data": { "title": "five", "mood": "Grumpy", "score": "1", "authorId": 1 },
            "transactionId": tx,
        }),
    )
    .await;
    let inside = call(
        state,
        QUERY_COUNT,
        json!({ "model": "P11Post", "args": { "source": by_mood("Grumpy") }, "transactionId": tx }),
    )
    .await;
    assert_eq!(inside["count"], 2);
    call(state, TRANSACTION_ROLLBACK, json!({ "id": tx })).await;
    let outside = read(
        state,
        QUERY_COUNT,
        "P11Post",
        json!({ "source": by_mood("Grumpy") }),
    )
    .await;
    assert_eq!(outside["count"], 1);
}

async fn sources_that_cannot_run_are_refused(state: &EngineState) {
    for (method, model, args, expected) in [
        (
            QUERY_FIND_MANY,
            "P11Post",
            json!({ "source": { "name": "p11_missing", "argTypes": [] } }),
            "The schema declares no function p11_missing() a client can call",
        ),
        (
            QUERY_FIND_MANY,
            "P11Post",
            json!({ "source": { "name": "p11_posts_by_mood", "argTypes": ["text"] } }),
            "no function p11_posts_by_mood(text)",
        ),
        (
            QUERY_FIND_MANY,
            "P11Post",
            json!({ "source": { "name": "p11_authors", "argTypes": [] } }),
            "Function 'p11_authors' does not return rows of 'P11Post'",
        ),
        (
            QUERY_COUNT,
            "P11Post",
            json!({ "source": { "name": "p11_title", "argTypes": ["text"], "args": { "prefix": "x" } } }),
            "Function 'p11_title' does not return rows of 'P11Post'",
        ),
        (
            QUERY_FIND_MANY,
            "P11Post",
            json!({ "source": { "name": "p11_posts_by_mood", "argTypes": POSTS_BY_MOOD } }),
            "Argument 'wanted' of function 'p11_posts_by_mood' has no default: pass it",
        ),
        (
            QUERY_GROUP_BY,
            "P11Post",
            json!({
                "by": ["mood"],
                "source": { "name": "p11_posts_by_mood", "argTypes": POSTS_BY_MOOD, "args": { "wanted": "Happy", "limit": 1 } },
            }),
            "Function 'p11_posts_by_mood' has no argument 'limit'",
        ),
        (
            QUERY_AGGREGATE,
            "P11Post",
            json!({
                "count": true,
                "source": { "name": "p11_posts_by_mood", "argTypes": POSTS_BY_MOOD, "args": { "wanted": "Sad" } },
            }),
            "argument 'wanted': 'Sad' is not a variant of enum P11Mood",
        ),
        (
            QUERY_FIND_MANY,
            "P11Post",
            json!({ "source": { "name": "p11_shouted", "argTypes": [], "schema": "public", "extra": 1 } }),
            "source: unknown field `extra`",
        ),
    ] {
        let (code, message) =
            call_error(state, method, json!({ "model": model, "args": args })).await;
        assert_eq!(code, ERR_INVALID_REQUEST_PARAMS, "{message}");
        assert!(message.contains(expected), "{message}");
    }
}

#[tokio::test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
async fn postgres_function_sources() {
    let url = std::env::var("NAUTILUS_TEST_POSTGRES_URL")
        .expect("set NAUTILUS_TEST_POSTGRES_URL for the PostgreSQL function source tests");
    let cleanup = || {
        vec![
            "DO $$ DECLARE r record; BEGIN FOR r IN SELECT p.oid::regprocedure AS sig \
             FROM pg_proc p WHERE p.proname LIKE 'p11\\_%' AND p.pronamespace = 'public'::regnamespace \
             LOOP EXECUTE format('DROP FUNCTION %s CASCADE', r.sig); END LOOP; END $$"
                .to_string(),
            "DROP TABLE IF EXISTS \"p11_comments\" CASCADE".to_string(),
            "DROP TABLE IF EXISTS \"p11_posts\" CASCADE".to_string(),
            "DROP TABLE IF EXISTS \"p11_authors\" CASCADE".to_string(),
            "DROP TYPE IF EXISTS \"p11_mood\" CASCADE".to_string(),
        ]
    };
    let ir = parse_ir(SCHEMA);
    let state = EngineState::new(ir.clone(), url, None).await.unwrap();
    state.execute_ddl_sql(cleanup()).await.unwrap();
    let ddl = DdlGenerator::new(DatabaseProvider::Postgres)
        .generate_create_tables(&ir)
        .unwrap();
    state.execute_ddl_sql(ddl).await.unwrap();

    seed(&state).await;
    find_many_reads_the_function_rows(&state).await;
    relations_and_projections_follow_the_function_rows(&state).await;
    a_cursor_pages_through_the_function_rows(&state).await;
    counts_and_aggregates_read_the_function_rows(&state).await;
    a_single_row_function_gives_its_row_or_none(&state).await;
    a_source_joins_the_transaction(&state).await;
    sources_that_cannot_run_are_refused(&state).await;

    state.execute_ddl_sql(cleanup()).await.unwrap();
}

#[tokio::test]
async fn other_providers_refuse_a_function_source() {
    let schema = r#"
datasource db {
  provider = "sqlite"
  url      = env("DATABASE_URL")
}

model Note {
  id Int @id
}
"#;
    let (state, _dir) = sqlite_state("function-source-e2e", schema).await;
    let (code, message) = call_error(
        &state,
        QUERY_FIND_MANY,
        json!({ "model": "Note", "args": { "source": { "name": "notes", "argTypes": [] } } }),
    )
    .await;
    assert_eq!(code, ERR_INVALID_REQUEST_PARAMS, "{message}");
    assert!(
        message.contains("A read takes its rows from a function on PostgreSQL only"),
        "{message}"
    );
}
