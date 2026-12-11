//! `createMany` on the three providers: rows that leave different fields to
//! their defaults, `skipDuplicates`, the rows read back on MySQL, and the
//! failures skipping duplicates must not hide.

mod common;

use common::{call_rpc_json, call_rpc_response, parse_ir, sqlite_state};

use nautilus_engine::EngineState;
use nautilus_migrate::{DatabaseProvider, DdlGenerator};
use nautilus_protocol::error::{
    ERR_DATABASE_EXECUTION, ERR_FOREIGN_KEY_CONSTRAINT, ERR_INVALID_REQUEST_PARAMS,
    ERR_NULL_CONSTRAINT, ERR_UNIQUE_CONSTRAINT,
};
use nautilus_protocol::{
    PROTOCOL_VERSION, QUERY_COUNT, QUERY_CREATE, QUERY_CREATE_MANY, QUERY_FIND_MANY,
    TRANSACTION_COMMIT, TRANSACTION_START,
};
use serde_json::{Value as JsonValue, json};

/// The tables of [`schema`], in an order they can be dropped in.
const TABLES: [&str; 5] = ["cm_notes", "cm_members", "cm_tags", "cm_pairs", "cm_ticks"];

fn schema(provider: &str) -> String {
    let label = if provider == "sqlite" {
        "String"
    } else {
        "VarChar(8)"
    };
    format!(
        r#"
datasource db {{
  provider = "{provider}"
  url      = env("DATABASE_URL")
}}

model Member {{
  id    Int     @id @default(autoincrement())
  email String  @unique
  nick  String?
  score Int     @default(7)
  notes Note[]

  @@map("cm_members")
}}

model Note {{
  id       Int    @id @default(autoincrement())
  memberId Int    @map("member_id")
  member   Member @relation(fields: [memberId], references: [id])
  body     String

  @@map("cm_notes")
}}

model Tag {{
  code  String @id
  label {label}

  @@map("cm_tags")
}}

model Pair {{
  a    Int
  b    Int
  note String?

  @@id([a, b])
  @@map("cm_pairs")
}}

model Tick {{
  id        Int      @id @default(autoincrement())
  createdAt DateTime @default(now()) @map("created_at")

  @@map("cm_ticks")
}}
"#
    )
}

#[derive(Clone, Copy, PartialEq)]
enum Provider {
    Sqlite,
    Postgres,
    Mysql,
}

async fn create_many(state: &EngineState, model: &str, params: JsonValue) -> JsonValue {
    let mut params = params;
    params["protocolVersion"] = json!(PROTOCOL_VERSION);
    params["model"] = json!(model);
    call_rpc_json(state, QUERY_CREATE_MANY, params).await
}

/// The code of the error a `createMany` fails with.
async fn create_many_error(state: &EngineState, model: &str, params: JsonValue) -> (i32, String) {
    let mut params = params;
    params["protocolVersion"] = json!(PROTOCOL_VERSION);
    params["model"] = json!(model);
    let error = call_rpc_response(state, QUERY_CREATE_MANY, params)
        .await
        .error
        .unwrap_or_else(|| panic!("createMany of {model} should fail"));
    (error.code, error.message)
}

async fn count(state: &EngineState, model: &str) -> u64 {
    let result = call_rpc_json(
        state,
        QUERY_COUNT,
        json!({ "protocolVersion": PROTOCOL_VERSION, "model": model }),
    )
    .await;
    result["count"]
        .as_u64()
        .unwrap_or_else(|| result.as_u64().expect("a count"))
}

/// Each row's `fields`, by column.
fn pick(result: &JsonValue, fields: &[&str]) -> Vec<Vec<JsonValue>> {
    result["data"]
        .as_array()
        .expect("returned rows")
        .iter()
        .map(|row| fields.iter().map(|field| row[*field].clone()).collect())
        .collect()
}

async fn stored(
    state: &EngineState,
    model: &str,
    order_by: &str,
    fields: &[&str],
) -> Vec<Vec<JsonValue>> {
    let result = call_rpc_json(
        state,
        QUERY_FIND_MANY,
        json!({ "protocolVersion": PROTOCOL_VERSION, "model": model,
                "args": { "orderBy": [{ order_by: "asc" }] } }),
    )
    .await;
    pick(&result, fields)
}

