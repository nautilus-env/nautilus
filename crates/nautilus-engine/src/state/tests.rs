//! Transaction lifetime, plan-cache and statement-execution tests that need
//! a real SQLite-backed [`EngineState`].

use std::fs;
use std::sync::Arc;
use std::time::Duration;

use nautilus_connector::{Client, TransactionExecutor};
use nautilus_core::Value;
use nautilus_dialect::{Sql, SqliteDialect};
use nautilus_migrate::{DatabaseProvider, DdlGenerator};
use nautilus_protocol::ProtocolError;
use nautilus_schema::ir::SchemaIr;
use nautilus_schema::validate_schema_source;
use tempfile::TempDir;

use super::{DatabaseClient, EngineState};

fn parse_ir(source: &str) -> SchemaIr {
    validate_schema_source(source)
        .expect("validation failed")
        .ir
}

fn test_db_url() -> (String, TempDir) {
    let dir = tempfile::Builder::new()
        .prefix("transaction-timeout-state-tests")
        .tempdir()
        .expect("failed to create sqlite test directory");

    let path = dir.path().join("test.db");
    fs::File::create(&path).expect("failed to create sqlite test file");
    let url = format!("sqlite:///{}", path.to_string_lossy().replace('\\', "/"));
    (url, dir)
}

async fn sqlite_state(schema_source: &str) -> (EngineState, TempDir) {
    let schema = parse_ir(schema_source);
    let (database_url, temp_dir) = test_db_url();
    let state = EngineState::new(schema.clone(), database_url, None)
        .await
        .expect("failed to create engine state");

    let ddl = DdlGenerator::new(DatabaseProvider::Sqlite)
        .generate_create_tables(&schema)
        .expect("failed to build ddl");
    state
        .execute_ddl_sql(ddl)
        .await
        .expect("failed to apply ddl");

    (state, temp_dir)
}

fn schema_source() -> &'static str {
    r#"
datasource db {
  provider = "sqlite"
  url      = "sqlite::memory:"
}

model User {
  id   Int    @id @default(autoincrement())
  name String @unique
}
"#
}

fn insert_user_sql(name: &str) -> Sql {
    Sql::new(
        r#"INSERT INTO "User" ("name") VALUES (?)"#.to_string(),
        vec![Value::String(name.to_string())],
    )
}

fn long_running_sql(iterations: usize) -> Sql {
    Sql::new(
        format!(
            "WITH RECURSIVE cnt(x) AS (SELECT 0 UNION ALL SELECT x + 1 FROM cnt WHERE x < {iterations}) SELECT MAX(x) AS value FROM cnt"
        ),
        vec![],
    )
}

