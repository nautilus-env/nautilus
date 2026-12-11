//! `callFunction` and `callProcedure` on PostgreSQL: arguments by name with
//! their defaults, every kind of result, overloads, transactions and the
//! requests refused.

mod common;

use common::{call_rpc_json, call_rpc_response, parse_ir, sqlite_state};

use nautilus_engine::EngineState;
use nautilus_migrate::{DatabaseProvider, DdlGenerator};
use nautilus_protocol::error::{ERR_DATABASE_EXECUTION, ERR_INVALID_REQUEST_PARAMS};
use nautilus_protocol::{
    PROTOCOL_VERSION, QUERY_CALL_FUNCTION, QUERY_CALL_PROCEDURE, QUERY_COUNT, TRANSACTION_ROLLBACK,
    TRANSACTION_START,
};
use serde_json::{Value as JsonValue, json};

const SCHEMA: &str = r#"
datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
}

enum P10Mood {
  Happy
  Grumpy @map("grumpy-ish")
  @@map("p10_mood")
}

type P10Address {
  street String
  zip    Int?
  @@map("p10_address")
}

model P10Post {
  id        BigInt         @id @default(autoincrement())
  title     String
  mood      P10Mood
  score     Decimal(10, 2)
  createdAt DateTime       @map("created_at")
  tags      String[]
  secret    String?        @omit
  @@map("p10_posts")
}

#[language(sql)]
#[volatility(Stable)]
function p10_posts_by_mood(wanted P10Mood, max_rows Int = 10) P10Post[] {
  """
  SELECT * FROM p10_posts WHERE mood = wanted ORDER BY id LIMIT max_rows
  """
}

#[language(sql)]
function p10_post(post_id BigInt) P10Post {
  "SELECT * FROM p10_posts WHERE id = post_id"
}

#[language(sql)]
function p10_title(prefix String = "untitled") String {
  "SELECT prefix || '!'"
}

#[language(sql)]
function p10_mood_of(post_id BigInt) P10Mood {
  "SELECT mood FROM p10_posts WHERE id = post_id"
}

#[language(sql)]
function p10_moods() P10Mood[] {
  "SELECT array_agg(mood ORDER BY id) FROM p10_posts"
}

#[language(sql)]
function p10_total(extra Decimal(10, 2) = 0) Decimal(10, 2) {
  "SELECT coalesce(sum(score), 0) + extra FROM p10_posts"
}

#[language(sql)]
function p10_later(at DateTime, days Int) DateTime {
  "SELECT at + make_interval(days => days)"
}

#[language(sql)]
function p10_address(street String) P10Address {
  "SELECT ROW(street, 12345)::p10_address"
}

#[language(sql)]
function p10_street(a P10Address) String {
  "SELECT (a).street || '/' || coalesce((a).zip::text, '-')"
}

#[language(sql)]
function p10_count(items String[], moods P10Mood[] = dbgenerated("'{}'")) Int {
  "SELECT coalesce(array_length(items, 1), 0) * 10 + coalesce(array_length(moods, 1), 0)"
}

#[language(sql)]
function p10_find(x Int) String {
  "SELECT 'int ' || x"
}

#[language(sql)]
function p10_find(x String) String {
  "SELECT 'text ' || x"
}

#[language(sql)]
function p10_words(body String) "tsvector" {
  "SELECT to_tsvector('simple', body)"
}

#[language(sql)]
function p10_nothing() {
  "SELECT 1"
}

#[language(plpgsql)]
function p10_touch() Trigger {
  "BEGIN RETURN NEW; END;"
}

#[language(plpgsql)]
procedure p10_add(new_title String, m P10Mood = dbgenerated("'Happy'")) {
  """
  BEGIN
    INSERT INTO p10_posts (title, mood, score, created_at, tags)
    VALUES (new_title, m, 1, '2026-01-01', '{}');
  END;
  """
}

#[language(plpgsql)]
procedure p10_add_and_commit(new_title String) {
  """
  BEGIN
    INSERT INTO p10_posts (title, mood, score, created_at, tags)
    VALUES (new_title, 'Happy', 1, '2026-01-01', '{}');
    COMMIT;
  END;
  """
}
"#;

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

async fn function(
    state: &EngineState,
    name: &str,
    arg_types: &[&str],
    args: JsonValue,
) -> JsonValue {
    call(
        state,
        QUERY_CALL_FUNCTION,
        json!({ "name": name, "argTypes": arg_types, "args": args }),
    )
    .await["data"]
        .clone()
}

async fn value(state: &EngineState, name: &str, arg_types: &[&str], args: JsonValue) -> JsonValue {
    let data = function(state, name, arg_types, args).await;
    assert_eq!(data.as_array().map(Vec::len), Some(1), "{data}");
    data[0]["value"].clone()
}

async fn post_count(state: &EngineState, tx: Option<&str>) -> i64 {
    let mut params = json!({ "protocolVersion": PROTOCOL_VERSION, "model": "P10Post" });
    if let Some(tx) = tx {
        params["transactionId"] = json!(tx);
    }
    call_rpc_json(state, QUERY_COUNT, params).await["count"]
        .as_i64()
        .unwrap()
}