const MEMBER: [&str; 4] = [
    "cm_members__id",
    "cm_members__email",
    "cm_members__nick",
    "cm_members__score",
];

async fn rows_leave_different_fields_to_their_defaults(state: &EngineState) {
    let result = create_many(
        state,
        "Member",
        json!({ "data": [
            { "email": "a@x" },
            { "email": "b@x", "nick": "bee" },
            { "email": "c@x", "score": 3, "nick": null },
            { "email": "d@x", "id": null }
        ] }),
    )
    .await;
    assert_eq!(result["count"], 4);
    assert_eq!(
        pick(&result, &MEMBER),
        [
            [json!(1), json!("a@x"), json!(null), json!(7)],
            [json!(2), json!("b@x"), json!("bee"), json!(7)],
            [json!(3), json!("c@x"), json!(null), json!(3)],
            [json!(4), json!("d@x"), json!(null), json!(7)],
        ]
    );
}

async fn skip_duplicates_leaves_out_stored_and_repeated_keys(state: &EngineState) {
    let result = create_many(
        state,
        "Member",
        json!({ "skipDuplicates": true, "data": [
            { "email": "a@x" }, { "email": "e@x" }, { "email": "e@x", "nick": "again" },
            { "email": "f@x", "nick": "eff" }
        ] }),
    )
    .await;
    assert_eq!(result["count"], 2);
    let emails = pick(&result, &["cm_members__email", "cm_members__nick"]);
    assert_eq!(
        emails,
        [[json!("e@x"), json!(null)], [json!("f@x"), json!("eff")]]
    );

    let result = create_many(
        state,
        "Member",
        json!({ "skipDuplicates": true, "returnData": false,
                "data": [{ "email": "b@x" }, { "email": "g@x" }] }),
    )
    .await;
    assert_eq!(result, json!({ "count": 1 }));

    let result = create_many(
        state,
        "Member",
        json!({ "skipDuplicates": true, "data": [{ "email": "a@x" }, { "email": "b@x" }] }),
    )
    .await;
    assert_eq!(result["count"], 0);
    assert_eq!(result["data"], json!([]));

    let many: Vec<_> = (0..1100)
        .map(|i| json!({ "email": if i % 2 == 0 { "a@x".to_string() } else { format!("bulk{i}@x") } }))
        .collect();
    let result = create_many(
        state,
        "Member",
        json!({ "skipDuplicates": true, "returnData": false, "data": many }),
    )
    .await;
    assert_eq!(result, json!({ "count": 550 }));
    let again: Vec<_> = (0..1100).map(|_| json!({ "email": "a@x" })).collect();
    let result = create_many(
        state,
        "Member",
        json!({ "skipDuplicates": true, "returnData": false, "data": again }),
    )
    .await;
    assert_eq!(result, json!({ "count": 0 }));

    let (code, _) = create_many_error(
        state,
        "Member",
        json!({ "data": [{ "email": "h@x" }, { "email": "a@x" }] }),
    )
    .await;
    assert_eq!(code, ERR_UNIQUE_CONSTRAINT);
    assert_eq!(count(state, "Member").await, 7 + 550);
}

async fn rows_with_mixed_keys_come_back_in_order(state: &EngineState) {
    let result = create_many(
        state,
        "Member",
        json!({ "data": [{ "email": "m1@x" }, { "id": 900_000, "email": "m2@x" }, { "email": "m3@x" }] }),
    )
    .await;
    let rows = pick(&result, &["cm_members__id", "cm_members__email"]);
    assert_eq!(
        rows.iter().map(|row| row[1].clone()).collect::<Vec<_>>(),
        ["m1@x", "m2@x", "m3@x"]
    );
    assert_eq!(rows[1][0], 900_000);
}

