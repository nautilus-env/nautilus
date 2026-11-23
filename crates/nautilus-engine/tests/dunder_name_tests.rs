//! Tables and columns whose names contain `__`, the separator of the
//! `table__column` aliases rows come back under.

mod common;

use common::{call_rpc_json, call_rpc_response, parse_ir, sqlite_state};
use std::collections::HashMap;

use nautilus_core::{Column, ColumnRef, FindManyArgs, IncludeRelation, OrderBy};
use nautilus_engine::{EngineState, handlers};
use nautilus_migrate::{DatabaseProvider, DdlGenerator};
use nautilus_protocol::{
    PROTOCOL_VERSION, QUERY_COUNT, QUERY_CREATE, QUERY_DELETE_MANY, QUERY_EXPLAIN, QUERY_FIND_MANY,
    QUERY_FIND_UNIQUE, QUERY_GROUP_BY, QUERY_UPDATE,
};
use serde_json::{Value as JsonValue, json};

/// The tables of [`schema`], in an order they can be dropped in.
const TABLES: [&str; 4] = ["_AccountToTag", "app__notes", "app__accounts", "app__tags"];

fn schema(provider: &str) -> String {
    format!(
        r#"
datasource db {{
  provider = "{provider}"
  url      = env("DATABASE_URL")
}}

model Account {{
  id       Int    @id @default(autoincrement())
  email    String @unique
  homeCity String @map("home__city")
  notes    Note[]
  tags     Tag[]

  @@map("app__accounts")
}}

model Note {{
  id        Int     @id @default(autoincrement())
  body      String  @map("note__body")
  accountId Int     @map("account__id")
  account   Account @relation(fields: [accountId], references: [id])

  @@map("app__notes")
}}

model Tag {{
  id       Int       @id @default(autoincrement())
  label    String    @unique
  accounts Account[]

  @@map("app__tags")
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

async fn call_with(state: &EngineState, method: &str, model: &str, params: JsonValue) -> JsonValue {
    let mut body = json!({ "protocolVersion": PROTOCOL_VERSION, "model": model });
    let body_fields = body.as_object_mut().unwrap();
    for (key, value) in params.as_object().unwrap() {
        body_fields.insert(key.clone(), value.clone());
    }
    call_rpc_json(state, method, body).await
}

async fn seed(state: &EngineState) {
    for (email, city, notes, tags) in [
        ("ann@x.it", "Turin", vec!["b-ann", "a-ann"], vec!["rust"]),
        ("bob@x.it", "Milan", vec!["c-bob"], vec!["rust", "sql"]),
        ("cy@x.it", "Turin", vec![], vec![]),
    ] {
        let tags: Vec<JsonValue> = tags
            .iter()
            .map(|label| json!({ "where": { "label": label }, "create": { "label": label } }))
            .collect();
        let notes: Vec<JsonValue> = notes.iter().map(|body| json!({ "body": body })).collect();
        call_rpc_json(
            state,
            QUERY_CREATE,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "model": "Account",
                "data": {
                    "email": email,
                    "homeCity": city,
                    "notes": { "create": notes },
                    "tags": { "connectOrCreate": tags }
                }
            }),
        )
        .await;
    }
}

fn rows(result: &JsonValue) -> &Vec<JsonValue> {
    result["data"].as_array().expect("data should be an array")
}

fn column<'a>(rows: &'a [JsonValue], key: &str) -> Vec<&'a JsonValue> {
    rows.iter().map(|row| &row[key]).collect()
}

