//! `queryRaw` and `executeRaw` on the three providers: the statement whole or
//! in pieces, typed parameters against the values the ORM writes, the counts
//! `executeRaw` answers with, transactions and the requests refused.

mod common;

use common::{call_rpc_json, call_rpc_response, parse_ir, sqlite_state};

use nautilus_engine::EngineState;
use nautilus_migrate::{DatabaseProvider, DdlGenerator};
use nautilus_protocol::error::{
    ERR_DATABASE_EXECUTION, ERR_INVALID_REQUEST_PARAMS, ERR_UNIQUE_CONSTRAINT,
};
use nautilus_protocol::{
    EXECUTE_RAW, PROTOCOL_VERSION, QUERY_CREATE, QUERY_FIND_MANY, QUERY_RAW, TRANSACTION_BATCH,
    TRANSACTION_ROLLBACK, TRANSACTION_START,
};
use serde_json::{Value as JsonValue, json};

const TABLES: [&str; 2] = ["raw_scratch", "raw_events"];

fn schema(provider: &str) -> String {
    format!(
        r#"
datasource db {{
  provider = "{provider}"
  url      = env("DATABASE_URL")
}}

model Event {{
  id      Int            @id @default(autoincrement())
  name    String         @unique
  at      DateTime
  atTz    DateTimeTz     @map("at_tz")
  day     Date
  clock   Time
  amount  Decimal(10, 2)
  payload Bytes
  ref     Uuid
  big     BigInt

  @@map("raw_events")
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

impl Provider {
    /// The placeholder of the `n`th parameter in this provider's own SQL.
    fn placeholder(self, n: usize) -> String {
        match self {
            Provider::Postgres => format!("${n}"),
            _ => "?".to_string(),
        }
    }
}

const LAUNCH_REF: &str = "0190c5a4-7b1e-7c3a-9d4e-1f2a3b4c5d6e";
const LANDING_REF: &str = "0190c5a4-7b1e-7c3a-9d4e-1f2a3b4c5d6f";
const BIG: i64 = 9_007_199_254_740_993;

async fn raw(state: &EngineState, method: &str, params: JsonValue) -> JsonValue {
    let mut params = params;
    params["protocolVersion"] = json!(PROTOCOL_VERSION);
    call_rpc_json(state, method, params).await
}

async fn raw_error(state: &EngineState, method: &str, params: JsonValue) -> (i32, String) {
    let mut params = params;
    params["protocolVersion"] = json!(PROTOCOL_VERSION);
    let error = call_rpc_response(state, method, params)
        .await
        .error
        .unwrap_or_else(|| panic!("{method} should fail"));
    (error.code, error.message)
}

fn count_of(result: &JsonValue) -> u64 {
    result["count"].as_u64().expect("a count")
}

fn ids(result: &JsonValue) -> Vec<i64> {
    result["data"]
        .as_array()
        .expect("rows")
        .iter()
        .map(|row| row["id"].as_i64().expect("an id"))
        .collect()
}

async fn seed(state: &EngineState) {
    for (name, at, at_tz, reference, big) in [
        (
            "launch",
            "2026-01-02T03:04:05",
            "2026-01-02T03:04:05Z",
            LAUNCH_REF,
            BIG,
        ),
        (
            "landing",
            "2026-03-04T05:06:07",
            "2026-03-04T07:06:07+02:00",
            LANDING_REF,
            7,
        ),
    ] {
        call_rpc_json(
            state,
            QUERY_CREATE,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "model": "Event",
                "data": {
                    "name": name,
                    "at": at,
                    "atTz": at_tz,
                    "day": "2026-01-02",
                    "clock": "03:04:05",
                    "amount": "12.50",
                    "payload": "aGk=",
                    "ref": reference,
                    "big": big,
                }
            }),
        )
        .await;
    }
}

/// Every typed parameter compares equal to the value the ORM wrote for its
/// field, whole and in pieces.
async fn typed_params_match_what_the_orm_wrote(state: &EngineState, provider: Provider) {
    let columns = [
        "at", "at_tz", "day", "clock", "amount", "payload", "ref", "big",
    ];
    let values = json!([
        "2026-01-02T03:04:05",
        "2026-01-02T03:04:05Z",
        "2026-01-02",
        "03:04:05",
        "12.50",
        "aGk=",
        LAUNCH_REF,
        BIG.to_string(),
    ]);
    let types = json!([
        "DateTime",
        "DateTimeTz",
        "Date",
        "Time",
        "Decimal",
        "Bytes",
        "Uuid",
        "BigInt"
    ]);

    let pieces: Vec<String> = std::iter::once("SELECT id FROM raw_events WHERE at = ".to_string())
        .chain(
            columns[1..]
                .iter()
                .map(|column| format!(" AND {column} = ")),
        )
        .chain(std::iter::once(String::new()))
        .collect();
    let found = raw(
        state,
        QUERY_RAW,
        json!({ "sql": pieces, "params": values, "paramTypes": types }),
    )
    .await;
    assert_eq!(ids(&found), vec![1]);

    let text = format!(
        "SELECT id FROM raw_events WHERE {}",
        columns
            .iter()
            .enumerate()
            .map(|(index, column)| format!("{column} = {}", provider.placeholder(index + 1)))
            .collect::<Vec<_>>()
            .join(" AND ")
    );
    let found = raw(
        state,
        QUERY_RAW,
        json!({ "sql": text, "params": values, "paramTypes": types }),
    )
    .await;
    assert_eq!(ids(&found), vec![1]);

    // Another spelling of the same instant is the same parameter.
    let found = raw(
        state,
        QUERY_RAW,
        json!({
            "sql": ["SELECT id FROM raw_events WHERE at_tz = ", " ORDER BY id"],
            "params": ["2026-03-04T05:06:07Z"],
            "paramTypes": ["DateTimeTz"],
        }),
    )
    .await;
    assert_eq!(ids(&found), vec![2]);

    // An untyped parameter is bound by its JSON shape, as before.
    let found = raw(
        state,
        QUERY_RAW,
        json!({
            "sql": ["SELECT id FROM raw_events WHERE name = ", " OR big = ", " ORDER BY id"],
            "params": ["landing", BIG],
        }),
    )
    .await;
    assert_eq!(ids(&found), vec![1, 2]);

    if provider == Provider::Postgres {
        let (code, message) = raw_error(
            state,
            QUERY_RAW,
            json!({ "sql": "SELECT id FROM raw_events WHERE at = $1", "params": ["2026-01-02T03:04:05"] }),
        )
        .await;
        assert_eq!(code, ERR_DATABASE_EXECUTION, "{message}");
        assert!(message.contains("operator does not exist"), "{message}");

        let found = raw(
            state,
            QUERY_RAW,
            json!({
                "sql": "SELECT id FROM raw_events WHERE ref = ANY($1) AND day = ANY($2) ORDER BY id",
                "params": [[LAUNCH_REF, LANDING_REF], ["2026-01-02"]],
                "paramTypes": ["Uuid", "Date"],
            }),
        )
        .await;
        assert_eq!(ids(&found), vec![1, 2]);
    }
}

/// What `executeRaw` writes with typed parameters reads back through the ORM.
async fn typed_writes_read_back_through_the_orm(state: &EngineState) {
    let updated = raw(
        state,
        EXECUTE_RAW,
        json!({
            "sql": ["UPDATE raw_events SET at = ", ", day = ", ", amount = ", ", big = ", " WHERE ref = ", ""],
            "params": ["2027-05-06T07:08:09", "2027-05-06", "99.95", "-42", LANDING_REF],
            "paramTypes": ["DateTime", "Date", "Decimal", "BigInt", "Uuid"],
        }),
    )
    .await;
    assert_eq!(count_of(&updated), 1);

    let rows = call_rpc_json(
        state,
        QUERY_FIND_MANY,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "Event",
            "args": { "where": { "ref": LANDING_REF } },
        }),
    )
    .await;
    let row = &rows["data"][0];
    assert_eq!(row["raw_events__at"], json!("2027-05-06T07:08:09Z"));
    assert_eq!(row["raw_events__day"], json!("2027-05-06"));
    assert_eq!(row["raw_events__amount"], json!("99.95"));
    assert_eq!(row["raw_events__big"], json!(-42));
}

