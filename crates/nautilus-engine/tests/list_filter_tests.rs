//! The list filters `has`, `hasEvery`, `hasSome` and `isEmpty`, and the `push`
//! update, on native PostgreSQL arrays and on the JSON arrays of SQLite and
//! MySQL: alone, negated, combined, in a relation filter, an include, a count
//! and a mutation.
//!
//! A list never written is NULL in the database and reads back empty, so the
//! filters treat it as empty; the negation of `has` holds for it. On
//! PostgreSQL a `SmallInt`, `VarChar` or `Char` list compares only with an
//! array of its own element type, which the bound `integer[]` / `text[]` is
//! not.

mod common;

use common::{call_rpc_json, call_rpc_response, parse_ir, sqlite_state};

use nautilus_engine::EngineState;
use nautilus_migrate::{DatabaseProvider, DdlGenerator};
use nautilus_protocol::{
    PROTOCOL_VERSION, QUERY_COUNT, QUERY_CREATE, QUERY_FIND_MANY, QUERY_FIND_UNIQUE, QUERY_UPDATE,
    QUERY_UPDATE_MANY, QUERY_UPSERT,
};
use serde_json::{Value as JsonValue, json};

/// The tables of [`schema`], in an order they can be dropped in.
const TABLES: [&str; 2] = ["lf_players", "lf_teams"];

/// The schema on `provider`: native arrays on PostgreSQL, JSON elsewhere, and
/// a `VarChar` list where the provider has one.
fn schema(provider: &str) -> String {
    let store = if provider == "postgresql" {
        ""
    } else {
        " @store(json)"
    };
    let code = if provider == "sqlite" {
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

enum ListRole {{
  ADMIN
  MEMBER
}}

model Team {{
  id      Int      @id
  name    String
  players Player[]

  @@map("lf_teams")
}}

model Player {{
  id     Int          @id
  teamId Int
  team   Team         @relation(fields: [teamId], references: [id])
  tags   String[]{store}
  ranks  SmallInt[]   @map("rank_list"){store}
  codes  {code}[]{store}
  roles  ListRole[]{store}
  scores Float[]{store}
  seen   DateTime[]{store}

  @@map("lf_players")
}}
"#
    )
}

const SEEN: &str = "2026-01-02T03:04:05Z";

/// Players 1, 2 and 5 hold elements, 3 holds empty lists and 4 never wrote
/// its lists, which leaves them NULL.
fn players() -> Vec<JsonValue> {
    vec![
        json!({
            "id": 1, "teamId": 10, "tags": ["rust", "go"], "ranks": [1, 2], "codes": ["ab"],
            "roles": ["ADMIN"], "scores": [1.5, 2], "seen": [SEEN],
        }),
        json!({
            "id": 2, "teamId": 10, "tags": ["python"], "ranks": [3], "codes": ["cd", "ab"],
            "roles": ["MEMBER", "ADMIN"], "scores": [3], "seen": [],
        }),
        json!({
            "id": 3, "teamId": 20, "tags": [], "ranks": [], "codes": [],
            "roles": [], "scores": [], "seen": [],
        }),
        json!({ "id": 4, "teamId": 20 }),
        json!({
            "id": 5, "teamId": 30, "tags": ["Rust"], "ranks": [2], "codes": ["ef"],
            "roles": ["MEMBER"], "scores": [4], "seen": [],
        }),
    ]
}

async fn call(state: &EngineState, method: &str, model: &str, params: JsonValue) -> JsonValue {
    let mut params = params;
    params["protocolVersion"] = json!(PROTOCOL_VERSION);
    params["model"] = json!(model);
    call_rpc_json(state, method, params).await
}

async fn seed(state: &EngineState) {
    for (id, name) in [(10, "red"), (20, "blue"), (30, "green")] {
        call(
            state,
            QUERY_CREATE,
            "Team",
            json!({ "data": { "id": id, "name": name } }),
        )
        .await;
    }
    for player in players() {
        call(state, QUERY_CREATE, "Player", json!({ "data": player })).await;
    }
}