async fn filters_orderings_and_includes(state: &EngineState) {
    let result = call(
        state,
        QUERY_FIND_MANY,
        "Account",
        json!({
            "where": { "homeCity": "Turin" },
            "orderBy": [{ "email": "desc" }],
            "include": {
                "notes": { "where": { "body": { "contains": "ann" } }, "orderBy": [{ "body": "asc" }] },
                "tags": true
            }
        }),
    )
    .await;
    let accounts = rows(&result);
    assert_eq!(
        column(accounts, "app__accounts__email"),
        [&json!("cy@x.it"), &json!("ann@x.it")]
    );
    assert_eq!(accounts[0]["app__accounts__home__city"], json!("Turin"));
    let notes = accounts[1]["notes_json"].as_array().unwrap();
    assert_eq!(column(notes, "body"), [&json!("a-ann"), &json!("b-ann")]);
    assert_eq!(accounts[1]["tags_json"][0]["label"], json!("rust"));
    assert_eq!(accounts[0]["notes_json"], json!([]));

    let with_sql_tag = call(
        state,
        QUERY_FIND_MANY,
        "Account",
        json!({ "where": { "tags": { "some": { "label": "sql" } } } }),
    )
    .await;
    assert_eq!(
        column(rows(&with_sql_tag), "app__accounts__email"),
        [&json!("bob@x.it")]
    );

    let with_bob_note = call(
        state,
        QUERY_FIND_MANY,
        "Account",
        json!({ "where": { "notes": { "some": { "body": "c-bob" } } }, "orderBy": [{ "homeCity": "asc" }] }),
    )
    .await;
    assert_eq!(
        column(rows(&with_bob_note), "app__accounts__home__city"),
        [&json!("Milan")]
    );

    let first_note_each = call(
        state,
        QUERY_FIND_MANY,
        "Account",
        json!({
            "orderBy": [{ "id": "asc" }],
            "include": { "notes": { "orderBy": [{ "body": "asc" }], "take": 1 } }
        }),
    )
    .await;
    let firsts: Vec<_> = rows(&first_note_each)
        .iter()
        .map(|account| account["notes_json"].as_array().unwrap().len())
        .collect();
    assert_eq!(firsts, [1, 1, 0]);
    assert_eq!(
        rows(&first_note_each)[0]["notes_json"][0]["body"],
        json!("a-ann")
    );

    let notes = call(
        state,
        QUERY_FIND_MANY,
        "Note",
        json!({ "where": { "accountId": 2 }, "include": { "account": true } }),
    )
    .await;
    let notes = rows(&notes);
    assert_eq!(column(notes, "app__notes__note__body"), [&json!("c-bob")]);
    assert_eq!(notes[0]["app__notes__account__id"], json!(2));
    assert_eq!(notes[0]["account_json"]["homeCity"], json!("Milan"));
}

async fn pagination_aggregation_and_writes(state: &EngineState) {
    let page = call(
        state,
        QUERY_FIND_MANY,
        "Account",
        json!({ "cursor": { "id": 2 }, "take": 2, "orderBy": [{ "id": "asc" }] }),
    )
    .await;
    assert_eq!(
        column(rows(&page), "app__accounts__id"),
        [&json!(2), &json!(3)]
    );

    let cities = call(
        state,
        QUERY_FIND_MANY,
        "Account",
        json!({ "distinct": ["homeCity"], "select": { "homeCity": true } }),
    )
    .await;
    let mut seen: Vec<_> = column(rows(&cities), "app__accounts__home__city")
        .into_iter()
        .cloned()
        .collect();
    seen.sort_by_key(|city| city.to_string());
    assert_eq!(seen, [json!("Milan"), json!("Turin")]);

    let groups = call(
        state,
        QUERY_GROUP_BY,
        "Account",
        json!({ "by": ["homeCity"], "count": { "_all": true }, "orderBy": [{ "homeCity": "asc" }] }),
    )
    .await;
    assert_eq!(
        groups,
        json!({ "data": [
            { "homeCity": "Milan", "_count": { "_all": 1 } },
            { "homeCity": "Turin", "_count": { "_all": 2 } }
        ] })
    );

    let unique = call_with(
        state,
        QUERY_FIND_UNIQUE,
        "Account",
        json!({ "filter": { "email": "bob@x.it" } }),
    )
    .await;
    assert_eq!(
        rows(&unique)[0]["app__accounts__home__city"],
        json!("Milan")
    );

    let updated = call_with(
        state,
        QUERY_UPDATE,
        "Account",
        json!({ "filter": { "email": "bob@x.it" }, "data": { "homeCity": "Rome" } }),
    )
    .await;
    assert_eq!(
        rows(&updated)[0]["app__accounts__home__city"],
        json!("Rome")
    );

    let deleted = call_with(
        state,
        QUERY_DELETE_MANY,
        "Note",
        json!({ "filter": { "body": { "startsWith": "b-" } } }),
    )
    .await;
    assert_eq!(deleted["count"], json!(1));

    let remaining = call(
        state,
        QUERY_COUNT,
        "Note",
        json!({ "where": { "body": { "endsWith": "-ann" } } }),
    )
    .await;
    assert_eq!(remaining, json!({ "count": 1 }));

    let explain = call_rpc_response(
        state,
        QUERY_EXPLAIN,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "Account",
            "args": { "where": { "homeCity": "Turin" }, "orderBy": [{ "email": "asc" }] }
        }),
    )
    .await;
    assert!(explain.error.is_none(), "{:?}", explain.error);
}