async fn seed(state: &EngineState) {
    for (title, mood) in [("one", "Happy"), ("two", "Grumpy"), ("three", "Happy")] {
        call(
            state,
            QUERY_CALL_PROCEDURE,
            json!({
                "name": "p10_add",
                "argTypes": ["text", "\"p10_mood\""],
                "args": { "new_title": title, "m": mood },
            }),
        )
        .await;
    }
}

async fn rows_come_back_as_find_many_rows(state: &EngineState) {
    let rows = function(
        state,
        "p10_posts_by_mood",
        &["\"p10_mood\"", "integer"],
        json!({ "wanted": "Happy" }),
    )
    .await;
    let titles: Vec<&str> = rows
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["p10_posts__title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, ["one", "three"]);
    let first = &rows[0];
    assert_eq!(first["p10_posts__mood"], "Happy");
    assert_eq!(first["p10_posts__score"], "1.00");
    assert_eq!(first["p10_posts__created_at"], "2026-01-01T00:00:00Z");
    assert_eq!(first["p10_posts__tags"], json!([]));
    assert!(first.get("p10_posts__secret").is_none(), "{first}");

    let limited = function(
        state,
        "p10_posts_by_mood",
        &["\"p10_mood\"", "integer"],
        json!({ "wanted": "Grumpy", "max_rows": 0 }),
    )
    .await;
    assert_eq!(limited, json!([]));

    let one = function(state, "p10_post", &["bigint"], json!({ "post_id": 2 })).await;
    assert_eq!(one[0]["p10_posts__mood"], "Grumpy");
    let none = function(state, "p10_post", &["bigint"], json!({ "post_id": 99 })).await;
    assert_eq!(none, json!([]), "a NULL row is no row");
}

async fn scalars_come_back_typed(state: &EngineState) {
    assert_eq!(
        value(state, "p10_title", &["text"], json!({})).await,
        "untitled!"
    );
    assert_eq!(
        value(state, "p10_title", &["text"], json!({ "prefix": "hi" })).await,
        "hi!"
    );
    assert_eq!(
        value(state, "p10_title", &["text"], json!({ "prefix": null })).await,
        JsonValue::Null
    );
    assert_eq!(
        value(state, "p10_mood_of", &["bigint"], json!({ "post_id": 2 })).await,
        "Grumpy"
    );
    assert_eq!(
        value(state, "p10_mood_of", &["bigint"], json!({ "post_id": 99 })).await,
        JsonValue::Null
    );
    assert_eq!(
        value(state, "p10_moods", &[], json!({})).await,
        json!(["Happy", "Grumpy", "Happy"])
    );
    assert_eq!(
        value(state, "p10_total", &["numeric"], json!({ "extra": "0.5" })).await,
        "3.50"
    );
    assert_eq!(
        value(
            state,
            "p10_later",
            &["timestamp without time zone", "integer"],
            json!({ "at": "2026-01-30T10:00:00", "days": 3 }),
        )
        .await,
        "2026-02-02T10:00:00Z"
    );
    assert_eq!(
        value(state, "p10_address", &["text"], json!({ "street": "Main" })).await,
        json!({ "street": "Main", "zip": 12345 })
    );
    assert_eq!(
        value(
            state,
            "p10_street",
            &["\"p10_address\""],
            json!({ "a": { "street": "Elm" } }),
        )
        .await,
        "Elm/-"
    );
    assert_eq!(
        value(
            state,
            "p10_count",
            &["text[]", "\"p10_mood\"[]"],
            json!({ "items": ["a", "b"], "moods": ["Grumpy", null] }),
        )
        .await,
        22
    );
    assert_eq!(
        value(state, "p10_words", &["text"], json!({ "body": "a cat" })).await,
        "'a':1 'cat':2"
    );
    assert_eq!(
        function(state, "p10_nothing", &[], json!({})).await,
        json!([])
    );
}

async fn arg_types_pick_the_overload(state: &EngineState) {
    assert_eq!(
        value(state, "p10_find", &["integer"], json!({ "x": 7 })).await,
        "int 7"
    );
    assert_eq!(
        value(state, "p10_find", &["text"], json!({ "x": "7" })).await,
        "text 7"
    );
    assert_eq!(
        value(state, "p10_find", &["integer"], json!({ "x": null })).await,
        JsonValue::Null
    );
}

async fn calls_join_transactions(state: &EngineState) {
    let before = post_count(state, None).await;
    let started = call(state, TRANSACTION_START, json!({})).await;
    let tx = started["id"].as_str().unwrap().to_string();
    call(
        state,
        QUERY_CALL_PROCEDURE,
        json!({
            "name": "p10_add",
            "argTypes": ["text", "\"p10_mood\""],
            "args": { "new_title": "in tx" },
            "transactionId": tx,
        }),
    )
    .await;
    assert_eq!(post_count(state, Some(&tx)).await, before + 1);
    let (code, message) = call_error(
        state,
        QUERY_CALL_PROCEDURE,
        json!({
            "name": "p10_add_and_commit",
            "argTypes": ["text"],
            "args": { "new_title": "x" },
            "transactionId": tx,
        }),
    )
    .await;
    assert_eq!(code, ERR_DATABASE_EXECUTION, "{message}");
    assert!(
        message.contains("invalid transaction termination"),
        "{message}"
    );
    call(state, TRANSACTION_ROLLBACK, json!({ "id": tx })).await;
    assert_eq!(post_count(state, None).await, before);

    call(
        state,
        QUERY_CALL_PROCEDURE,
        json!({ "name": "p10_add_and_commit", "argTypes": ["text"], "args": { "new_title": "c" } }),
    )
    .await;
    assert_eq!(post_count(state, None).await, before + 1);
}

async fn requests_that_cannot_run_are_refused(state: &EngineState) {
    for (method, params, expected) in [
        (
            QUERY_CALL_FUNCTION,
            json!({ "name": "p10_missing", "argTypes": [] }),
            "The schema declares no function p10_missing() a client can call",
        ),
        (
            QUERY_CALL_FUNCTION,
            json!({ "name": "p10_find", "argTypes": ["bigint"], "args": { "x": 1 } }),
            "no function p10_find(bigint)",
        ),
        (
            QUERY_CALL_PROCEDURE,
            json!({ "name": "p10_title", "argTypes": ["text"] }),
            "no procedure p10_title(text)",
        ),
        (
            QUERY_CALL_FUNCTION,
            json!({ "name": "p10_touch", "argTypes": [] }),
            "no function p10_touch()",
        ),
        (
            QUERY_CALL_FUNCTION,
            json!({ "name": "p10_title", "argTypes": ["text"], "args": { "title": "x" } }),
            "Function 'p10_title' has no argument 'title'",
        ),
        (
            QUERY_CALL_FUNCTION,
            json!({ "name": "p10_post", "argTypes": ["bigint"], "args": {} }),
            "Argument 'post_id' of function 'p10_post' has no default: pass it",
        ),
        (
            QUERY_CALL_FUNCTION,
            json!({
                "name": "p10_posts_by_mood",
                "argTypes": ["\"p10_mood\"", "integer"],
                "args": { "wanted": "grumpy-ish" },
            }),
            "argument 'wanted': 'grumpy-ish' is not a variant of enum P10Mood",
        ),
        (
            QUERY_CALL_FUNCTION,
            json!({
                "name": "p10_count",
                "argTypes": ["text[]", "\"p10_mood\"[]"],
                "args": { "items": "a" },
            }),
            "argument 'items': \"a\" is not a list",
        ),
    ] {
        let (code, message) = call_error(state, method, params).await;
        assert_eq!(code, ERR_INVALID_REQUEST_PARAMS, "{message}");
        assert!(message.contains(expected), "{message}");
    }
}

#[tokio::test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
async fn postgres_routines() {
    let url = std::env::var("NAUTILUS_TEST_POSTGRES_URL")
        .expect("set NAUTILUS_TEST_POSTGRES_URL for the PostgreSQL routine tests");
    let cleanup = || {
        vec![
            "DO $$ DECLARE r record; BEGIN FOR r IN SELECT p.oid::regprocedure AS sig, p.prokind \
             FROM pg_proc p WHERE p.proname LIKE 'p10\\_%' AND p.pronamespace = 'public'::regnamespace \
             LOOP EXECUTE format('DROP %s %s CASCADE', CASE r.prokind WHEN 'p' THEN 'PROCEDURE' \
             ELSE 'FUNCTION' END, r.sig); END LOOP; END $$"
                .to_string(),
            "DROP TABLE IF EXISTS \"p10_posts\" CASCADE".to_string(),
            "DROP TYPE IF EXISTS \"p10_address\" CASCADE".to_string(),
            "DROP TYPE IF EXISTS \"p10_mood\" CASCADE".to_string(),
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
    rows_come_back_as_find_many_rows(&state).await;
    scalars_come_back_typed(&state).await;
    arg_types_pick_the_overload(&state).await;
    calls_join_transactions(&state).await;
    requests_that_cannot_run_are_refused(&state).await;

    state.execute_ddl_sql(cleanup()).await.unwrap();
}

#[tokio::test]
async fn other_providers_refuse_routine_calls() {
    let schema = r#"
datasource db {
  provider = "sqlite"
  url      = env("DATABASE_URL")
}

model Note {
  id Int @id
}
"#;
    let (state, _dir) = sqlite_state("routine-e2e", schema).await;
    let (code, message) = call_error(
        &state,
        QUERY_CALL_FUNCTION,
        json!({ "name": "anything", "argTypes": [] }),
    )
    .await;
    assert_eq!(code, ERR_INVALID_REQUEST_PARAMS, "{message}");
    assert!(
        message.contains("Functions and procedures are PostgreSQL only"),
        "{message}"
    );
}