fn ids(result: &JsonValue, table: &str) -> Vec<i64> {
    result["data"]
        .as_array()
        .expect("data should be an array")
        .iter()
        .map(|row| row[format!("{table}__id")].as_i64().expect("id"))
        .collect()
}

async fn matching(state: &EngineState, filter: JsonValue) -> Vec<i64> {
    let result = call(
        state,
        QUERY_FIND_MANY,
        "Player",
        json!({ "args": { "where": filter, "orderBy": [{ "id": "asc" }] } }),
    )
    .await;
    ids(&result, "lf_players")
}

async fn every_operator_matches_the_lists(state: &EngineState) {
    let cases: Vec<(JsonValue, Vec<i64>)> = vec![
        (json!({ "tags": { "has": "rust" } }), vec![1]),
        (json!({ "tags": { "has": "Rust" } }), vec![5]),
        (
            json!({ "NOT": { "tags": { "has": "rust" } } }),
            vec![2, 3, 4, 5],
        ),
        (json!({ "tags": { "hasEvery": ["go", "rust"] } }), vec![1]),
        (
            json!({ "tags": { "hasEvery": ["rust", "python"] } }),
            vec![],
        ),
        (json!({ "tags": { "hasEvery": [] } }), vec![1, 2, 3, 4, 5]),
        (
            json!({ "tags": { "hasSome": ["go", "python"] } }),
            vec![1, 2],
        ),
        (json!({ "tags": { "hasSome": [] } }), vec![]),
        (
            json!({ "NOT": { "tags": { "hasSome": ["go", "python"] } } }),
            vec![3, 4, 5],
        ),
        (json!({ "tags": { "isEmpty": true } }), vec![3, 4]),
        (json!({ "tags": { "isEmpty": false } }), vec![1, 2, 5]),
        (
            json!({ "NOT": { "tags": { "isEmpty": true } } }),
            vec![1, 2, 5],
        ),
        (
            json!({ "tags": { "has": "go", "isEmpty": false } }),
            vec![1],
        ),
        (json!({ "rank_list": { "has": 2 } }), vec![1, 5]),
        (json!({ "ranks": { "hasSome": [3, 9] } }), vec![2]),
        (json!({ "ranks": { "hasEvery": [1, 2] } }), vec![1]),
        (json!({ "codes": { "has": "ab" } }), vec![1, 2]),
        (json!({ "codes": { "hasSome": ["ef", "zz"] } }), vec![5]),
        (json!({ "roles": { "has": "ADMIN" } }), vec![1, 2]),
        (
            json!({ "roles": { "hasEvery": ["ADMIN", "MEMBER"] } }),
            vec![2],
        ),
        (json!({ "scores": { "has": 2 } }), vec![1]),
        (json!({ "scores": { "hasSome": [1.5, 4] } }), vec![1, 5]),
        (json!({ "seen": { "has": SEEN } }), vec![1]),
        (
            json!({ "OR": [{ "tags": { "isEmpty": true } }, { "roles": { "has": "MEMBER" } }] }),
            vec![2, 3, 4, 5],
        ),
        (
            json!({ "AND": [{ "tags": { "has": "rust" } }, { "ranks": { "has": 1 } }] }),
            vec![1],
        ),
    ];
    for (filter, expected) in cases {
        assert_eq!(matching(state, filter.clone()).await, expected, "{filter}");
    }
}