async fn untyped_uuid_shaped_strings_stay_text(state: &EngineState) {
    let hash = "D41D8CD98F00B204E9800998ECF8427E";
    let result = raw(
        state,
        EXECUTE_RAW,
        json!({
            "sql": ["UPDATE raw_events SET name = ", " WHERE id = 1"],
            "params": [hash],
        }),
    )
    .await;
    assert_eq!(count_of(&result), 1);

    let result = raw(
        state,
        QUERY_RAW,
        json!({
            "sql": ["SELECT name FROM raw_events WHERE name = ", ""],
            "params": [hash],
        }),
    )
    .await;
    assert_eq!(result["data"], json!([{ "name": hash }]));
}

/// The count is the rows the statement affected: matched rows for an
/// `UPDATE` on every provider, none for DDL on PostgreSQL and MySQL. SQLite
/// reports for DDL the count of the connection's last write.
async fn execute_raw_answers_with_the_rows_affected(state: &EngineState, provider: Provider) {
    let unchanged = raw(
        state,
        EXECUTE_RAW,
        json!({ "sql": "UPDATE raw_events SET name = name" }),
    )
    .await;
    assert_eq!(count_of(&unchanged), 2);

    let created = raw(
        state,
        EXECUTE_RAW,
        json!({ "sql": "CREATE TABLE raw_scratch (id INT PRIMARY KEY)" }),
    )
    .await;
    if provider != Provider::Sqlite {
        assert_eq!(count_of(&created), 0);
    }
    let inserted = raw(
        state,
        EXECUTE_RAW,
        json!({
            "sql": ["INSERT INTO raw_scratch (id) VALUES (", "), (", "), (", ")"],
            "params": [1, 2, 3],
        }),
    )
    .await;
    assert_eq!(count_of(&inserted), 3);
    let deleted = raw(
        state,
        EXECUTE_RAW,
        json!({
            "sql": format!("DELETE FROM raw_scratch WHERE id > {}", provider.placeholder(1)),
            "params": [1],
        }),
    )
    .await;
    assert_eq!(count_of(&deleted), 2);
    let none = raw(
        state,
        EXECUTE_RAW,
        json!({ "sql": ["DELETE FROM raw_scratch WHERE id > ", ""], "params": [10] }),
    )
    .await;
    assert_eq!(count_of(&none), 0);

    // A statement that returns rows still answers with its count.
    let read = raw(
        state,
        EXECUTE_RAW,
        json!({ "sql": "SELECT id FROM raw_scratch" }),
    )
    .await;
    assert!(read["data"].is_null(), "{read}");

    let dropped = raw(
        state,
        EXECUTE_RAW,
        json!({ "sql": "DROP TABLE raw_scratch" }),
    )
    .await;
    if provider != Provider::Sqlite {
        assert_eq!(count_of(&dropped), 0);
    }
}

