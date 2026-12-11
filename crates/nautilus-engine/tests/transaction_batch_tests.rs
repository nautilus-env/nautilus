mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{call_rpc_json, sqlite_state};
use nautilus_dialect::Sql;
use nautilus_engine::{EngineState, handlers};
use nautilus_protocol::{
    PROTOCOL_VERSION, QUERY_CREATE, QUERY_FIND_MANY, QUERY_FIND_UNIQUE_OR_THROW, QUERY_RAW,
    RpcError, RpcId, RpcRequest, TRANSACTION_BATCH, TRANSACTION_COMMIT, TRANSACTION_ROLLBACK,
    TRANSACTION_START,
    error::{
        ERR_INVALID_FILTER, ERR_INVALID_REQUEST_PARAMS, ERR_RECORD_NOT_FOUND,
        ERR_UNIQUE_CONSTRAINT, ERR_UNSUPPORTED_PROTOCOL_VERSION,
    },
};
use serde_json::json;
use tokio::sync::mpsc;

fn schema_source() -> &'static str {
    r#"
datasource db {
  provider = "sqlite"
  url      = "sqlite::memory:"
}

model User {
  id    Int    @id @default(autoincrement())
  email String @unique
  name  String
}
"#
}

async fn count_users(state: &EngineState) -> usize {
    let sql = Sql::new(r#"SELECT "id" FROM "User""#.to_string(), vec![]);
    state
        .execute_query_on(&sql, "count users", None)
        .await
        .expect("count query should succeed")
        .len()
}

async fn transaction_batch_response(
    state: &EngineState,
    operations: serde_json::Value,
) -> nautilus_protocol::RpcResponse {
    let (tx, _rx) = mpsc::channel(4);
    handlers::handle_request(
        state,
        RpcRequest {
            jsonrpc: "2.0".to_string(),
            id: Some(RpcId::Number(1)),
            method: TRANSACTION_BATCH.to_string(),
            params: serde_json::value::to_raw_value(&json!({
                "protocolVersion": PROTOCOL_VERSION,
                "operations": operations,
            }))
            .expect("params should serialize"),
            trace_context: None,
        },
        tx,
    )
    .await
}

fn assert_batch_error_context(error: &RpcError, index: usize, method: &str) {
    let data = error
        .data
        .as_ref()
        .expect("transaction.batch failures should include error.data");
    assert_eq!(data["batchOperationIndex"], index);
    assert_eq!(data["batchOperationMethod"], method);
    assert_eq!(data["cause"]["code"], error.code);
    assert_eq!(data["cause"]["message"], error.message);
}

#[tokio::test]
async fn transaction_batch_preserves_invalid_filter_error_code_and_context() {
    let (state, temp_dir) = sqlite_state("transaction-batch-tests", schema_source()).await;

    let response = transaction_batch_response(
        &state,
        json!([
            {
                "method": QUERY_FIND_MANY,
                "params": {
                    "protocolVersion": PROTOCOL_VERSION,
                    "model": "User",
                    "args": {
                        "where": true
                    }
                }
            }
        ]),
    )
    .await;

    let error = response.error.expect("batch should fail");
    assert_eq!(error.code, ERR_INVALID_FILTER);
    assert_batch_error_context(&error, 0, QUERY_FIND_MANY);

    drop(state);
    drop(temp_dir);
}

#[tokio::test]
async fn transaction_batch_preserves_record_not_found_error_code_and_context() {
    let (state, temp_dir) = sqlite_state("transaction-batch-tests", schema_source()).await;

    let response = transaction_batch_response(
        &state,
        json!([
            {
                "method": QUERY_FIND_UNIQUE_OR_THROW,
                "params": {
                    "protocolVersion": PROTOCOL_VERSION,
                    "model": "User",
                    "filter": {
                        "id": 999
                    }
                }
            }
        ]),
    )
    .await;

    let error = response.error.expect("batch should fail");
    assert_eq!(error.code, ERR_RECORD_NOT_FOUND);
    assert_batch_error_context(&error, 0, QUERY_FIND_UNIQUE_OR_THROW);

    drop(state);
    drop(temp_dir);
}

fn create_user_op(email: &str) -> serde_json::Value {
    json!({
        "method": QUERY_CREATE,
        "params": {
            "protocolVersion": PROTOCOL_VERSION,
            "model": "User",
            "data": { "email": email, "name": "Someone" }
        }
    })
}

#[tokio::test]
async fn cancelling_a_batch_releases_its_transaction() {
    let (state, _dir) = sqlite_state("cancelled-batch", schema_source()).await;
    let state = Arc::new(state);

    let task_state = Arc::clone(&state);
    // A cancelled SQLite statement runs to completion before the rollback, so the
    // query must end well inside the 5 s busy timeout of the insert below, even on
    // a slow runner with the debug build of SQLite.
    let task = tokio::spawn(async move {
        transaction_batch_response(
            &task_state,
            json!([
                create_user_op("cancelled@example.com"),
                {
                    "method": QUERY_RAW,
                    "params": {
                        "protocolVersion": PROTOCOL_VERSION,
                        "sql": "WITH RECURSIVE cnt(x) AS (SELECT 0 UNION ALL SELECT x + 1 FROM cnt WHERE x < 500000) SELECT MAX(x) AS value FROM cnt"
                    }
                }
            ]),
        )
        .await
    });
    let active_transactions = || async {
        call_rpc_json(
            &state,
            "engine.metrics",
            json!({"protocolVersion": PROTOCOL_VERSION}),
        )
        .await["activeTransactions"]
            .as_u64()
            .unwrap()
    };
    tokio::time::timeout(Duration::from_secs(2), async {
        while active_transactions().await != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("batch should start");

    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_eq!(active_transactions().await, 0);
    let insert = Sql::new(
        r#"INSERT INTO "User" ("email", "name") VALUES ('after@example.com', 'After')"#,
        vec![],
    );
    state
        .execute_affected_on(&insert, "insert after the cancelled batch", None)
        .await
        .expect("the cancelled batch should give its write lock back");
    assert_eq!(count_users(&state).await, 1);
}

#[tokio::test]
async fn concurrent_batches_that_read_before_writing_all_commit() {
    let (state, _dir) = sqlite_state("concurrent-batches", schema_source()).await;
    let batch = |email: String| {
        json!([
            {
                "method": QUERY_FIND_MANY,
                "params": {
                    "protocolVersion": PROTOCOL_VERSION,
                    "model": "User",
                    "args": { "where": { "email": email } }
                }
            },
            create_user_op(&email)
        ])
    };

    let responses = futures::future::join_all(
        (0..10).map(|i| transaction_batch_response(&state, batch(format!("u{i}@example.com")))),
    )
    .await;

    for response in responses {
        assert!(response.error.is_none(), "{:?}", response.error);
    }
    assert_eq!(count_users(&state).await, 10);
}

#[tokio::test]
async fn transaction_batch_returns_each_result_as_plain_json() {
    let (state, temp_dir) = sqlite_state("transaction-batch-tests", schema_source()).await;

    let response = transaction_batch_response(
        &state,
        json!([
            create_user_op("a@example.com"),
            create_user_op("b@example.com")
        ]),
    )
    .await;

    let result = response.result.expect("batch should succeed");
    let text = std::str::from_utf8(result.as_bytes()).expect("batch result should be UTF-8");
    // On the text: serde_json silently unwraps the RawValue wrapper that other clients receive.
    assert!(
        !text.contains("$serde_json::private::RawValue"),
        "batch results must be written as plain JSON: {text}"
    );
    let body = common::keyed_result(
        serde_json::from_slice(result.as_bytes()).expect("batch result should be JSON"),
    );
    let results = body["results"]
        .as_array()
        .expect("batch result should hold a results array");
    assert_eq!(results.len(), 2);
    for (index, result) in results.iter().enumerate() {
        assert_eq!(result["count"], 1, "result {index}: {result}");
        assert_eq!(
            result["data"][0]["User__name"], "Someone",
            "result {index}: {result}"
        );
    }
    assert_eq!(count_users(&state).await, 2);

    drop(state);
    drop(temp_dir);
}

#[tokio::test]
async fn transaction_batch_refuses_operations_outside_the_query_methods() {
    let (state, temp_dir) = sqlite_state("transaction-batch-tests", schema_source()).await;

    for method in [TRANSACTION_START, TRANSACTION_BATCH, "engine.metrics"] {
        let response = transaction_batch_response(
            &state,
            json!([
                create_user_op("a@example.com"),
                { "method": method, "params": { "protocolVersion": PROTOCOL_VERSION } }
            ]),
        )
        .await;

        let error = response.error.expect("batch should be refused");
        assert_eq!(error.code, ERR_INVALID_REQUEST_PARAMS, "{method}");
        assert!(
            error.message.contains(method),
            "{method}: {}",
            error.message
        );
    }

    assert_eq!(count_users(&state).await, 0);

    drop(state);
    drop(temp_dir);
}

#[tokio::test]
async fn transaction_batch_refuses_params_that_cannot_carry_the_transaction() {
    let (state, temp_dir) = sqlite_state("transaction-batch-tests", schema_source()).await;

    let response = transaction_batch_response(
        &state,
        json!([{ "method": QUERY_CREATE, "params": [PROTOCOL_VERSION, "User"] }]),
    )
    .await;

    let error = response.error.expect("batch should be refused");
    assert_eq!(error.code, ERR_INVALID_REQUEST_PARAMS);
    assert!(
        error.data.is_none(),
        "unexpected operation context: {error:?}"
    );

    drop(state);
    drop(temp_dir);
}

#[tokio::test]
async fn transaction_methods_check_the_protocol_version() {
    let (state, temp_dir) = sqlite_state("transaction-batch-tests", schema_source()).await;

    for (method, params) in [
        (TRANSACTION_START, json!({ "protocolVersion": 999 })),
        (
            TRANSACTION_COMMIT,
            json!({ "protocolVersion": 999, "id": "x" }),
        ),
        (
            TRANSACTION_ROLLBACK,
            json!({ "protocolVersion": 999, "id": "x" }),
        ),
        (
            TRANSACTION_BATCH,
            json!({ "protocolVersion": 999, "operations": [] }),
        ),
    ] {
        let (tx, _rx) = mpsc::channel(4);
        let response = handlers::handle_request(
            &state,
            RpcRequest {
                jsonrpc: "2.0".to_string(),
                id: Some(RpcId::Number(1)),
                method: method.to_string(),
                params: serde_json::value::to_raw_value(&params).expect("params should serialize"),
                trace_context: None,
            },
            tx,
        )
        .await;

        let error = response
            .error
            .expect("an unknown protocol version should be refused");
        assert_eq!(error.code, ERR_UNSUPPORTED_PROTOCOL_VERSION, "{method}");
    }

    drop(state);
    drop(temp_dir);
}

#[tokio::test]
async fn transaction_batch_preserves_constraint_error_code_and_rolls_back() {
    let (state, temp_dir) = sqlite_state("transaction-batch-tests", schema_source()).await;

    let response = transaction_batch_response(
        &state,
        json!([
            {
                "method": QUERY_CREATE,
                "params": {
                    "protocolVersion": PROTOCOL_VERSION,
                    "model": "User",
                    "data": {
                        "email": "alice@example.com",
                        "name": "Alice"
                    }
                }
            },
            {
                "method": QUERY_CREATE,
                "params": {
                    "protocolVersion": PROTOCOL_VERSION,
                    "model": "User",
                    "data": {
                        "email": "alice@example.com",
                        "name": "Duplicate"
                    }
                }
            }
        ]),
    )
    .await;

    let error = response.error.expect("batch should fail");
    assert_eq!(error.code, ERR_UNIQUE_CONSTRAINT);
    assert_batch_error_context(&error, 1, QUERY_CREATE);
    assert_eq!(count_users(&state).await, 0);

    drop(state);
    drop(temp_dir);
}