async fn relations_includes_and_counts(state: &EngineState) {
    let teams = call(
        state,
        QUERY_FIND_MANY,
        "Team",
        json!({ "args": {
            "where": { "players": { "some": { "tags": { "has": "python" } } } },
            "orderBy": [{ "id": "asc" }],
        } }),
    )
    .await;
    assert_eq!(ids(&teams, "lf_teams"), vec![10]);

    let teams = call(
        state,
        QUERY_FIND_MANY,
        "Team",
        json!({ "args": {
            "where": { "players": { "every": { "tags": { "isEmpty": true } } } },
            "orderBy": [{ "id": "asc" }],
        } }),
    )
    .await;
    assert_eq!(ids(&teams, "lf_teams"), vec![20]);

    let team = call(
        state,
        QUERY_FIND_MANY,
        "Team",
        json!({ "args": { "where": { "id": 10 }, "include": { "players": {
            "where": { "roles": { "has": "MEMBER" } },
        } } } }),
    )
    .await;
    let included: Vec<i64> = team["data"][0]["players_json"]
        .as_array()
        .expect("included players")
        .iter()
        .map(|player| player["id"].as_i64().expect("id"))
        .collect();
    assert_eq!(included, vec![2]);

    let count = call(
        state,
        QUERY_COUNT,
        "Player",
        json!({ "args": { "where": { "tags": { "isEmpty": false } } } }),
    )
    .await;
    assert_eq!(count, json!({ "count": 3 }));
}

/// A list as it reads back, with the floats of a `Float` list compared as
/// floats: PostgreSQL returns `2.0` where the client wrote `2`.
fn list(row: &JsonValue, column: &str) -> JsonValue {
    let value = &row[format!("lf_players__{column}")];
    match (column, value.as_array()) {
        ("scores", Some(items)) => items.iter().map(|item| json!(item.as_f64())).collect(),
        _ => value.clone(),
    }
}

async fn player(state: &EngineState, id: i64) -> JsonValue {
    let found = call(
        state,
        QUERY_FIND_UNIQUE,
        "Player",
        json!({ "filter": { "id": id } }),
    )
    .await;
    found["data"][0].clone()
}

async fn update(state: &EngineState, id: i64, data: JsonValue) -> JsonValue {
    let updated = call(
        state,
        QUERY_UPDATE,
        "Player",
        json!({ "filter": { "id": id }, "data": data, "returnData": true }),
    )
    .await;
    updated["data"][0].clone()
}

async fn push_appends_to_the_stored_list(state: &EngineState) {
    let row = update(state, 1, json!({ "tags": { "push": "c" } })).await;
    assert_eq!(list(&row, "tags"), json!(["rust", "go", "c"]));
    let row = update(state, 1, json!({ "tags": { "push": ["d", "e"] } })).await;
    assert_eq!(list(&row, "tags"), json!(["rust", "go", "c", "d", "e"]));
    let row = update(state, 1, json!({ "tags": { "push": [] } })).await;
    assert_eq!(list(&row, "tags"), json!(["rust", "go", "c", "d", "e"]));

    let row = update(
        state,
        1,
        json!({
            "ranks": { "push": 7 },
            "codes": { "push": "gh" },
            "roles": { "push": ["MEMBER"] },
            "scores": { "push": 4.5 },
            "seen": { "push": SEEN },
        }),
    )
    .await;
    assert_eq!(list(&row, "rank_list"), json!([1, 2, 7]));
    assert_eq!(list(&row, "codes"), json!(["ab", "gh"]));
    assert_eq!(list(&row, "roles"), json!(["ADMIN", "MEMBER"]));
    assert_eq!(list(&row, "scores"), json!([1.5, 2.0, 4.5]));
    assert_eq!(row["lf_players__seen"].as_array().map(Vec::len), Some(2));
    assert_eq!(
        matching(state, json!({ "seen": { "has": SEEN } })).await,
        vec![1]
    );

    let row = update(
        state,
        4,
        json!({ "tags": { "push": "x" }, "ranks": { "push": [] } }),
    )
    .await;
    assert_eq!(
        list(&row, "tags"),
        json!(["x"]),
        "a list never written becomes the elements pushed"
    );
    assert_eq!(
        matching(state, json!({ "ranks": { "isEmpty": true } })).await,
        vec![3, 4],
        "pushing no elements leaves a list never written as it is"
    );

    let row = update(state, 3, json!({ "tags": { "set": ["s"] } })).await;
    assert_eq!(list(&row, "tags"), json!(["s"]));

    let pushes = (0..8).map(|n| update(state, 2, json!({ "tags": { "push": format!("p{n}") } })));
    futures::future::join_all(pushes).await;
    let tags = list(&player(state, 2).await, "tags");
    assert_eq!(
        tags.as_array().map(Vec::len),
        Some(9),
        "every concurrent push lands: {tags}"
    );

    let updated = call(
        state,
        QUERY_UPDATE_MANY,
        "Player",
        json!({ "filter": { "tags": { "has": "x" } }, "data": { "tags": { "push": "many" } } }),
    )
    .await;
    assert_eq!(updated["count"], json!(1));
    assert_eq!(list(&player(state, 4).await, "tags"), json!(["x", "many"]));

    let upserted = call(
        state,
        QUERY_UPSERT,
        "Player",
        json!({
            "filter": { "id": 5 },
            "create": { "id": 5, "teamId": 30 },
            "update": { "roles": { "push": "ADMIN" } },
            "returnData": true,
        }),
    )
    .await;
    assert_eq!(
        list(&upserted["data"][0], "roles"),
        json!(["MEMBER", "ADMIN"])
    );

    let created = call(
        state,
        QUERY_CREATE,
        "Player",
        json!({ "data": { "id": 6, "teamId": 30, "tags": { "set": ["new"] } } }),
    )
    .await;
    assert_eq!(list(&created["data"][0], "tags"), json!(["new"]));
}