async fn caller_keys_come_back_in_the_order_written(state: &EngineState) {
    let result = create_many(
        state,
        "Tag",
        json!({ "data": [
            { "code": "z", "label": "zed" }, { "code": "a", "label": "ay" }, { "code": "m", "label": "em" }
        ] }),
    )
    .await;
    assert_eq!(
        pick(&result, &["cm_tags__code"]),
        [[json!("z")], [json!("a")], [json!("m")]]
    );
    let result = create_many(
        state,
        "Tag",
        json!({ "skipDuplicates": true,
                "data": [{ "code": "a", "label": "again" }, { "code": "b", "label": "bee" }] }),
    )
    .await;
    assert_eq!(
        pick(&result, &["cm_tags__code", "cm_tags__label"]),
        [[json!("b"), json!("bee")]]
    );

    let result = create_many(
        state,
        "Pair",
        json!({ "data": [{ "a": 2, "b": 1 }, { "a": 1, "b": 2, "note": "n" }, { "a": 1, "b": 1 }] }),
    )
    .await;
    let pair = ["cm_pairs__a", "cm_pairs__b", "cm_pairs__note"];
    assert_eq!(
        pick(&result, &pair),
        [
            [json!(2), json!(1), json!(null)],
            [json!(1), json!(2), json!("n")],
            [json!(1), json!(1), json!(null)],
        ]
    );
    let result = create_many(
        state,
        "Pair",
        json!({ "skipDuplicates": true, "data": [{ "a": 1, "b": 2 }, { "a": 3, "b": 3 }] }),
    )
    .await;
    assert_eq!(pick(&result, &pair), [[json!(3), json!(3), json!(null)]]);
}

async fn many_compound_keys_come_back_in_the_order_written(state: &EngineState) {
    let keys: Vec<_> = (0..1_000).rev().map(|b| json!({"a": 9, "b": b})).collect();
    let returned = create_many(state, "Pair", json!({"data": keys})).await;
    assert_eq!(returned["count"], 1_000);
    assert_eq!(
        pick(&returned, &["cm_pairs__b"]),
        (0..1_000).rev().map(|b| vec![json!(b)]).collect::<Vec<_>>()
    );
}

async fn rows_of_defaults_only(state: &EngineState) {
    let result = create_many(state, "Tick", json!({ "data": [{}, {}, {}] })).await;
    assert_eq!(
        pick(&result, &["cm_ticks__id"]),
        [[json!(1)], [json!(2)], [json!(3)]]
    );
    assert!(result["data"][0]["cm_ticks__created_at"].is_string());
    let created = call_rpc_json(
        state,
        QUERY_CREATE,
        json!({ "protocolVersion": PROTOCOL_VERSION, "model": "Tick", "data": {} }),
    )
    .await;
    assert_eq!(created["data"][0]["cm_ticks__id"], 4);

    let skipping = json!({ "skipDuplicates": true, "returnData": false, "data": [{}, {}] });
    assert_eq!(
        create_many(state, "Tick", skipping).await,
        json!({ "count": 2 })
    );
}

async fn skipping_duplicates_hides_no_other_failure(state: &EngineState, provider: Provider) {
    let before = stored(state, "Tag", "code", &["cm_tags__code"]).await;
    if provider != Provider::Sqlite {
        let (code, message) = create_many_error(
            state,
            "Tag",
            json!({ "skipDuplicates": true,
                    "data": [{ "code": "c", "label": "cee" }, { "code": "d", "label": "far too long" }] }),
        )
        .await;
        assert_eq!(code, ERR_DATABASE_EXECUTION, "{message}");
    }
    let (code, message) = create_many_error(
        state,
        "Tag",
        json!({ "skipDuplicates": true, "returnData": false,
                "data": [{ "code": "e", "label": "ee" }, { "code": "f" }] }),
    )
    .await;
    assert_eq!(code, ERR_NULL_CONSTRAINT, "{message}");
    assert_eq!(
        stored(state, "Tag", "code", &["cm_tags__code"]).await,
        before
    );

    let (code, message) = create_many_error(
        state,
        "Note",
        json!({ "skipDuplicates": true,
                "data": [{ "memberId": 1, "body": "ok" }, { "memberId": 999_999, "body": "orphan" }] }),
    )
    .await;
    assert_eq!(code, ERR_FOREIGN_KEY_CONSTRAINT, "{message}");
    assert_eq!(count(state, "Note").await, 0);
}