async fn typed_path(state: &EngineState) {
    let accounts = handlers::handle_find_many_typed(
        state,
        "Account",
        &FindManyArgs {
            where_: Some(Column::<String>::new("app__accounts", "home__city").eq("Turin")),
            order_by: vec![Column::<String>::new("app__accounts", "email").asc()],
            include: HashMap::from([(
                "notes".to_string(),
                IncludeRelation::plain().with_order_by(OrderBy::desc(ColumnRef::new("body"))),
            )]),
            ..Default::default()
        },
        None,
    )
    .await
    .expect("typed findMany should succeed");

    let emails: Vec<_> = accounts
        .iter()
        .map(|row| row.get("app__accounts__email").unwrap().to_json_plain())
        .collect();
    assert_eq!(emails, [json!("ann@x.it"), json!("cy@x.it")]);
    let notes = accounts[0].get("notes_json").unwrap().to_json_plain();
    let bodies: Vec<_> = notes
        .as_array()
        .unwrap()
        .iter()
        .map(|note| note["body"].clone())
        .collect();
    assert_eq!(bodies, [json!("b-ann"), json!("a-ann")]);
}

#[derive(Clone, Copy)]
enum Scenario {
    Reads,
    Writes,
    Typed,
}

const SCENARIOS: [Scenario; 3] = [Scenario::Reads, Scenario::Writes, Scenario::Typed];

async fn run(state: &EngineState, scenario: Scenario) {
    seed(state).await;
    match scenario {
        Scenario::Reads => filters_orderings_and_includes(state).await,
        Scenario::Writes => pagination_aggregation_and_writes(state).await,
        Scenario::Typed => typed_path(state).await,
    }
}

async fn on_sqlite(scenario: Scenario) {
    let (state, _dir) = sqlite_state("dunder-names", &schema("sqlite")).await;
    run(&state, scenario).await;
}

/// Run every scenario on fresh tables of a server database, which the tests
/// share, so they run one after another and leave nothing behind.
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
    for scenario in SCENARIOS {
        state.execute_ddl_sql(drop_tables()).await.unwrap();
        let ddl = DdlGenerator::new(provider)
            .generate_create_tables(&ir)
            .unwrap();
        state.execute_ddl_sql(ddl).await.unwrap();
        run(&state, scenario).await;
    }
    state.execute_ddl_sql(drop_tables()).await.unwrap();
}

#[tokio::test]
async fn sqlite_filters_orderings_and_includes_reach_dunder_names() {
    on_sqlite(Scenario::Reads).await;
}

#[tokio::test]
async fn sqlite_pagination_aggregation_and_writes_reach_dunder_names() {
    on_sqlite(Scenario::Writes).await;
}

#[tokio::test]
async fn sqlite_the_typed_path_reaches_dunder_names() {
    on_sqlite(Scenario::Typed).await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
async fn postgres_queries_reach_dunder_names() {
    let url = std::env::var("NAUTILUS_TEST_POSTGRES_URL")
        .expect("set NAUTILUS_TEST_POSTGRES_URL for the PostgreSQL dunder-name tests");
    on_server(DatabaseProvider::Postgres, "postgresql", url).await;
}

#[tokio::test]
#[ignore = "requires MySQL; set NAUTILUS_TEST_MYSQL_URL"]
async fn mysql_queries_reach_dunder_names() {
    let url = std::env::var("NAUTILUS_TEST_MYSQL_URL")
        .expect("set NAUTILUS_TEST_MYSQL_URL for the MySQL dunder-name tests");
    on_server(DatabaseProvider::Mysql, "mysql", url).await;
}
