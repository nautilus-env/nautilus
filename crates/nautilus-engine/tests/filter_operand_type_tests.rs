//! Filter operands converted as values of the field or aggregate they are
//! compared with: a number against a text or enum field, a pattern operator
//! on a field that is not text, and a `having` operand of another type are
//! refused instead of reaching the database, where each provider compared
//! them its own way. Writes take text and enum values the same way, in a
//! native PostgreSQL array too.

mod common;

use common::{call_rpc_json, call_rpc_response, parse_ir, sqlite_state};

use nautilus_engine::EngineState;
use nautilus_migrate::{DatabaseProvider, DdlGenerator};
use nautilus_protocol::{
    PROTOCOL_VERSION, QUERY_COUNT, QUERY_CREATE, QUERY_FIND_MANY, QUERY_FIND_UNIQUE,
    QUERY_GROUP_BY, QUERY_UPDATE,
    error::{ERR_INVALID_FILTER, ERR_INVALID_REQUEST_PARAMS},
};
use serde_json::{Value as JsonValue, json};

fn schema(provider: &str) -> String {
    let store = if provider == "postgresql" {
        ""
    } else {
        " @store(json)"
    };
    format!(
        r#"
datasource db {{
  provider = "{provider}"
  url      = env("DATABASE_URL")
}}

enum OtLevel {{
  LOW
  HIGH
}}

model Entry {{
  id     Int            @id
  code   String         @unique
  bucket String
  label  String?
  rank   Int
  flag   Boolean
  level  OtLevel
  price  Decimal(10, 2)
  seen   DateTime
  tags   String[]{store}

  @@map("ot_entries")
}}
"#
    )
}

async fn call(state: &EngineState, method: &str, params: JsonValue) -> JsonValue {
    let mut body = json!({ "protocolVersion": PROTOCOL_VERSION, "model": "Entry" });
    for (key, value) in params.as_object().unwrap() {
        body[key] = value.clone();
    }
    call_rpc_json(state, method, body).await
}

async fn refusal(state: &EngineState, method: &str, params: JsonValue, code: i32) -> String {
    let mut body = json!({ "protocolVersion": PROTOCOL_VERSION, "model": "Entry" });
    for (key, value) in params.as_object().unwrap() {
        body[key] = value.clone();
    }
    let error = call_rpc_response(state, method, body)
        .await
        .error
        .unwrap_or_else(|| panic!("{method} with {params} should be refused"));
    assert_eq!(error.code, code, "{method} {params}: {}", error.message);
    error.message
}

