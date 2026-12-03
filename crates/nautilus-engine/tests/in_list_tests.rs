//! `in` / `notIn` lists on every scalar that takes them, short and long. On
//! PostgreSQL a list of ten values or more binds as one array (`= ANY($1)`),
//! a shorter one stays an `IN` list; both must find the same rows, and an
//! include's child query must keep working beside a filter that shares its
//! text.

mod common;

use common::{call_rpc_json, parse_ir, sqlite_state};

use nautilus_engine::EngineState;
use nautilus_migrate::{DatabaseProvider, DdlGenerator};
use nautilus_protocol::{
    PROTOCOL_VERSION, QUERY_COUNT, QUERY_CREATE, QUERY_FIND_MANY, TRANSACTION_COMMIT,
    TRANSACTION_START,
};
use serde_json::{Value as JsonValue, json};

/// The tables of [`schema`], in an order they can be dropped in.
const TABLES: [&str; 3] = ["in_list_samples", "in_list_posts", "in_list_authors"];

const ROWS: i64 = 12;

fn schema(provider: &str) -> String {
    format!(
        r#"
datasource db {{
  provider = "{provider}"
  url      = env("DATABASE_URL")
}}

enum Mood {{
  CALM
  HAPPY
  SAD
}}

model Sample {{
  id    Int            @id
  small SmallInt
  big   BigInt
  label String
  note  String?
  ratio Float
  price Decimal(10, 2)
  flag  Boolean
  at    DateTime
  day   Date
  clock Time
  atTz  DateTimeTz
  ref   Uuid
  mood  Mood
  rate  Float4

  @@map("in_list_samples")
}}

model Author {{
  id    Int    @id
  posts Post[]

  @@map("in_list_authors")
}}

model Post {{
  id       Int    @id
  authorId Int
  author   Author @relation(fields: [authorId], references: [id])

  @@map("in_list_posts")
}}
"#
    )
}

/// The fields of `Sample` that take `in`, and the value of each in row `id`.
/// Ids past [`ROWS`] give values no row holds, except where the type has
/// only a few (`flag`, `mood`).
const FIELDS: [&str; 13] = [
    "small", "big", "label", "ratio", "price", "flag", "at", "day", "clock", "atTz", "ref", "mood",
    "rate",
];

fn value(field: &str, id: i64) -> JsonValue {
    match field {
        "small" => json!(id),
        "big" => json!(id * 10_000_000_000),
        "label" => json!(format!("sample {id}")),
        "ratio" => json!(id as f64 + 0.5),
        "price" => json!(format!("{id}.25")),
        "flag" => json!(id % 2 == 0),
        "at" => json!(format!("2026-01-01T{:02}:00:00", id % 24)),
        "day" => json!(format!("2026-{:02}-{:02}", 1 + id / 28, 1 + id % 28)),
        "clock" => json!(format!("{:02}:{:02}:00", id / 60, id % 60)),
        "atTz" => json!(format!("2026-03-01T{:02}:{:02}:00Z", id / 60, id % 60)),
        "ref" => json!(format!("00000000-0000-0000-0000-{id:012}")),
        "mood" => json!(["CALM", "HAPPY", "SAD"][(id % 3) as usize]),
        "rate" => json!(id as f64 + 0.25),
        other => panic!("no values for {other}"),
    }
}

async fn call(state: &EngineState, method: &str, model: &str, args: JsonValue) -> JsonValue {
    call_rpc_json(
        state,
        method,
        json!({ "protocolVersion": PROTOCOL_VERSION, "model": model, "args": args }),
    )
    .await
}

fn ids(result: &JsonValue, key: &str) -> Vec<i64> {
    result["data"]
        .as_array()
        .expect("data should be an array")
        .iter()
        .map(|row| row[key].as_i64().expect("id should be an integer"))
        .collect()
}