/// Raw statements run on the connection of the transaction they name, and a
/// batch runs them like any other method.
async fn raw_statements_join_transactions(state: &EngineState) {
    let started = call_rpc_json(
        state,
        TRANSACTION_START,
        json!({ "protocolVersion": PROTOCOL_VERSION, "timeoutMs": 10_000 }),
    )
    .await;
    let tx = started["id"].as_str().expect("transaction id").to_string();

    let renamed = raw(
        state,
        EXECUTE_RAW,
        json!({
            "sql": ["UPDATE raw_events SET name = ", " WHERE ref = ", ""],
            "params": ["renamed", LAUNCH_REF],
            "paramTypes": [null, "Uuid"],
            "transactionId": tx,
        }),
    )
    .await;
    assert_eq!(count_of(&renamed), 1);
    let inside = raw(
        state,
        QUERY_RAW,
        json!({
            "sql": ["SELECT id FROM raw_events WHERE name = ", ""],
            "params": ["renamed"],
            "transactionId": tx,
        }),
    )
    .await;
    assert_eq!(ids(&inside), vec![1]);

    call_rpc_json(
        state,
        TRANSACTION_ROLLBACK,
        json!({ "protocolVersion": PROTOCOL_VERSION, "id": tx }),
    )
    .await;
    let after = raw(
        state,
        QUERY_RAW,
        json!({ "sql": ["SELECT id FROM raw_events WHERE name = ", ""], "params": ["renamed"] }),
    )
    .await;
    assert!(ids(&after).is_empty());

    let batch = call_rpc_json(
        state,
        TRANSACTION_BATCH,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "operations": [
                {
                    "method": EXECUTE_RAW,
                    "params": {
                        "protocolVersion": PROTOCOL_VERSION,
                        "sql": ["UPDATE raw_events SET name = ", " WHERE id = ", ""],
                        "params": ["batched", 2],
                    }
                },
                {
                    "method": QUERY_RAW,
                    "params": {
                        "protocolVersion": PROTOCOL_VERSION,
                        "sql": ["SELECT id FROM raw_events WHERE name = ", ""],
                        "params": ["batched"],
                    }
                }
            ]
        }),
    )
    .await;
    assert_eq!(batch["results"][0], json!({ "count": 1 }));
    assert_eq!(ids(&batch["results"][1]), vec![2]);
}