async fn ids(state: &EngineState, filter: JsonValue) -> Vec<i64> {
    let found = call(
        state,
        QUERY_FIND_MANY,
        json!({ "args": { "where": filter, "orderBy": [{ "id": "asc" }] } }),
    )
    .await;
    found["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["ot_entries__id"].as_i64().unwrap())
        .collect()
}

async fn buckets(state: &EngineState, having: JsonValue) -> Vec<String> {
    let groups = call(
        state,
        QUERY_GROUP_BY,
        json!({ "args": {
            "by": ["bucket"],
            "count": { "_all": true },
            "having": having,
            "orderBy": [{ "bucket": "asc" }]
        } }),
    )
    .await;
    groups["data"]
        .as_array()
        .unwrap_or_else(|| panic!("{having}: {groups}"))
        .iter()
        .map(|group| group["bucket"].as_str().unwrap().to_string())
        .collect()
}

async fn seed(state: &EngineState) {
    for row in [
        json!({ "id": 1, "code": "c1", "bucket": "a", "label": "0", "rank": 10, "flag": true,
                "level": "LOW", "price": "10.25", "seen": "2026-01-01T00:00:00Z", "tags": ["t1"] }),
        json!({ "id": 2, "code": "c2", "bucket": "a", "label": "hit", "rank": 20, "flag": false,
                "level": "HIGH", "price": "0.10", "seen": "2026-02-01T00:00:00Z" }),
        json!({ "id": 3, "code": "c3", "bucket": "b", "label": null, "rank": 15, "flag": true,
                "level": "HIGH", "price": "1.00", "seen": "2025-01-01T00:00:00Z" }),
    ] {
        call(state, QUERY_CREATE, json!({ "data": row })).await;
    }
}

async fn run(state: &EngineState) {
    seed(state).await;

    for (method, params, expected) in [
        (
            QUERY_FIND_MANY,
            json!({ "args": { "where": { "label": 0 } } }),
            "0 is not a valid String value",
        ),
        (
            QUERY_FIND_MANY,
            json!({ "args": { "where": { "label": { "gt": 0 } } } }),
            "0 is not a valid String value",
        ),
        (
            QUERY_FIND_MANY,
            json!({ "args": { "where": { "label": { "in": ["hit", 0] } } } }),
            "0 is not a valid String value",
        ),
        (
            QUERY_FIND_MANY,
            json!({ "args": { "where": { "label": true } } }),
            "true is not a valid String value",
        ),
        (
            QUERY_FIND_MANY,
            json!({ "args": { "where": { "level": 1 } } }),
            "1 is not a valid OtLevel value",
        ),
        (
            QUERY_FIND_MANY,
            json!({ "args": { "cursor": { "code": 1 }, "orderBy": [{ "code": "asc" }] } }),
            "1 is not a valid String value",
        ),
        (
            QUERY_FIND_UNIQUE,
            json!({ "filter": { "code": 1 } }),
            "1 is not a valid String value",
        ),
        (
            QUERY_COUNT,
            json!({ "args": { "where": { "label": 0 } } }),
            "0 is not a valid String value",
        ),
        (
            QUERY_CREATE,
            json!({ "data": { "id": 4, "code": "c4", "bucket": "c", "label": 5, "rank": 1,
                              "flag": true, "level": "LOW", "price": "1",
                              "seen": "2026-01-01T00:00:00Z" } }),
            "5 is not a valid String value",
        ),
        (
            QUERY_CREATE,
            json!({ "data": { "id": 4, "code": "c4", "bucket": "c", "rank": 1, "flag": true,
                              "level": 5, "price": "1", "seen": "2026-01-01T00:00:00Z" } }),
            "5 is not a valid OtLevel value",
        ),
        (
            QUERY_CREATE,
            json!({ "data": { "id": 4, "code": "c4", "bucket": "c", "rank": 1, "flag": true,
                              "level": "LOW", "price": "1", "seen": "2026-01-01T00:00:00Z",
                              "tags": ["a", 5] } }),
            "5 is not a valid",
        ),
        (
            QUERY_UPDATE,
            json!({ "filter": { "id": 1 }, "data": { "tags": { "push": 5 } } }),
            "5 is not a valid",
        ),
    ] {
        let message = refusal(state, method, params.clone(), ERR_INVALID_REQUEST_PARAMS).await;
        assert!(message.contains(expected), "{params}: {message}");
    }
    assert_eq!(ids(state, json!({ "id": { "gt": 0 } })).await, [1, 2, 3]);
    assert_eq!(ids(state, json!({ "tags": { "has": "t1" } })).await, [1]);
    assert_eq!(ids(state, json!({ "label": "0" })).await, [1]);
    assert_eq!(ids(state, json!({ "label": { "gt": "a" } })).await, [2]);

    for (field, operator, operand) in [
        ("rank", "contains", "1"),
        ("flag", "startsWith", "t"),
        ("level", "contains", "LO"),
        ("seen", "endsWith", "Z"),
        ("price", "like", "1%"),
    ] {
        let params = json!({ "args": { "where": { field: { operator: operand } } } });
        let message = refusal(state, QUERY_FIND_MANY, params, ERR_INVALID_FILTER).await;
        assert!(
            message.contains(&format!("'{operator}' is only supported on String fields")),
            "{field} {operator}: {message}"
        );
    }
    assert_eq!(
        ids(state, json!({ "label": { "contains": "i" } })).await,
        [2]
    );
    assert_eq!(
        ids(state, json!({ "code": { "startsWith": "c" } })).await,
        [1, 2, 3]
    );

    for (having, expected) in [
        (
            json!({ "_sum": { "rank": { "gt": "x" } } }),
            "\"x\" is not a valid BigInt value",
        ),
        (
            json!({ "rank": { "_sum": { "lt": "x" } } }),
            "\"x\" is not a valid BigInt value",
        ),
        (
            json!({ "_count": { "_all": { "gt": "1" } } }),
            "\"1\" is not a valid BigInt value",
        ),
        (
            json!({ "_avg": { "rank": { "gt": "15" } } }),
            "\"15\" is not a valid Float value",
        ),
        (
            json!({ "_max": { "seen": { "gt": 5 } } }),
            "is not a valid DateTime value",
        ),
        (
            json!({ "_avg": { "price": { "gt": true } } }),
            "true is not a valid Decimal value",
        ),
    ] {
        let params = json!({ "args": {
            "by": ["bucket"],
            "count": { "_all": true },
            "having": having
        } });
        let message = refusal(state, QUERY_GROUP_BY, params, ERR_INVALID_REQUEST_PARAMS).await;
        assert!(message.contains(expected), "{having}: {message}");
    }
    let params = json!({ "args": {
        "by": ["bucket"],
        "count": { "_all": true },
        "having": { "_count": { "_all": { "contains": "1" } } }
    } });
    refusal(state, QUERY_GROUP_BY, params, ERR_INVALID_FILTER).await;

    for (having, expected) in [
        (json!({ "_sum": { "rank": { "gt": 25 } } }), vec!["a"]),
        (json!({ "rank": { "_sum": { "lte": 15 } } }), vec!["b"]),
        (json!({ "_count": { "_all": { "gt": 1 } } }), vec!["a"]),
        (
            json!({ "_avg": { "rank": { "lt": 15.5 } } }),
            vec!["a", "b"],
        ),
        (json!({ "_avg": { "price": { "gt": "1" } } }), vec!["a"]),
        (json!({ "_avg": { "price": { "gt": 1 } } }), vec!["a"]),
        (json!({ "_max": { "price": { "lt": "5.5" } } }), vec!["b"]),
        (json!({ "_sum": { "price": { "gt": "10" } } }), vec!["a"]),
        (
            json!({ "_max": { "seen": { "gt": "2025-06-01T00:00:00Z" } } }),
            vec!["a"],
        ),
        (
            json!({ "_min": { "code": { "startsWith": "c3" } } }),
            vec!["b"],
        ),
    ] {
        assert_eq!(buckets(state, having.clone()).await, expected, "{having}");
    }
}

#[tokio::test]
async fn sqlite_converts_filter_operands_as_the_values_they_are_compared_with() {
    let (state, _dir) = sqlite_state("operand-types", &schema("sqlite")).await;
    run(&state).await;
}

async fn on_server(provider: DatabaseProvider, schema_provider: &str, url: String) {
    let drop = || {
        let mut statements = vec![if schema_provider == "mysql" {
            "DROP TABLE IF EXISTS `ot_entries`".to_string()
        } else {
            "DROP TABLE IF EXISTS \"ot_entries\"".to_string()
        }];
        if provider == DatabaseProvider::Postgres {
            statements.push("DROP TYPE IF EXISTS \"otlevel\"".to_string());
        }
        statements
    };
    let ir = parse_ir(&schema(schema_provider));
    let state = EngineState::new(ir.clone(), url, None).await.unwrap();
    state.execute_ddl_sql(drop()).await.unwrap();
    let ddl = DdlGenerator::new(provider)
        .generate_create_tables(&ir)
        .unwrap();
    state.execute_ddl_sql(ddl).await.unwrap();
    run(&state).await;
    state.execute_ddl_sql(drop()).await.unwrap();
}

#[tokio::test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
async fn postgres_converts_filter_operands_as_the_values_they_are_compared_with() {
    let url = std::env::var("NAUTILUS_TEST_POSTGRES_URL")
        .expect("set NAUTILUS_TEST_POSTGRES_URL for the PostgreSQL tests");
    on_server(DatabaseProvider::Postgres, "postgresql", url).await;
}

#[tokio::test]
#[ignore = "requires MySQL; set NAUTILUS_TEST_MYSQL_URL"]
async fn mysql_converts_filter_operands_as_the_values_they_are_compared_with() {
    let url = std::env::var("NAUTILUS_TEST_MYSQL_URL")
        .expect("set NAUTILUS_TEST_MYSQL_URL for the MySQL tests");
    on_server(DatabaseProvider::Mysql, "mysql", url).await;
}