async fn seed(state: &EngineState) {
    for id in 1..=ROWS {
        let mut data = json!({ "id": id });
        for field in FIELDS {
            data[field] = value(field, id);
        }
        if id > 1 {
            data["note"] = value("label", id);
        }
        call_rpc_json(
            state,
            QUERY_CREATE,
            json!({ "protocolVersion": PROTOCOL_VERSION, "model": "Sample", "data": data }),
        )
        .await;
        call_rpc_json(
            state,
            QUERY_CREATE,
            json!({ "protocolVersion": PROTOCOL_VERSION, "model": "Author", "data": { "id": id } }),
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

async fn sample_ids(state: &EngineState, filter: JsonValue) -> Vec<i64> {
    let result = call(
        state,
        QUERY_FIND_MANY,
        "Sample",
        json!({ "where": filter, "orderBy": [{ "id": "asc" }] }),
    )
    .await;
    ids(&result, "in_list_samples__id")
}

/// Short and long lists of every field find the rows holding one of their
/// values, and `notIn` the others.
async fn lists_on_every_scalar(state: &EngineState) {
    let short = [2, 3, 5, 40];
    let long = [2, 3, 5, 7, 11, 40, 41, 42, 43, 44, 45, 46];
    for field in FIELDS {
        for list in [&short[..], &long[..]] {
            let values: Vec<JsonValue> = list.iter().map(|id| value(field, *id)).collect();
            let matching: Vec<i64> = (1..=ROWS)
                .filter(|id| values.contains(&value(field, *id)))
                .collect();
            let others: Vec<i64> = (1..=ROWS).filter(|id| !matching.contains(id)).collect();

            assert_eq!(
                sample_ids(state, json!({ field: { "in": values } })).await,
                matching,
                "{field} in {} values",
                values.len()
            );
            assert_eq!(
                sample_ids(state, json!({ field: { "notIn": values } })).await,
                others,
                "{field} notIn {} values",
                values.len()
            );

            let mut with_null = values.clone();
            with_null.push(JsonValue::Null);
            assert_eq!(
                sample_ids(state, json!({ field: { "in": with_null } })).await,
                matching,
                "{field} in {} values and a null",
                values.len()
            );
            assert_eq!(
                sample_ids(state, json!({ field: { "notIn": with_null } })).await,
                others,
                "{field} notIn {} values and a null",
                values.len()
            );
        }
    }

    for (filter, expected) in [
        (json!({"in": [null]}), vec![1]),
        (json!({"notIn": [null]}), (2..=ROWS).collect()),
        (json!({"in": ["sample 2", null]}), vec![1, 2]),
        (json!({"notIn": ["sample 2", null]}), (3..=ROWS).collect()),
    ] {
        assert_eq!(sample_ids(state, json!({"note": filter})).await, expected);
    }

    let count = call(
        state,
        QUERY_COUNT,
        "Sample",
        json!({ "where": { "small": { "in": long } } }),
    )
    .await;
    assert_eq!(count, json!({ "count": 5 }));
}

fn post_ids(result: &JsonValue) -> Vec<i64> {
    ids(result, "in_list_posts__id")
}

fn included_post_ids(result: &JsonValue) -> Vec<Vec<i64>> {
    result["data"]
        .as_array()
        .expect("data should be an array")
        .iter()
        .map(|author| {
            author["posts_json"]
                .as_array()
                .expect("posts should be an array")
                .iter()
                .map(|post| post["id"].as_i64().unwrap())
                .collect()
        })
        .collect()
}

/// A filter on `Post.authorId` and the child query of an include over the
/// same authors render the same text. PostgreSQL decodes the parent keys as
/// 64-bit integers where the filter binds 32-bit ones, and a connection keeps
/// one prepared statement per text: run on one connection (a transaction),
/// in both orders, the second statement used to be refused.
async fn includes_beside_filters_on_the_same_column(state: &EngineState) {
    for authors in [3, ROWS] {
        let filter = json!({
            "where": { "authorId": { "in": (1..=authors).collect::<Vec<_>>() } },
            "orderBy": [{ "id": "asc" }]
        });
        let include = json!({
            "orderBy": [{ "id": "asc" }],
            "take": authors,
            "include": { "posts": { "orderBy": [{ "id": "asc" }] } }
        });
        let expected_posts: Vec<i64> = (1..=authors)
            .flat_map(|id| [10 * id + 1, 10 * id + 2])
            .collect();
        let expected_children: Vec<Vec<i64>> = (1..=authors)
            .map(|id| vec![10 * id + 1, 10 * id + 2])
            .collect();

        for filter_first in [true, false] {
            let started = call_rpc_json(
                state,
                TRANSACTION_START,
                json!({ "protocolVersion": PROTOCOL_VERSION }),
            )
            .await;
            let transaction = started["id"].as_str().expect("transaction id").to_string();
            let in_transaction = |model: &str, args: &JsonValue| {
                call_rpc_json(
                    state,
                    QUERY_FIND_MANY,
                    json!({
                        "protocolVersion": PROTOCOL_VERSION,
                        "model": model,
                        "args": args,
                        "transactionId": transaction
                    }),
                )
            };
            let (posts, authors_with_posts) = if filter_first {
                let posts = in_transaction("Post", &filter).await;
                (posts, in_transaction("Author", &include).await)
            } else {
                let authors_with_posts = in_transaction("Author", &include).await;
                (in_transaction("Post", &filter).await, authors_with_posts)
            };
            assert_eq!(post_ids(&posts), expected_posts, "{authors} authors");
            assert_eq!(
                included_post_ids(&authors_with_posts),
                expected_children,
                "{authors} authors"
            );
            call_rpc_json(
                state,
                TRANSACTION_COMMIT,
                json!({ "protocolVersion": PROTOCOL_VERSION, "id": transaction }),
            )
            .await;
        }
    }
}

async fn run(state: &EngineState) {
    seed(state).await;
    lists_on_every_scalar(state).await;
    includes_beside_filters_on_the_same_column(state).await;

    let conditions: Vec<_> = (ROWS..ROWS + 1_000).map(|id| json!({"id": id})).collect();
    assert_eq!(sample_ids(state, json!({"OR": conditions})).await, [ROWS]);
}

#[tokio::test]
async fn sqlite_lists_find_the_same_rows_short_and_long() {
    let (state, _dir) = sqlite_state("in-lists", &schema("sqlite")).await;
    run(&state).await;
}

/// Create fresh tables on a server database, run `test`, and leave nothing behind.
async fn on_server<F>(provider: DatabaseProvider, schema_provider: &str, url: String, test: F)
where
    F: AsyncFnOnce(&EngineState),
{
    let quote = if schema_provider == "mysql" { '`' } else { '"' };
    let drop_tables = || {
        let mut statements: Vec<String> = TABLES
            .iter()
            .map(|table| format!("DROP TABLE IF EXISTS {quote}{table}{quote}"))
            .collect();
        if provider == DatabaseProvider::Postgres {
            statements.push("DROP TYPE IF EXISTS \"mood\"".to_string());
        }
        statements
    };
    let ir = parse_ir(&schema(schema_provider));
    let state = EngineState::new(ir.clone(), url, None).await.unwrap();
    state.execute_ddl_sql(drop_tables()).await.unwrap();
    let ddl = DdlGenerator::new(provider)
        .generate_create_tables(&ir)
        .unwrap();
    state.execute_ddl_sql(ddl).await.unwrap();
    test(&state).await;
    state.execute_ddl_sql(drop_tables()).await.unwrap();
}

fn postgres_url() -> String {
    std::env::var("NAUTILUS_TEST_POSTGRES_URL")
        .expect("set NAUTILUS_TEST_POSTGRES_URL for the PostgreSQL in-list tests")
}

#[tokio::test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
async fn postgres_lists_find_the_same_rows_short_and_long() {
    on_server(
        DatabaseProvider::Postgres,
        "postgresql",
        postgres_url(),
        async |state| run(state).await,
    )
    .await;
}

/// More values than the 65,535 parameters of one statement: bound as one
/// array, the list reaches the server.
#[tokio::test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
async fn postgres_takes_a_list_longer_than_the_bind_limit() {
    on_server(
        DatabaseProvider::Postgres,
        "postgresql",
        postgres_url(),
        async |state| {
            seed(state).await;
            let authors: Vec<i64> = (1..=70_000).collect();
            let posts = call(
                state,
                QUERY_FIND_MANY,
                "Post",
                json!({
                    "where": { "authorId": { "in": authors }, "id": { "notIn": (0..70_000).map(|id| id * 10 + 2).collect::<Vec<_>>() } },
                    "orderBy": [{ "id": "asc" }]
                }),
            )
            .await;
            let expected: Vec<i64> = (1..=ROWS).map(|id| 10 * id + 1).collect();
            assert_eq!(post_ids(&posts), expected);
        },
    )
    .await;
}

#[tokio::test]
#[ignore = "requires MySQL; set NAUTILUS_TEST_MYSQL_URL"]
async fn mysql_lists_find_the_same_rows_short_and_long() {
    let url = std::env::var("NAUTILUS_TEST_MYSQL_URL")
        .expect("set NAUTILUS_TEST_MYSQL_URL for the MySQL in-list tests");
    on_server(DatabaseProvider::Mysql, "mysql", url, async |state| {
        run(state).await
    })
    .await;
}