async fn requests_that_cannot_run_are_refused(state: &EngineState) {
    let (code, message) = raw_error(
        state,
        QUERY_RAW,
        json!({ "sql": ["SELECT ", " + ", ""], "params": [1] }),
    )
    .await;
    assert_eq!(code, ERR_INVALID_REQUEST_PARAMS);
    assert!(
        message.contains("in 3 pieces takes 2 parameters, not 1"),
        "{message}"
    );

    let (code, message) = raw_error(
        state,
        EXECUTE_RAW,
        json!({ "sql": ["SELECT ", ""], "params": [1], "paramTypes": [null, "Date"] }),
    )
    .await;
    assert_eq!(code, ERR_INVALID_REQUEST_PARAMS);
    assert!(
        message.contains("paramTypes names 2 types for 1 params"),
        "{message}"
    );

    for (value, param_type, expected) in [
        (
            json!("yesterday"),
            "DateTime",
            "not a valid DateTime parameter",
        ),
        (json!("not-a-uuid"), "Uuid", "not a valid Uuid parameter"),
        (json!("12,5"), "Decimal", "not a valid Decimal parameter"),
        (json!("2^63"), "BigInt", "not a valid BigInt parameter"),
        (json!("%%%"), "Bytes", "not a valid Bytes parameter"),
        (json!("31/12/2026"), "Date", "not a valid Date value"),
        (json!(12), "Time", "not a valid Time value"),
    ] {
        let (code, message) = raw_error(
            state,
            QUERY_RAW,
            json!({ "sql": ["SELECT ", ""], "params": [value], "paramTypes": [param_type] }),
        )
        .await;
        assert_eq!(code, ERR_INVALID_REQUEST_PARAMS, "{message}");
        assert!(message.contains("parameter 1: "), "{message}");
        assert!(message.contains(expected), "{message}");
    }

    let (code, message) = raw_error(state, QUERY_RAW, json!({ "sql": "SELEC 1" })).await;
    assert_eq!(code, ERR_DATABASE_EXECUTION, "{message}");
    assert!(message.contains("queryRaw: "), "{message}");

    let (code, message) = raw_error(
        state,
        EXECUTE_RAW,
        json!({ "sql": ["UPDATE raw_events SET name = ", ""], "params": ["same"] }),
    )
    .await;
    assert_eq!(code, ERR_UNIQUE_CONSTRAINT, "{message}");
    assert!(message.contains("executeRaw: "), "{message}");
}

async fn run(state: &EngineState, provider: Provider) {
    seed(state).await;
    typed_params_match_what_the_orm_wrote(state, provider).await;
    execute_raw_answers_with_the_rows_affected(state, provider).await;
    raw_statements_join_transactions(state).await;
    requests_that_cannot_run_are_refused(state).await;
    typed_writes_read_back_through_the_orm(state).await;
    untyped_uuid_shaped_strings_stay_text(state).await;
}

#[tokio::test]
async fn sqlite_raw_sql() {
    let (state, _dir) = sqlite_state("raw-sql-e2e", &schema("sqlite")).await;
    run(&state, Provider::Sqlite).await;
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
async fn postgres_raw_sql() {
    let url = std::env::var("NAUTILUS_TEST_POSTGRES_URL")
        .expect("set NAUTILUS_TEST_POSTGRES_URL for the PostgreSQL raw SQL tests");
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
async fn mysql_raw_sql() {
    let url = std::env::var("NAUTILUS_TEST_MYSQL_URL")
        .expect("set NAUTILUS_TEST_MYSQL_URL for the MySQL raw SQL tests");
    on_server(DatabaseProvider::Mysql, "mysql", url, Provider::Mysql).await;
}