async fn invalid_list_writes_are_rejected(state: &EngineState) {
    let before = player(state, 1).await;
    for (method, params, expected) in [
        (
            QUERY_CREATE,
            json!({ "data": { "id": 7, "teamId": 10, "tags": { "push": "a" } } }),
            "a create has none",
        ),
        (
            QUERY_UPDATE,
            json!({ "filter": { "id": 1 }, "data": { "tags": { "push": null } } }),
            "takes elements of the list, got null",
        ),
        (
            QUERY_UPDATE,
            json!({ "filter": { "id": 1 }, "data": { "tags": { "push": [["a"]] } } }),
            "takes elements of the list",
        ),
        (
            QUERY_UPDATE,
            json!({ "filter": { "id": 1 }, "data": { "tags": { "push": "a", "set": [] } } }),
            "takes an array value",
        ),
        (
            QUERY_UPDATE,
            json!({ "filter": { "id": 1 }, "data": { "tags": { "append": "a" } } }),
            "takes an array value",
        ),
        (
            QUERY_UPDATE,
            json!({ "filter": { "id": 1 }, "data": { "roles": { "push": "OWNER" } } }),
            "not a variant of enum ListRole",
        ),
        (
            QUERY_UPDATE,
            json!({ "filter": { "id": 1 }, "data": { "ranks": [1, 70000] } }),
            "70000 is not a valid SmallInt",
        ),
        (
            QUERY_UPDATE,
            json!({ "filter": { "id": 1 }, "data": { "ranks": { "push": 2.5 } } }),
            "2.5 is not a valid SmallInt",
        ),
        (
            QUERY_CREATE,
            json!({ "data": { "id": 7, "teamId": 10, "seen": ["not a date"] } }),
            "'not a date' is not a valid DateTime value",
        ),
    ] {
        let mut params = params;
        params["protocolVersion"] = json!(PROTOCOL_VERSION);
        params["model"] = json!("Player");
        let error = call_rpc_response(state, method, params.clone())
            .await
            .error
            .unwrap_or_else(|| panic!("{method} accepted {params}"));
        assert!(error.message.contains(expected), "{params}: {error:?}");
    }
    assert_eq!(player(state, 1).await, before);
}