/// A failed createMany rolls back its own rows while a concurrent write in
/// the same transaction still commits.
async fn a_failure_inside_a_callers_transaction_leaves_nothing(
    state: &EngineState,
    provider: Provider,
) {
    let start = call_rpc_json(
        state,
        TRANSACTION_START,
        json!({ "protocolVersion": PROTOCOL_VERSION }),
    )
    .await;
    let tx = start["id"].as_str().expect("a transaction id").to_string();
    let in_tx = |data: JsonValue, skip: bool| json!({ "transactionId": tx, "skipDuplicates": skip, "data": data });
    create_many(
        state,
        "Tag",
        in_tx(json!([{ "code": "t1", "label": "kept" }]), false),
    )
    .await;
    let failing = if provider == Provider::Mysql {
        in_tx(
            json!([{ "code": "t2", "label": "lost" }, { "code": "t3", "label": "far too long" }]),
            true,
        )
    } else {
        // Two statements on SQLite, which writes the rows that leave
        // `label` out on their own: the first is undone when the second fails.
        in_tx(
            json!([{ "code": "t2", "label": "lost" }, { "code": "t3" }]),
            false,
        )
    };
    let succeeds = in_tx(json!([{ "code": "t4", "label": "kept" }]), false);
    tokio::join!(
        create_many_error(state, "Tag", failing),
        create_many(state, "Tag", succeeds),
    );
    call_rpc_json(
        state,
        TRANSACTION_COMMIT,
        json!({ "protocolVersion": PROTOCOL_VERSION, "id": tx }),
    )
    .await;
    let codes: Vec<_> = stored(state, "Tag", "code", &["cm_tags__code"])
        .await
        .into_iter()
        .map(|row| row[0].clone())
        .filter(|code| code.as_str().is_some_and(|code| code.starts_with('t')))
        .collect();
    assert_eq!(codes, ["t1", "t4"]);
}

/// More rows than one statement can bind, in two runs that write different
/// fields: several statements on every backend, one count.
async fn rows_beyond_the_bind_limit_count_once(state: &EngineState) {
    let rows: Vec<_> = (0..70_000)
        .map(|i| {
            if i < 35_000 {
                json!({ "email": format!("big{i}@x") })
            } else {
                json!({ "email": format!("big{i}@x"), "nick": "n" })
            }
        })
        .collect();
    let result = create_many(
        state,
        "Member",
        json!({ "returnData": false, "data": rows }),
    )
    .await;
    assert_eq!(result, json!({ "count": 70_000 }));
}

async fn rows_that_write_a_relation_are_refused(state: &EngineState) {
    let (code, message) = create_many_error(
        state,
        "Member",
        json!({ "data": [{ "email": "r@x", "notes": { "create": [{ "body": "x" }] } }] }),
    )
    .await;
    assert_eq!(code, ERR_INVALID_REQUEST_PARAMS);
    assert!(message.contains("writes relation 'notes'"), "{message}");

    let response = call_rpc_response(
        state,
        QUERY_CREATE,
        json!({ "protocolVersion": PROTOCOL_VERSION, "model": "Member", "data": {
            "email": "s@x", "notes": { "createMany": { "data": [{ "body": "x" }], "skipDuplicates": true } }
        } }),
    )
    .await;
    let error = response.error.expect("a nested skipDuplicates is refused");
    assert!(
        error.message.contains("takes only 'data'"),
        "{}",
        error.message
    );
}

async fn run(state: &EngineState, provider: Provider) {
    rows_leave_different_fields_to_their_defaults(state).await;
    skip_duplicates_leaves_out_stored_and_repeated_keys(state).await;
    rows_with_mixed_keys_come_back_in_order(state).await;
    caller_keys_come_back_in_the_order_written(state).await;
    if provider == Provider::Mysql {
        many_compound_keys_come_back_in_the_order_written(state).await;
    }
    rows_of_defaults_only(state).await;
    skipping_duplicates_hides_no_other_failure(state, provider).await;
    a_failure_inside_a_callers_transaction_leaves_nothing(state, provider).await;
    rows_beyond_the_bind_limit_count_once(state).await;
    rows_that_write_a_relation_are_refused(state).await;
}

#[tokio::test]
async fn sqlite_create_many() {
    let (state, _dir) = sqlite_state("create-many-e2e", &schema("sqlite")).await;
    run(&state, Provider::Sqlite).await;
}

