//! `cuid()`, `cuid(2)`, `nanoid()` and `ulid()` defaults, which the engine
//! fills in, and `dbgenerated("…")`, which the database does, on the three
//! providers: in a create, a createMany, an upsert and a nested create, and
//! read back on MySQL, which has no `RETURNING`.

mod common;

use common::{call_rpc_json, parse_ir, sqlite_state};

use nautilus_engine::EngineState;
use nautilus_migrate::{DatabaseProvider, DdlGenerator};
use nautilus_protocol::{
    PROTOCOL_VERSION, QUERY_CREATE, QUERY_CREATE_MANY, QUERY_FIND_MANY, QUERY_UPSERT,
};
use serde_json::{Value as JsonValue, json};

const TABLES: [&str; 2] = ["gd_notes", "gd_accounts"];

fn schema(provider: &str) -> String {
    format!(
        r#"
datasource db {{
  provider = "{provider}"
  url      = env("DATABASE_URL")
}}

model Account {{
  id    String  @id @default(cuid())
  email String  @unique
  ref2  String  @default(cuid(2))
  short String  @default(nanoid(10))
  stamp String? @default(ulid())
  label String  @default(dbgenerated("'draft'"))
  notes Note[]

  @@map("gd_accounts")
}}

model Note {{
  id        String  @id @default(nanoid())
  accountId String  @map("account_id")
  account   Account @relation(fields: [accountId], references: [id])
  body      String

  @@map("gd_notes")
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

fn rows(result: &JsonValue) -> &Vec<JsonValue> {
    result["data"].as_array().expect("returned rows")
}

fn text<'a>(row: &'a JsonValue, column: &str) -> &'a str {
    row[column]
        .as_str()
        .unwrap_or_else(|| panic!("{column} is not text in {row}"))
}

fn is_base36(id: &str) -> bool {
    id.bytes()
        .all(|byte| byte.is_ascii_digit() || byte.is_ascii_lowercase())
}

fn assert_generated_account(row: &JsonValue) {
    let id = text(row, "gd_accounts__id");
    assert!(
        id.len() == 25 && id.starts_with('c') && is_base36(id),
        "{id}"
    );
    let ref2 = text(row, "gd_accounts__ref2");
    assert!(
        ref2.len() == 24 && ref2.as_bytes()[0].is_ascii_lowercase() && is_base36(ref2),
        "{ref2}"
    );
    let short = text(row, "gd_accounts__short");
    assert!(
        short.len() == 10
            && short
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-'),
        "{short}"
    );
    let stamp = text(row, "gd_accounts__stamp");
    assert!(
        stamp.len() == 26
            && stamp
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte.is_ascii_uppercase()),
        "{stamp}"
    );
    assert_eq!(text(row, "gd_accounts__label"), "draft");
}

async fn a_create_fills_every_generated_default(state: &EngineState) {
    let result = call(
        state,
        QUERY_CREATE,
        "Account",
        json!({ "data": { "email": "a@x" } }),
    )
    .await;
    let created = &rows(&result)[0];
    assert_generated_account(created);

    let again = call(
        state,
        QUERY_CREATE,
        "Account",
        json!({ "data": { "email": "b@x", "id": null, "stamp": null } }),
    )
    .await;
    let again = &rows(&again)[0];
    assert_generated_account(again);
    for column in [
        "gd_accounts__id",
        "gd_accounts__ref2",
        "gd_accounts__short",
        "gd_accounts__stamp",
    ] {
        assert_ne!(created[column], again[column], "{column}");
    }
}

async fn a_value_the_caller_gives_is_kept(state: &EngineState) {
    let result = call(
        state,
        QUERY_CREATE,
        "Account",
        json!({ "data": { "email": "c@x", "id": "mine", "short": "s", "label": "kept" } }),
    )
    .await;
    let row = &rows(&result)[0];
    assert_eq!(text(row, "gd_accounts__id"), "mine");
    assert_eq!(text(row, "gd_accounts__short"), "s");
    assert_eq!(text(row, "gd_accounts__label"), "kept");

    let result = call(
        state,
        QUERY_CREATE,
        "Account",
        json!({ "data": { "email": "d@x" }, "returnData": false }),
    )
    .await;
    assert_eq!(result["count"], 1, "{result}");
}

async fn create_many_rows_each_get_their_own(state: &EngineState) {
    let result = call(
        state,
        QUERY_CREATE_MANY,
        "Account",
        json!({ "data": [
            { "email": "m1@x" },
            { "email": "m2@x", "id": "chosen" },
            { "email": "m3@x", "id": null }
        ] }),
    )
    .await;
    let created = rows(&result);
    assert_eq!(
        created
            .iter()
            .map(|row| text(row, "gd_accounts__email"))
            .collect::<Vec<_>>(),
        ["m1@x", "m2@x", "m3@x"]
    );
    assert_generated_account(&created[0]);
    assert_eq!(text(&created[1], "gd_accounts__id"), "chosen");
    assert_generated_account(&created[2]);
    assert_ne!(created[0]["gd_accounts__id"], created[2]["gd_accounts__id"]);
}

async fn an_upsert_that_creates_generates_the_key(state: &EngineState) {
    let result = call(
        state,
        QUERY_UPSERT,
        "Account",
        json!({
            "filter": { "email": "u@x" },
            "create": { "email": "u@x" },
            "update": { "label": "updated" },
        }),
    )
    .await;
    let created = &rows(&result)[0];
    assert_generated_account(created);

    let result = call(
        state,
        QUERY_UPSERT,
        "Account",
        json!({
            "filter": { "email": "u@x" },
            "create": { "email": "u@x" },
            "update": { "label": "updated" },
        }),
    )
    .await;
    let updated = &rows(&result)[0];
    assert_eq!(updated["gd_accounts__id"], created["gd_accounts__id"]);
    assert_eq!(text(updated, "gd_accounts__label"), "updated");
}

async fn nested_creates_generate_the_children_keys(state: &EngineState) {
    let result = call(
        state,
        QUERY_CREATE,
        "Account",
        json!({ "data": {
            "email": "n@x",
            "notes": { "create": [{ "body": "first" }, { "body": "second" }] }
        } }),
    )
    .await;
    let account = &rows(&result)[0];
    assert_generated_account(account);

    let notes = call(
        state,
        QUERY_FIND_MANY,
        "Note",
        json!({ "args": {
            "where": { "accountId": account["gd_accounts__id"] },
            "orderBy": [{ "body": "asc" }]
        } }),
    )
    .await;
    let notes = rows(&notes);
    assert_eq!(notes.len(), 2, "{notes:?}");
    for note in notes {
        let id = text(note, "gd_notes__id");
        assert_eq!(id.len(), 21, "{id}");
    }
    assert_ne!(notes[0]["gd_notes__id"], notes[1]["gd_notes__id"]);
}

async fn run(state: &EngineState) {
    a_create_fills_every_generated_default(state).await;
    a_value_the_caller_gives_is_kept(state).await;
    create_many_rows_each_get_their_own(state).await;
    an_upsert_that_creates_generates_the_key(state).await;
    nested_creates_generate_the_children_keys(state).await;
}

#[tokio::test]
async fn sqlite_generated_defaults() {
    let (state, _dir) = sqlite_state("generated-defaults", &schema("sqlite")).await;
    run(&state).await;
}

async fn on_server(provider: DatabaseProvider, schema_provider: &str, url: String) {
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
    run(&state).await;
    state.execute_ddl_sql(drop_all()).await.unwrap();
}

#[tokio::test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
async fn postgres_generated_defaults() {
    let url = std::env::var("NAUTILUS_TEST_POSTGRES_URL")
        .expect("set NAUTILUS_TEST_POSTGRES_URL for the PostgreSQL generated-default tests");
    on_server(DatabaseProvider::Postgres, "postgresql", url).await;
}

#[tokio::test]
#[ignore = "requires MySQL; set NAUTILUS_TEST_MYSQL_URL"]
async fn mysql_generated_defaults() {
    let url = std::env::var("NAUTILUS_TEST_MYSQL_URL")
        .expect("set NAUTILUS_TEST_MYSQL_URL for the MySQL generated-default tests");
    on_server(DatabaseProvider::Mysql, "mysql", url).await;
}