async fn run(state: &EngineState) {
    seed(state).await;
    every_operator_matches_the_lists(state).await;
    relations_includes_and_counts(state).await;
    push_appends_to_the_stored_list(state).await;
    invalid_list_writes_are_rejected(state).await;
}

/// A list stored as JSON takes only elements spelled as its type, and keeps
/// the spelling of the ones it takes; `stored_text` checks that spelling in
/// the column, which MySQL normalizes as a JSON value.
async fn json_list_elements_are_checked(state: &EngineState, stored_text: bool) {
    let before = player(state, 1).await;
    for (data, expected) in [
        (
            json!({ "tags": ["a", 1] }),
            "1 is not a valid element of a list of String",
        ),
        (
            json!({ "scores": [1.5, "2"] }),
            "\"2\" is not a valid element of a list of Float",
        ),
        (
            json!({ "seen": [SEEN, 5] }),
            "5 is not a valid element of a list of DateTime",
        ),
        (
            json!({ "ranks": [true] }),
            "true is not a valid element of a list of SmallInt",
        ),
    ] {
        let params = json!({
            "protocolVersion": PROTOCOL_VERSION, "model": "Player",
            "filter": { "id": 1 }, "data": data,
        });
        let error = call_rpc_response(state, QUERY_UPDATE, params.clone())
            .await
            .error
            .unwrap_or_else(|| panic!("accepted {params}"));
        assert!(error.message.contains(expected), "{params}: {error:?}");
    }
    assert_eq!(player(state, 1).await, before);

    let written = json!({ "scores": [3.0, 1.25], "seen": ["2026-01-02T05:04:05+02:00"] });
    update(state, 3, written).await;
    assert_eq!(
        matching(
            state,
            json!({ "seen": { "has": "2026-01-02T05:04:05+02:00" } })
        )
        .await,
        [3]
    );
    if !stored_text {
        return;
    }
    let stored = call_rpc_json(
        state,
        nautilus_protocol::QUERY_RAW,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "sql": "SELECT scores, seen FROM lf_players WHERE id = 3",
        }),
    )
    .await;
    let row = &stored["data"][0];
    assert_eq!(
        row["scores"].as_str().map(|s| s.replace(' ', "")),
        Some("[3.0,1.25]".into())
    );
    assert_eq!(
        row["seen"].as_str().map(|s| s.replace(' ', "")),
        Some("[\"2026-01-02T05:04:05+02:00\"]".into())
    );
}

#[tokio::test]
async fn sqlite_list_filters_and_push() {
    let (state, _dir) = sqlite_state("list-filters", &schema("sqlite")).await;
    run(&state).await;
    json_list_elements_are_checked(&state, true).await;
}

/// Create fresh tables on a server database, run `test`, and leave nothing behind.
async fn on_server<F>(provider: DatabaseProvider, schema_provider: &str, url: String, test: F)
where
    F: AsyncFnOnce(&EngineState),
{
    let quote = if schema_provider == "mysql" { '`' } else { '"' };
    let drop_all = || {
        let mut statements: Vec<String> = TABLES
            .iter()
            .map(|table| format!("DROP TABLE IF EXISTS {quote}{table}{quote}"))
            .collect();
        if provider == DatabaseProvider::Postgres {
            statements.push("DROP TYPE IF EXISTS listrole".to_string());
        }
        statements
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
async fn postgres_list_filters_and_push() {
    let url = std::env::var("NAUTILUS_TEST_POSTGRES_URL")
        .expect("set NAUTILUS_TEST_POSTGRES_URL for the PostgreSQL list filter tests");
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
async fn mysql_list_filters_and_push() {
    let url = std::env::var("NAUTILUS_TEST_MYSQL_URL")
        .expect("set NAUTILUS_TEST_MYSQL_URL for the MySQL list filter tests");
    on_server(DatabaseProvider::Mysql, "mysql", url, async |state| {
        run(state).await;
        json_list_elements_are_checked(state, false).await;
    })
    .await;
}