#[tokio::test]
async fn sqlite_skip_duplicates_on_defaults_only_skips_only_unique_errors() {
    let (state, _dir) = sqlite_state("create-many-sqlite-defaults", &schema("sqlite")).await;
    state
        .execute_ddl_sql(vec![
            "DROP TABLE cm_ticks".into(),
            "CREATE TABLE cm_ticks (
                id INTEGER PRIMARY KEY,
                created_at TEXT NOT NULL UNIQUE ON CONFLICT REPLACE
                    DEFAULT '2026-01-02 00:00:00'
            )"
            .into(),
        ])
        .await
        .unwrap();

    let result = create_many(
        &state,
        "Tick",
        json!({ "skipDuplicates": true, "data": [{}, {}] }),
    )
    .await;
    assert_eq!(pick(&result, &["cm_ticks__id"]), [[json!(1)]]);
    let result = create_many(
        &state,
        "Tick",
        json!({
            "skipDuplicates": true, "returnData": false, "data": [{}, {}]
        }),
    )
    .await;
    assert_eq!(result, json!({ "count": 0 }));
    assert_eq!(
        stored(&state, "Tick", "id", &["cm_ticks__id"]).await,
        [[json!(1)]]
    );

    let (code, _) = create_many_error(
        &state,
        "Tag",
        json!({
            "skipDuplicates": true, "data": [{ "code": "a", "label": "first" }, {}]
        }),
    )
    .await;
    assert_eq!(code, ERR_NULL_CONSTRAINT);
    assert_eq!(count(&state, "Tag").await, 0);
}

/// Create fresh tables on a server database, run the tests, and leave nothing behind.
async fn on_server(provider: DatabaseProvider, schema_provider: &str, url: String, tag: Provider) {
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
    run(&state, tag).await;
    state.execute_ddl_sql(drop_all()).await.unwrap();
}

#[tokio::test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
async fn postgres_create_many() {
    let url = std::env::var("NAUTILUS_TEST_POSTGRES_URL")
        .expect("set NAUTILUS_TEST_POSTGRES_URL for the PostgreSQL createMany tests");
    on_server(
        DatabaseProvider::Postgres,
        "postgresql",
        url,
        Provider::Postgres,
    )
    .await;
}

#[tokio::test]
#[ignore = "requires MySQL; set NAUTILUS_TEST_MYSQL_URL"]
async fn mysql_create_many() {
    let url = std::env::var("NAUTILUS_TEST_MYSQL_URL")
        .expect("set NAUTILUS_TEST_MYSQL_URL for the MySQL createMany tests");
    on_server(DatabaseProvider::Mysql, "mysql", url, Provider::Mysql).await;
}

#[tokio::test]
#[ignore = "requires MySQL; set NAUTILUS_TEST_MYSQL_URL"]
async fn mysql_create_without_a_required_field_reports_a_null_constraint() {
    let url = std::env::var("NAUTILUS_TEST_MYSQL_URL")
        .expect("set NAUTILUS_TEST_MYSQL_URL for the MySQL create tests");
    let ir = parse_ir(
        r#"
datasource db { provider = "mysql" url = env("DATABASE_URL") }
model Item {
  id     Int        @id
  labels String[]!  @store(json)

  @@map("cm_required_list")
}
"#,
    );
    let state = EngineState::new(ir.clone(), url, None).await.unwrap();
    let drop_table = "DROP TABLE IF EXISTS `cm_required_list`".to_owned();
    state
        .execute_ddl_sql(vec![drop_table.clone()])
        .await
        .unwrap();
    let ddl = DdlGenerator::new(DatabaseProvider::Mysql)
        .generate_create_tables(&ir)
        .unwrap();
    state.execute_ddl_sql(ddl).await.unwrap();

    let response = call_rpc_response(
        &state,
        QUERY_CREATE,
        json!({ "protocolVersion": PROTOCOL_VERSION, "model": "Item", "data": { "id": 1 } }),
    )
    .await;
    let rows = count(&state, "Item").await;
    state.execute_ddl_sql(vec![drop_table]).await.unwrap();

    let error = response.error.expect("the required list is missing");
    assert_eq!(error.code, ERR_NULL_CONSTRAINT, "{error:?}");
    assert_eq!(rows, 0);
}