async fn count_users(state: &EngineState) -> usize {
    let sql = Sql::new(r#"SELECT "id" FROM "User""#.to_string(), vec![]);
    state
        .execute_query_on(&sql, "count users", None)
        .await
        .expect("count query should succeed")
        .len()
}

#[tokio::test]
async fn concurrent_atomic_operations_use_non_overlapping_savepoints() {
    let (state, _dir) = sqlite_state(schema_source()).await;
    let state = &state;
    let id = "parallel-savepoints";
    state
        .begin_transaction(id.into(), Duration::from_secs(5), None)
        .await
        .unwrap();
    let first_entered = &tokio::sync::Notify::new();
    let second_entered = &tokio::sync::Notify::new();
    let (first, second) = tokio::join!(
        state.atomically(Some(id), |tx| async move {
            state
                .execute_affected_on(&insert_user_sql("Alice"), "insert user", Some(&tx))
                .await?;
            first_entered.notify_one();
            assert!(
                tokio::time::timeout(Duration::from_millis(100), second_entered.notified())
                    .await
                    .is_err()
            );
            Ok(())
        }),
        async {
            first_entered.notified().await;
            state
                .atomically(Some(id), |tx| async move {
                    second_entered.notify_one();
                    state
                        .execute_affected_on(&insert_user_sql("Bob"), "insert user", Some(&tx))
                        .await?;
                    state
                        .execute_affected_on(&insert_user_sql("Alice"), "insert user", Some(&tx))
                        .await?;
                    Ok(())
                })
                .await
        },
    );
    first.unwrap();
    assert!(matches!(
        second,
        Err(ProtocolError::UniqueConstraintViolation(_))
    ));
    state.commit_transaction(id).await.unwrap();
    assert_eq!(count_users(state).await, 1);
}

#[tokio::test]
async fn cancelled_atomic_operation_is_rolled_back_before_the_next_statement() {
    let (state, _dir) = sqlite_state(schema_source()).await;
    let state = &state;
    let id = "cancelled-savepoint";
    state
        .begin_transaction(id.into(), Duration::from_secs(5), None)
        .await
        .unwrap();
    let inserted = &tokio::sync::Notify::new();
    let mut operation = Box::pin(state.atomically(Some(id), |tx| async move {
        state
            .execute_affected_on(&insert_user_sql("Alice"), "insert user", Some(&tx))
            .await?;
        inserted.notify_one();
        std::future::pending::<Result<(), ProtocolError>>().await
    }));
    tokio::select! {
        _ = inserted.notified() => {}
        result = &mut operation => panic!("expected a pending operation, got {result:?}"),
    }
    drop(operation);
    state
        .execute_affected_on(&insert_user_sql("Alice"), "insert user again", Some(id))
        .await
        .unwrap();
    state.commit_transaction(id).await.unwrap();
    assert_eq!(count_users(state).await, 1);
}

#[tokio::test]
async fn cancelled_implicit_transaction_leaves_the_registry_and_rolls_back() {
    let (state, temp_dir) = sqlite_state(schema_source()).await;
    let state = Arc::new(state);
    let (inserted_tx, inserted_rx) = tokio::sync::oneshot::channel();

    let task_state = Arc::clone(&state);
    let task = tokio::spawn(async move {
        let state = &*task_state;
        state
            .in_transaction(None, |tx| async move {
                state
                    .execute_affected_on(&insert_user_sql("Alice"), "insert user", Some(&tx))
                    .await?;
                let _ = inserted_tx.send(());
                std::future::pending::<Result<(), ProtocolError>>().await
            })
            .await
    });

    inserted_rx
        .await
        .expect("the insert should run before the cancel");
    let registry = state.transactions.lock().await;
    assert_eq!(registry.len(), 1);
    task.abort();
    let _ = task.await;
    drop(registry);

    tokio::time::timeout(Duration::from_secs(2), async {
        while state.metrics_snapshot(false).await.active_transactions != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the abandoned implicit transaction must not wait for the reaper");
    assert_eq!(count_users(&state).await, 0);

    drop(state);
    drop(temp_dir);
}

#[tokio::test]
async fn implicit_transaction_outlives_any_deadline() {
    let (state, _dir) = sqlite_state(schema_source()).await;
    let state = &state;
    state
        .in_transaction(None, |tx| async move {
            state
                .execute_affected_on(&insert_user_sql("Alice"), "insert user", Some(&tx))
                .await?;
            let started_long_ago = std::time::Instant::now()
                .checked_sub(Duration::from_secs(60))
                .expect("the clock should be past one minute");
            state
                .transactions
                .lock()
                .await
                .get_mut(&tx)
                .expect("the implicit transaction should be registered")
                .created_at = started_long_ago;
            state.reap_expired_transactions().await;
            state
                .execute_affected_on(&insert_user_sql("Bob"), "insert user", Some(&tx))
                .await?;
            Ok(())
        })
        .await
        .expect("a long implicit transaction should commit");
    assert_eq!(count_users(state).await, 2);
}

#[tokio::test]
async fn commit_after_timeout_returns_timeout_and_rolls_back() {
    let (state, temp_dir) = sqlite_state(schema_source()).await;
    let tx_id = "commit-timeout".to_string();

    state
        .begin_transaction(tx_id.clone(), Duration::from_millis(10), None)
        .await
        .expect("transaction should start");
    state
        .execute_affected_on(&insert_user_sql("Alice"), "insert user", Some(&tx_id))
        .await
        .expect("insert inside tx should succeed");

    tokio::time::sleep(Duration::from_millis(30)).await;

    let err = state
        .commit_transaction(&tx_id)
        .await
        .expect_err("commit should time out");
    assert!(matches!(err, ProtocolError::TransactionTimeout(_)));
    assert_eq!(count_users(&state).await, 0);

    let lookup_err = state
        .commit_transaction(&tx_id)
        .await
        .expect_err("late commit should keep surfacing timeout");
    assert!(matches!(lookup_err, ProtocolError::TransactionTimeout(_)));

    drop(state);
    drop(temp_dir);
}

#[tokio::test]
async fn rollback_after_timeout_returns_timeout() {
    let (state, temp_dir) = sqlite_state(schema_source()).await;
    let tx_id = "rollback-timeout".to_string();

    state
        .begin_transaction(tx_id.clone(), Duration::from_millis(10), None)
        .await
        .expect("transaction should start");

    tokio::time::sleep(Duration::from_millis(30)).await;

    let err = state
        .rollback_transaction(&tx_id)
        .await
        .expect_err("rollback should time out");
    assert!(matches!(err, ProtocolError::TransactionTimeout(_)));

    let lookup_err = state
        .rollback_transaction(&tx_id)
        .await
        .expect_err("late rollback should keep surfacing timeout");
    assert!(matches!(lookup_err, ProtocolError::TransactionTimeout(_)));

    drop(state);
    drop(temp_dir);
}

#[tokio::test]
async fn reaping_idle_transactions_rolls_back_uncommitted_changes() {
    let (state, temp_dir) = sqlite_state(schema_source()).await;
    let tx_id = "idle-timeout".to_string();

    state
        .begin_transaction(tx_id.clone(), Duration::from_millis(10), None)
        .await
        .expect("transaction should start");
    state
        .execute_affected_on(&insert_user_sql("Bob"), "insert user", Some(&tx_id))
        .await
        .expect("insert inside tx should succeed");

    tokio::time::sleep(Duration::from_millis(30)).await;
    state.reap_expired_transactions().await;

    assert_eq!(count_users(&state).await, 0);
    let err = state
        .execute_affected_on(&insert_user_sql("Carol"), "insert user", Some(&tx_id))
        .await
        .expect_err("expired tx should now reject further work");
    assert!(matches!(err, ProtocolError::TransactionTimeout(_)));

    drop(state);
    drop(temp_dir);
}

#[tokio::test]
async fn registered_external_transaction_exposes_uncommitted_rows_to_engine_queries() {
    let (state, temp_dir) = sqlite_state(schema_source()).await;

    let tx_client = match state.client() {
        DatabaseClient::Sqlite(client) => {
            let sqlx_tx = client
                .executor()
                .pool()
                .begin()
                .await
                .expect("sqlite transaction should start");
            let tx_exec = TransactionExecutor::sqlite(sqlx_tx);
            Client::new(SqliteDialect, tx_exec)
        }
        _ => panic!("expected sqlite engine state"),
    };

    let tx_id = "external-tx".to_string();
    state
        .register_external_transaction(tx_id.clone(), tx_client.clone(), Duration::from_secs(5))
        .await;

    state
        .execute_affected_on(&insert_user_sql("Dora"), "insert user", Some(&tx_id))
        .await
        .expect("engine should execute writes on registered external transaction");

    let rows = state
        .execute_query_on(
            &Sql::new(r#"SELECT "name" FROM "User""#.to_string(), vec![]),
            "select users in tx",
            Some(&tx_id),
        )
        .await
        .expect("engine should read uncommitted rows on registered external transaction");
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].get("name"),
        Some(&Value::String("Dora".to_string())),
    );
    assert_eq!(count_users(&state).await, 0);

    state.unregister_external_transaction(&tx_id).await;
    tx_client
        .executor()
        .rollback()
        .await
        .expect("rollback should succeed");

    drop(state);
    drop(temp_dir);
}

#[tokio::test]
async fn long_running_transaction_query_does_not_hold_the_registry() {
    let (state, temp_dir) = sqlite_state(schema_source()).await;
    let state = Arc::new(state);
    let tx_id = "long-query".to_string();

    state
        .begin_transaction(tx_id.clone(), Duration::from_secs(30), None)
        .await
        .expect("transaction should start");

    let query_state = Arc::clone(&state);
    let query_tx_id = tx_id.clone();
    let long_query = tokio::spawn(async move {
        query_state
            .execute_query_on(
                &long_running_sql(5_000_000),
                "long-running transaction query",
                Some(&query_tx_id),
            )
            .await
    });

    tokio::time::sleep(Duration::from_millis(20)).await;

    let snapshot = tokio::time::timeout(Duration::from_millis(100), state.metrics_snapshot(false))
        .await
        .expect("the transaction registry should not wait on a transaction's query");
    assert_eq!(snapshot.active_transactions, 1);

    let rows = long_query
        .await
        .expect("long query task should join")
        .expect("long query should succeed");
    assert_eq!(rows.len(), 1);

    state
        .rollback_transaction(&tx_id)
        .await
        .expect("long-query transaction rollback should succeed");

    drop(state);
    drop(temp_dir);
}

#[tokio::test]
async fn find_unique_typed_caches_simple_eq_plans_per_shape() {
    use nautilus_core::{Expr, FindUniqueArgs};

    let (state, temp_dir) = sqlite_state(schema_source()).await;
    for name in ["Alice", "Bob"] {
        state
            .execute_affected_on(&insert_user_sql(name), "insert user", None)
            .await
            .expect("seed insert should succeed");
    }

    assert_eq!(state.plan_cache().find_unique_len(), 0);

    let by_id_args =
        FindUniqueArgs::new(Expr::qualified_column("User", "id").eq(Expr::param(Value::I64(1))));
    let rows = crate::handlers::handle_find_unique_typed(&state, "User", &by_id_args, None)
        .await
        .expect("first findUnique should succeed");
    assert_eq!(rows.len(), 1);
    assert_eq!(state.plan_cache().find_unique_len(), 1);

    let by_id_other =
        FindUniqueArgs::new(Expr::qualified_column("User", "id").eq(Expr::param(Value::I64(2))));
    let rows = crate::handlers::handle_find_unique_typed(&state, "User", &by_id_other, None)
        .await
        .expect("second findUnique should reuse the cached plan");
    assert_eq!(rows.len(), 1);
    assert_eq!(
        state.plan_cache().find_unique_len(),
        1,
        "identical filter shape should not grow the cache",
    );

    let by_name_args = FindUniqueArgs::new(
        Expr::qualified_column("User", "name").eq(Expr::param(Value::String("Alice".to_string()))),
    );
    let rows = crate::handlers::handle_find_unique_typed(&state, "User", &by_name_args, None)
        .await
        .expect("differently shaped findUnique should also succeed");
    assert_eq!(rows.len(), 1);
    assert_eq!(state.plan_cache().find_unique_len(), 2);

    for (filter, label) in [
        (
            Expr::qualified_column("User", "id").gt(Expr::param(Value::I64(0))),
            "an operator",
        ),
        (
            Expr::qualified_column("User", "id").eq(Expr::param(Value::Null)),
            "a NULL",
        ),
        (
            Expr::qualified_column("User", "id")
                .eq(Expr::param(Value::I64(1)))
                .and(Expr::qualified_column("User", "name").eq(Expr::param("Alice"))),
            "more fields than a constraint",
        ),
    ] {
        let error = crate::handlers::handle_find_unique_typed(
            &state,
            "User",
            &FindUniqueArgs::new(filter),
            None,
        )
        .await
        .expect_err(label);
        assert!(
            error.to_string().contains("findUnique where"),
            "{label}: {error}"
        );
    }
    assert_eq!(state.plan_cache().find_unique_len(), 2);

    drop(state);
    drop(temp_dir);
}

#[tokio::test]
async fn find_many_typed_caches_parametric_plans_per_shape() {
    use nautilus_core::{Expr, FindManyArgs};

    let (state, temp_dir) = sqlite_state(schema_source()).await;
    for name in ["Alice", "Bob", "Cara"] {
        state
            .execute_affected_on(&insert_user_sql(name), "insert user", None)
            .await
            .expect("seed insert should succeed");
    }

    assert_eq!(state.plan_cache().find_many_len(), 0);

    let first = FindManyArgs {
        where_: Some(Expr::qualified_column("User", "id").gt(Expr::param(Value::I64(0)))),
        take: Some(2),
        ..Default::default()
    };
    let rows = crate::handlers::handle_find_many_typed(&state, "User", &first, None)
        .await
        .expect("first findMany should succeed");
    assert_eq!(rows.len(), 2);
    assert_eq!(state.plan_cache().find_many_len(), 1);

    let other_value = FindManyArgs {
        where_: Some(Expr::qualified_column("User", "id").gt(Expr::param(Value::I64(2)))),
        take: Some(2),
        ..Default::default()
    };
    let rows = crate::handlers::handle_find_many_typed(&state, "User", &other_value, None)
        .await
        .expect("second findMany should reuse the cached plan");
    assert_eq!(
        rows.len(),
        1,
        "replayed plan must bind the fresh parameter value"
    );
    assert_eq!(state.plan_cache().find_many_len(), 1);

    let other_take = FindManyArgs {
        where_: Some(Expr::qualified_column("User", "id").gt(Expr::param(Value::I64(0)))),
        take: Some(1),
        ..Default::default()
    };
    let rows = crate::handlers::handle_find_many_typed(&state, "User", &other_take, None)
        .await
        .expect("different take should also succeed");
    assert_eq!(rows.len(), 1);
    assert_eq!(state.plan_cache().find_many_len(), 2);

    let in_list = FindManyArgs {
        where_: Some(
            Expr::qualified_column("User", "id")
                .in_list(vec![Expr::param(Value::I64(1)), Expr::param(Value::I64(2))]),
        ),
        ..Default::default()
    };
    let rows = crate::handlers::handle_find_many_typed(&state, "User", &in_list, None)
        .await
        .expect("non-cacheable filter should still execute");
    assert_eq!(rows.len(), 2);
    assert_eq!(state.plan_cache().find_many_len(), 2);

    drop(state);
    drop(temp_dir);
}

#[tokio::test]
async fn every_page_of_a_listing_shares_one_cached_plan() {
    use nautilus_core::{ColumnRef, FindManyArgs, OrderBy};

    let (state, temp_dir) = sqlite_state(schema_source()).await;
    let names = ["Alice", "Bob", "Cara", "Dan", "Eve"];
    for name in names {
        state
            .execute_affected_on(&insert_user_sql(name), "insert user", None)
            .await
            .expect("seed insert should succeed");
    }

    let page = |skip: Option<u32>| FindManyArgs {
        order_by: vec![OrderBy::asc(ColumnRef::new("id"))],
        take: Some(2),
        skip,
        ..Default::default()
    };
    let page_names = |rows: &[nautilus_connector::Row]| {
        rows.iter()
            .map(|row| match row.get("User__name") {
                Some(Value::String(name)) => name.clone(),
                other => panic!("unexpected name {other:?}"),
            })
            .collect::<Vec<_>>()
    };

    for (index, skip) in [2, 4, 1, 3].into_iter().enumerate() {
        let rows = crate::handlers::handle_find_many_typed(&state, "User", &page(Some(skip)), None)
            .await
            .expect("paged findMany should succeed");
        let expected: Vec<String> = names
            .iter()
            .skip(skip as usize)
            .take(2)
            .map(|name| name.to_string())
            .collect();
        assert_eq!(
            page_names(&rows),
            expected,
            "page at offset {skip} must bind its own offset"
        );
        assert_eq!(state.plan_cache().find_many_len(), 1);
        let metrics = state.plan_cache().metrics().find_many;
        assert_eq!((metrics.hits, metrics.misses), (index as u64, 1));
    }

    for skip in [Some(0), None] {
        let rows = crate::handlers::handle_find_many_typed(&state, "User", &page(skip), None)
            .await
            .expect("first page should succeed");
        assert_eq!(page_names(&rows), ["Alice", "Bob"]);
        assert_eq!(
            state.plan_cache().find_many_len(),
            2,
            "a first page shares the statement without OFFSET"
        );
    }
    let metrics = state.plan_cache().metrics().find_many;
    assert_eq!((metrics.hits, metrics.misses), (4, 2));

    drop(state);
    drop(temp_dir);
}

#[tokio::test]
async fn slow_statement_records_name_the_request_that_ran_them() {
    let (mut state, _dir) = sqlite_state(schema_source()).await;
    state.slow_query_threshold = Some(Duration::ZERO);

    let logs = crate::observability::tests::CapturedLog::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(logs.clone())
        .with_ansi(false)
        .with_env_filter(tracing_subscriber::EnvFilter::new("nautilus_engine=info"))
        .finish();
    let _subscriber = tracing::subscriber::set_default(subscriber);

    let request = serde_json::from_str(
        r#"{"jsonrpc":"2.0","id":7,"method":"query.queryRaw","params":{"protocolVersion":1,"sql":"SELECT 1 AS one"}}"#,
    )
    .expect("valid request");
    let (tx, _rx) = tokio::sync::mpsc::channel(1);
    let response = crate::handlers::handle_request(&state, request, tx).await;
    assert!(response.error.is_none(), "{:?}", response.error);

    let log = logs.contents();
    assert!(
        log.contains(
            "request{id=7 method=query.queryRaw}: nautilus_engine::slow_query: slow statement"
        ),
        "{log}"
    );
}

/// A state that sends its query events into the returned channel, as the
/// transport's writer would receive them.
async fn reporting_state() -> (
    EngineState,
    tokio::sync::mpsc::Sender<crate::transport::Outgoing>,
    tokio::sync::mpsc::Receiver<crate::transport::Outgoing>,
    TempDir,
) {
    let (mut state, dir) = sqlite_state(schema_source()).await;
    let (tx, rx) = tokio::sync::mpsc::channel(64);
    state.attach_query_events(tx.downgrade());
    (state, tx, rx, dir)
}

fn request(id: i64, method: &str, params: serde_json::Value) -> nautilus_protocol::RpcRequest {
    nautilus_protocol::RpcRequest {
        jsonrpc: "2.0".to_string(),
        id: Some(nautilus_protocol::RpcId::Number(id)),
        method: method.to_string(),
        params: serde_json::value::to_raw_value(&params).expect("params"),
        trace_context: None,
    }
}

/// The query events waiting in the channel, as their `params`, and the replies
/// that came with them.
fn drain_events(
    rx: &mut tokio::sync::mpsc::Receiver<crate::transport::Outgoing>,
) -> (Vec<serde_json::Value>, usize) {
    let mut events = Vec::new();
    let mut replies = 0;
    while let Ok(outgoing) = rx.try_recv() {
        match outgoing {
            crate::transport::Outgoing::Notification(line) => {
                assert_eq!(line.last(), Some(&b'\n'));
                let message: serde_json::Value = serde_json::from_slice(&line).expect("json line");
                assert_eq!(message["method"], "engine.queryEvent");
                assert!(message.get("id").is_none());
                events.push(message["params"].clone());
            }
            crate::transport::Outgoing::Response(_) => replies += 1,
        }
    }
    (events, replies)
}

#[tokio::test]
async fn query_events_report_each_statement_of_a_request_before_its_reply() {
    let (state, tx, mut rx, _dir) = reporting_state().await;
    state.set_query_events(true);

    let created = crate::handlers::handle_request(
        &state,
        request(
            11,
            "query.create",
            serde_json::json!({"protocolVersion": 2, "model": "User", "data": {"name": "Ann"}}),
        ),
        tx.clone(),
    )
    .await;
    assert!(created.error.is_none(), "{:?}", created.error);

    let (events, replies) = drain_events(&mut rx);
    assert_eq!(replies, 0);
    assert_eq!(events.len(), 1, "{events:?}");
    let event = &events[0];
    assert_eq!(event["requestId"], 11);
    assert_eq!(event["operation"], "Insert");
    assert!(
        event["sql"]
            .as_str()
            .unwrap()
            .starts_with("INSERT INTO \"User\""),
        "{event}"
    );
    assert_eq!(event["params"], serde_json::json!(["Ann"]));
    assert_eq!(event["success"], true);
    assert!(event.get("transactionId").is_none());
    assert!(event["durationMs"].as_f64().unwrap() >= 0.0);
    let started_at = event["startedAt"].as_str().unwrap();
    assert!(
        started_at.len() == 27 && started_at.ends_with('Z'),
        "{started_at}"
    );

    let failed = crate::handlers::handle_request(
        &state,
        request(
            12,
            "query.queryRaw",
            serde_json::json!({"protocolVersion": 2, "sql": "SELECT * FROM missing_table WHERE id = ?", "params": [5]}),
        ),
        tx.clone(),
    )
    .await;
    assert!(failed.error.is_some());
    let (events, _) = drain_events(&mut rx);
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["requestId"], 12);
    assert_eq!(events[0]["operation"], "queryRaw");
    assert_eq!(events[0]["params"], serde_json::json!([5]));
    assert_eq!(events[0]["success"], false);
}

#[tokio::test]
async fn query_events_are_sent_only_while_they_are_on() {
    let (state, tx, mut rx, _dir) = reporting_state().await;
    let count = || {
        request(
            1,
            "query.count",
            serde_json::json!({"protocolVersion": 2, "model": "User"}),
        )
    };

    crate::handlers::handle_request(&state, count(), tx.clone()).await;
    assert!(drain_events(&mut rx).0.is_empty());

    state.set_query_events(true);
    crate::handlers::handle_request(&state, count(), tx.clone()).await;
    let (events, _) = drain_events(&mut rx);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["operation"], "Count");

    state.set_query_events(false);
    crate::handlers::handle_request(&state, count(), tx.clone()).await;
    assert!(drain_events(&mut rx).0.is_empty());
}

#[tokio::test]
async fn query_events_name_the_transaction_a_statement_ran_in() {
    let (state, _tx, mut rx, _dir) = reporting_state().await;
    state.set_query_events(true);
    state
        .begin_transaction("tx-events".to_string(), Duration::from_secs(5), None)
        .await
        .expect("transaction should start");

    state
        .execute_affected_on(&insert_user_sql("Bea"), "Insert", Some("tx-events"))
        .await
        .expect("insert inside the transaction");
    state.commit_transaction("tx-events").await.expect("commit");

    let (events, _) = drain_events(&mut rx);
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["transactionId"], "tx-events");
    assert_eq!(events[0]["requestId"], serde_json::Value::Null);
    assert_eq!(events[0]["params"], serde_json::json!(["Bea"]));
}

#[tokio::test]
async fn a_streamed_find_many_reports_its_statement_after_the_partials() {
    let (state, tx, mut rx, _dir) = reporting_state().await;
    for name in ["a", "b", "c", "d", "e"] {
        state
            .execute_affected_on(&insert_user_sql(name), "Insert", None)
            .await
            .expect("insert");
    }
    state.set_query_events(true);

    let response = crate::handlers::handle_request(
        &state,
        request(
            21,
            "query.findMany",
            serde_json::json!({"protocolVersion": 2, "model": "User", "args": {}, "chunkSize": 2}),
        ),
        tx.clone(),
    )
    .await;
    assert!(response.error.is_none(), "{:?}", response.error);

    let mut lines = Vec::new();
    while let Ok(outgoing) = rx.try_recv() {
        lines.push(match outgoing {
            crate::transport::Outgoing::Response(reply) => {
                assert_eq!(reply.partial, Some(true));
                "partial".to_string()
            }
            crate::transport::Outgoing::Notification(line) => {
                let message: serde_json::Value = serde_json::from_slice(&line).unwrap();
                assert_eq!(message["params"]["requestId"], 21);
                assert_eq!(message["params"]["operation"], "Query");
                assert_eq!(message["params"]["success"], true);
                "event".to_string()
            }
        });
    }
    assert_eq!(lines, ["partial", "partial", "event"]);
}

#[tokio::test]
async fn without_a_transport_no_query_event_is_built() {
    let (state, _dir) = sqlite_state(schema_source()).await;
    state.set_query_events(true);
    assert!(!state.reports_queries());
    let observation = state.observe_statement(&insert_user_sql("x"), "Insert");
    assert!(!observation.is_timed());
}
