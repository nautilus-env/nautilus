//! Integration tests for PostgreSQL executor.
//!
//! These tests require a running PostgreSQL database.
//! Run `docker-compose up -d` before running these tests, then execute
//! `cargo test -p nautilus-orm-connector --test integration_pg -- --ignored --test-threads=1`.
//! Optionally override the connection URL with `DATABASE_URL`.

#[path = "common/assertions.rs"]
mod assertions;
#[path = "common/pg.rs"]
mod pg_common;

use assertions::{
    StandardUserExpectation, assert_duplicate_projection, assert_null_user_row,
    assert_positional_projection, assert_sequential_user_rows, assert_standard_user_row,
};
use futures::stream::StreamExt;
use nautilus_connector::{
    ConnectorPoolOptions, Executor, PgExecutor, TransactionExecutor, execute_all,
};
use nautilus_core::Value;
use nautilus_dialect::Sql;

#[tokio::test]
#[ignore = "requires a running PostgreSQL instance (run `docker-compose up -d` first)"]
async fn test_pg_executor_connection() {
    let executor = pg_common::setup_executor().await;
    assert!(
        executor.is_ok(),
        "Failed to connect to database: {:?}",
        executor.err()
    );
}

#[tokio::test]
#[ignore = "requires a running PostgreSQL instance (run `docker-compose up -d` first)"]
async fn committing_an_aborted_transaction_reports_failure() {
    let executor = PgExecutor::new_with_options(
        &pg_common::database_url(),
        ConnectorPoolOptions::new().max_connections(1),
    )
    .await
    .unwrap();
    let tx = TransactionExecutor::begin_postgres(executor.pool(), None)
        .await
        .unwrap();
    tx.execute_text("CREATE TEMP TABLE commit_probe (id INTEGER PRIMARY KEY)")
        .await
        .unwrap();
    tx.execute_text("INSERT INTO commit_probe VALUES (1)")
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let tx = TransactionExecutor::begin_postgres(executor.pool(), None)
        .await
        .unwrap();
    tx.execute_text("INSERT INTO commit_probe VALUES (2)")
        .await
        .unwrap();
    assert!(
        tx.execute_text("INSERT INTO commit_probe VALUES (1)")
            .await
            .is_err()
    );
    assert!(tx.commit().await.is_err());

    let ids = sqlx::query_scalar::<_, i32>("SELECT id FROM commit_probe ORDER BY id")
        .fetch_all(executor.pool())
        .await
        .unwrap();
    assert_eq!(ids, [1]);
}

#[tokio::test]
#[ignore = "requires a running PostgreSQL instance (run `docker-compose up -d` first)"]
async fn test_execute_query_no_results() {
    let executor = pg_common::setup_executor()
        .await
        .expect("Failed to create executor");
    pg_common::setup_test_users_table(&executor)
        .await
        .expect("Failed to setup table");

    let sql = Sql::new(
        "SELECT * FROM test_users WHERE id = $1".to_string(),
        vec![Value::I64(999)],
    );

    let rows = execute_all(&executor, &sql)
        .await
        .expect("Failed to execute query");
    assert_eq!(rows.len(), 0, "Expected no rows");

    pg_common::teardown_test_users_table(&executor).await.ok();
}

#[tokio::test]
#[ignore = "requires a running PostgreSQL instance (run `docker-compose up -d` first)"]
async fn test_insert_and_select() {
    let executor = pg_common::setup_executor()
        .await
        .expect("Failed to create executor");
    pg_common::setup_test_users_table(&executor)
        .await
        .expect("Failed to setup table");

    let insert = Sql::new(
        "INSERT INTO test_users (id, name, email, age, score, active, data) VALUES ($1, $2, $3, $4, $5, $6, $7)".to_string(),
        vec![
            Value::I64(1),
            Value::String("Alice".to_string()),
            Value::String("alice@example.com".to_string()),
            Value::I64(30),
            Value::F64(95.5),
            Value::Bool(true),
            Value::Bytes(vec![1, 2, 3]),
        ],
    );
    execute_all(&executor, &insert)
        .await
        .expect("Failed to insert");

    let select = Sql::new(
        "SELECT id, name, email, age, score, active, data FROM test_users WHERE id = $1"
            .to_string(),
        vec![Value::I64(1)],
    );

    let rows = execute_all(&executor, &select)
        .await
        .expect("Failed to select");
    assert_eq!(rows.len(), 1, "Expected 1 row");
    assert_standard_user_row(
        &rows[0],
        StandardUserExpectation {
            id: 1,
            name: "Alice",
            email: "alice@example.com",
            age: 30,
            score: 95.5,
            active: true,
            data: &[1, 2, 3],
        },
    );

    pg_common::teardown_test_users_table(&executor).await.ok();
}

#[tokio::test]
#[ignore = "requires a running PostgreSQL instance (run `docker-compose up -d` first)"]
async fn test_row_positional_access() {
    let executor = pg_common::setup_executor()
        .await
        .expect("Failed to create executor");
    pg_common::setup_test_users_table(&executor)
        .await
        .expect("Failed to setup table");

    let insert = Sql::new(
        "INSERT INTO test_users (id, name, age, score, active) VALUES ($1, $2, $3, $4, $5)"
            .to_string(),
        vec![
            Value::I64(2),
            Value::String("Bob".to_string()),
            Value::I64(25),
            Value::F64(88.0),
            Value::Bool(false),
        ],
    );
    execute_all(&executor, &insert)
        .await
        .expect("Failed to insert");

    let select = Sql::new(
        "SELECT id, name, email FROM test_users WHERE id = $1".to_string(),
        vec![Value::I64(2)],
    );

    let rows = execute_all(&executor, &select)
        .await
        .expect("Failed to select");
    assert_eq!(rows.len(), 1);
    assert_positional_projection(&rows[0], 2, "Bob");

    pg_common::teardown_test_users_table(&executor).await.ok();
}

#[tokio::test]
#[ignore = "requires a running PostgreSQL instance (run `docker-compose up -d` first)"]
async fn test_row_iterator() {
    let executor = pg_common::setup_executor()
        .await
        .expect("Failed to create executor");
    pg_common::setup_test_users_table(&executor)
        .await
        .expect("Failed to setup table");

    let insert = Sql::new(
        "INSERT INTO test_users (id, name, email, age, score, active, data) VALUES ($1, $2, $3, $4, $5, $6, $7)".to_string(),
        vec![
            Value::I64(3),
            Value::String("Charlie".to_string()),
            Value::String("charlie@example.com".to_string()),
            Value::I64(35),
            Value::F64(92.0),
            Value::Bool(true),
            Value::Bytes(vec![]),
        ],
    );
    execute_all(&executor, &insert)
        .await
        .expect("Failed to insert");

    let select = Sql::new(
        "SELECT id, name FROM test_users WHERE id = $1".to_string(),
        vec![Value::I64(3)],
    );

    let rows = execute_all(&executor, &select)
        .await
        .expect("Failed to select");
    let row = &rows[0];

    let columns: Vec<_> = row.iter().collect();
    assert_eq!(columns.len(), 2);
    assert_eq!(columns[0].0, "id");
    assert_eq!(columns[0].1, &Value::I64(3));
    assert_eq!(columns[1].0, "name");
    assert_eq!(columns[1].1, &Value::String("Charlie".to_string()));

    pg_common::teardown_test_users_table(&executor).await.ok();
}

#[tokio::test]
#[ignore = "requires a running PostgreSQL instance (run `docker-compose up -d` first)"]
async fn test_null_values() {
    let executor = pg_common::setup_executor()
        .await
        .expect("Failed to create executor");
    pg_common::setup_test_users_table(&executor)
        .await
        .expect("Failed to setup table");

    let insert = Sql::new(
        "INSERT INTO test_users (id, name, email, age, score, active, data) VALUES ($1, $2, DEFAULT, DEFAULT, DEFAULT, DEFAULT, DEFAULT)".to_string(),
        vec![
            Value::I64(4),
            Value::String("David".to_string()),
        ],
    );
    execute_all(&executor, &insert)
        .await
        .expect("Failed to insert");

    let select = Sql::new(
        "SELECT id, name, email, age, score, active, data FROM test_users WHERE id = $1"
            .to_string(),
        vec![Value::I64(4)],
    );

    let rows = execute_all(&executor, &select)
        .await
        .expect("Failed to select");
    assert_null_user_row(&rows[0], 4, "David");

    pg_common::teardown_test_users_table(&executor).await.ok();
}

#[tokio::test]
#[ignore = "requires a running PostgreSQL instance (run `docker-compose up -d` first)"]
async fn test_duplicate_column_names() {
    let executor = pg_common::setup_executor()
        .await
        .expect("Failed to create executor");
    pg_common::setup_test_users_table(&executor)
        .await
        .expect("Failed to setup table");

    let insert = Sql::new(
        "INSERT INTO test_users (id, name, email, age, score, active) VALUES ($1, $2, $3, $4, $5, $6)".to_string(),
        vec![
            Value::I64(5),
            Value::String("Eve".to_string()),
            Value::String("eve@example.com".to_string()),
            Value::I64(28),
            Value::F64(90.0),
            Value::Bool(true),
        ],
    );
    execute_all(&executor, &insert)
        .await
        .expect("Failed to insert");

    let select = Sql::new(
        "SELECT id, name, id FROM test_users WHERE id = $1".to_string(),
        vec![Value::I64(5)],
    );

    let rows = execute_all(&executor, &select)
        .await
        .expect("Failed to select");
    assert_duplicate_projection(&rows[0], 5, "Eve");

    pg_common::teardown_test_users_table(&executor).await.ok();
}

#[tokio::test]
#[ignore = "requires a running PostgreSQL instance (run `docker-compose up -d` first)"]
async fn test_multiple_rows() {
    let executor = pg_common::setup_executor()
        .await
        .expect("Failed to create executor");
    pg_common::setup_test_users_table(&executor)
        .await
        .expect("Failed to setup table");

    for i in 10..15 {
        let insert = Sql::new(
            "INSERT INTO test_users (id, name, email, age, score, active) VALUES ($1, $2, $3, $4, $5, $6)".to_string(),
            vec![
                Value::I64(i),
                Value::String(format!("User{}", i)),
                Value::String(format!("user{}@example.com", i)),
                Value::I64(20 + i),
                Value::F64(80.0 + i as f64),
                Value::Bool(i % 2 == 0),
            ],
        );
        execute_all(&executor, &insert)
            .await
            .expect("Failed to insert");
    }

    let select = Sql::new(
        "SELECT id, name FROM test_users WHERE id >= $1 ORDER BY id".to_string(),
        vec![Value::I64(10)],
    );

    let rows = execute_all(&executor, &select)
        .await
        .expect("Failed to select");
    assert_eq!(rows.len(), 5);
    assert_sequential_user_rows(&rows, 10);

    pg_common::teardown_test_users_table(&executor).await.ok();
}

#[tokio::test]
#[ignore = "requires a running PostgreSQL instance (run `docker-compose up -d` first)"]
async fn test_streaming_execution() {
    let executor = pg_common::setup_executor()
        .await
        .expect("Failed to create executor");
    pg_common::setup_test_users_table(&executor)
        .await
        .expect("Failed to setup table");

    for i in 20..25 {
        let insert = Sql::new(
            "INSERT INTO test_users (id, name, email, age, score, active) VALUES ($1, $2, $3, $4, $5, $6)".to_string(),
            vec![
                Value::I64(i),
                Value::String(format!("StreamUser{}", i)),
                Value::String(format!("stream{}@example.com", i)),
                Value::I64(20 + i),
                Value::F64(80.0 + i as f64),
                Value::Bool(true),
            ],
        );
        execute_all(&executor, &insert)
            .await
            .expect("Failed to insert");
    }

    let select = Sql::new(
        "SELECT id, name FROM test_users WHERE id >= $1 ORDER BY id".to_string(),
        vec![Value::I64(20)],
    );

    let mut stream = executor.execute(&select);
    let mut count = 0;
    let mut collected_ids = Vec::new();

    while let Some(result) = stream.next().await {
        let row = result.expect("Failed to get row from stream");
        let id = match row.get("id") {
            Some(Value::I64(i)) => *i,
            _ => panic!("Expected I64 id"),
        };
        collected_ids.push(id);
        count += 1;
    }

    assert_eq!(count, 5, "Expected 5 rows from stream");
    assert_eq!(collected_ids, vec![20, 21, 22, 23, 24]);

    pg_common::teardown_test_users_table(&executor).await.ok();
}

/// The pages of a listing up to the deepest bound offset share one prepared
/// statement on every path, pooled or in a transaction; a deeper page runs as
/// an unnamed statement, planned for its own offset, and leaves nothing
/// prepared on the connection.
#[tokio::test]
#[ignore = "requires a running PostgreSQL instance (run `docker-compose up -d` first)"]
async fn test_shallow_pages_share_one_statement_and_deep_pages_leave_none() {
    use nautilus_connector::TransactionExecutor;
    use nautilus_core::{ColumnMarker, ColumnRef, OrderDir, Select, SelectItem};
    use nautilus_dialect::{Dialect, PostgresDialect};

    let pool_options = ConnectorPoolOptions::default()
        .max_connections(1)
        .min_connections(1);
    let executor = PgExecutor::new_with_options(&pg_common::database_url(), pool_options)
        .await
        .expect("Failed to create executor");
    pg_common::setup_test_users_table(&executor)
        .await
        .expect("Failed to setup table");
    let seed = Sql::new(
        "INSERT INTO test_users (id, name) SELECT g, 'user' || g FROM generate_series(1, 1100) AS g",
        vec![],
    );
    execute_all(&executor, &seed)
        .await
        .expect("Failed to insert");

    let select = |skip: Option<u32>| {
        let mut builder = Select::from_table("test_users")
            .item(SelectItem::from(ColumnMarker::new("test_users", "id")))
            .order_by(ColumnRef::qualified("test_users", "id"), OrderDir::Asc)
            .take(1);
        if let Some(skip) = skip {
            builder = builder.skip(skip);
        }
        PostgresDialect
            .render_select(&builder.build().unwrap())
            .unwrap()
    };
    let id_of = |rows: &[nautilus_connector::Row]| match rows {
        [row] => row.get("test_users__id").cloned(),
        _ => panic!("expected one row, got {}", rows.len()),
    };
    let prepared_selects = || async {
        let rows = execute_all(
            &executor,
            &Sql::new(
                "SELECT statement FROM pg_prepared_statements WHERE statement LIKE '%FROM \"test_users\"%' AND statement NOT LIKE '%pg_prepared_statements%'",
                vec![],
            ),
        )
        .await
        .expect("pg_prepared_statements should be readable");
        rows.len()
    };
    let run_everywhere = |sql: Sql, skip: u32| {
        let executor = &executor;
        async move {
            let expected = Some(Value::I64(i64::from(skip) + 1));
            assert_eq!(id_of(&execute_all(executor, &sql).await.unwrap()), expected);
            let streamed: Vec<_> = executor
                .execute(&sql)
                .map(|row| row.expect("streamed row"))
                .collect()
                .await;
            assert_eq!(id_of(&streamed), expected);
            let optional = nautilus_connector::execute_optional(executor, &sql)
                .await
                .unwrap();
            assert_eq!(id_of(&optional.into_iter().collect::<Vec<_>>()), expected);

            let tx = TransactionExecutor::begin_postgres(executor.pool(), None)
                .await
                .unwrap();
            assert_eq!(id_of(&execute_all(&tx, &sql).await.unwrap()), expected);
            tx.rollback().await.unwrap();
        }
    };

    for skip in [0, 3, 1_000] {
        let page = select(Some(skip));
        assert!(page.persistent);
        run_everywhere(page, skip).await;
    }
    assert_eq!(
        prepared_selects().await,
        1,
        "shallow pages share one statement"
    );

    for skip in [1_001, 1_050, 1_001] {
        let page = select(Some(skip));
        assert!(!page.persistent);
        run_everywhere(page, skip).await;
    }
    assert_eq!(
        prepared_selects().await,
        1,
        "deep pages leave nothing prepared"
    );

    let unpaged = select(None);
    assert!(unpaged.persistent);
    assert_eq!(
        id_of(&execute_all(&executor, &unpaged).await.unwrap()),
        Some(Value::I64(1))
    );
    assert_eq!(prepared_selects().await, 2);

    pg_common::teardown_test_users_table(&executor).await.ok();
}

/// `IN` lists of ten values or more share one prepared statement whatever
/// their length, past the 65,535 parameters of a statement too; a shorter
/// list prepares a statement of its own, as before.
#[tokio::test]
#[ignore = "requires a running PostgreSQL instance (run `docker-compose up -d` first)"]
async fn test_long_in_lists_share_one_statement() {
    use nautilus_core::{ColumnMarker, ColumnRef, Expr, OrderDir, Select, SelectItem};
    use nautilus_dialect::{Dialect, PostgresDialect};

    let pool_options = ConnectorPoolOptions::default()
        .max_connections(1)
        .min_connections(1);
    let executor = PgExecutor::new_with_options(&pg_common::database_url(), pool_options)
        .await
        .expect("Failed to create executor");
    pg_common::setup_test_users_table(&executor)
        .await
        .expect("Failed to setup table");
    let seed = Sql::new(
        "INSERT INTO test_users (id, name) SELECT g, 'user' || g FROM generate_series(1, 100) AS g",
        vec![],
    );
    execute_all(&executor, &seed)
        .await
        .expect("Failed to insert");

    let select = |len: i64, negated: bool| {
        let column = Expr::qualified_column("test_users", "id");
        let values = (1..=len).map(|id| Expr::param(Value::I64(id))).collect();
        let filter = if negated {
            column.not_in_list(values)
        } else {
            column.in_list(values)
        };
        let select = Select::from_table("test_users")
            .item(SelectItem::from(ColumnMarker::new("test_users", "id")))
            .filter(filter)
            .order_by(ColumnRef::qualified("test_users", "id"), OrderDir::Asc)
            .build()
            .unwrap();
        PostgresDialect.render_select(&select).unwrap()
    };
    let ids = |rows: Vec<nautilus_connector::Row>| -> Vec<i64> {
        rows.iter()
            .map(|row| match row.get("test_users__id") {
                Some(Value::I64(id)) => *id,
                other => panic!("expected an id, got {other:?}"),
            })
            .collect()
    };
    let prepared = || async {
        execute_all(
            &executor,
            &Sql::new(
                "SELECT statement FROM pg_prepared_statements WHERE statement LIKE '%FROM \"test_users\"%' AND statement NOT LIKE '%pg_prepared_statements%'",
                vec![],
            ),
        )
        .await
        .expect("pg_prepared_statements should be readable")
        .len()
    };

    for len in [10, 25, 100, 70_000] {
        let sql = select(len, false);
        assert_eq!(sql.params.len(), 1);
        let expected: Vec<i64> = (1..=len.min(100)).collect();
        assert_eq!(ids(execute_all(&executor, &sql).await.unwrap()), expected);
    }
    assert_eq!(
        prepared().await,
        1,
        "long lists of every length share one statement"
    );

    let sql = select(12, true);
    assert_eq!(
        ids(execute_all(&executor, &sql).await.unwrap()),
        (13..=100).collect::<Vec<_>>()
    );
    assert_eq!(prepared().await, 2, "NOT IN binds as one array too");

    for len in [3, 9] {
        let sql = select(len, false);
        assert_eq!(sql.params.len(), len as usize);
        assert_eq!(
            ids(execute_all(&executor, &sql).await.unwrap()),
            (1..=len).collect::<Vec<_>>()
        );
    }
    assert_eq!(
        prepared().await,
        4,
        "short lists prepare one statement each"
    );

    pg_common::teardown_test_users_table(&executor).await.ok();
}

/// Drop a streaming `execute()` mid-iteration and verify the pool stays
/// usable. With a single-connection pool, a connection that was leaked or
/// returned dirty after the drop would surface here as an acquire timeout on
/// the follow-up query.
#[tokio::test]
#[ignore = "requires a running PostgreSQL instance (run `docker-compose up -d` first)"]
async fn test_streaming_drop_mid_iteration_keeps_pool_usable() {
    use std::time::Duration;

    let pool_options = ConnectorPoolOptions::default()
        .max_connections(1)
        .min_connections(1)
        .acquire_timeout(Duration::from_secs(2));
    let executor = PgExecutor::new_with_options(&pg_common::database_url(), pool_options)
        .await
        .expect("Failed to create executor");
    pg_common::setup_test_users_table(&executor)
        .await
        .expect("Failed to setup table");

    for i in 100..120 {
        let insert = Sql::new(
            "INSERT INTO test_users (id, name, email, age, score, active) VALUES ($1, $2, $3, $4, $5, $6)".to_string(),
            vec![
                Value::I64(i),
                Value::String(format!("DropUser{}", i)),
                Value::String(format!("drop{}@example.com", i)),
                Value::I64(20 + i),
                Value::F64(80.0 + i as f64),
                Value::Bool(true),
            ],
        );
        execute_all(&executor, &insert)
            .await
            .expect("Failed to insert");
    }

    let select = Sql::new(
        "SELECT id FROM test_users WHERE id >= $1 ORDER BY id".to_string(),
        vec![Value::I64(100)],
    );

    for _ in 0..5 {
        let mut stream = executor.execute(&select);
        let first = stream.next().await.expect("expected at least one row");
        first.expect("first row should decode");
        drop(stream);

        let rows = execute_all(&executor, &select)
            .await
            .expect("pool should still acquire after streaming drop");
        assert_eq!(rows.len(), 20);
    }

    pg_common::teardown_test_users_table(&executor).await.ok();
}

/// Round-trips a `vector` column, which the extended protocol returns in
/// pgvector's binary format rather than as a text literal.
///
/// Optional on stock PostgreSQL; the CI extension job requires pgvector.
#[tokio::test]
#[ignore = "requires a running PostgreSQL instance with pgvector (run `docker-compose up -d` first)"]
async fn test_vector_column_round_trips_through_the_binary_protocol() {
    let executor = pg_common::setup_executor()
        .await
        .expect("Failed to create executor");

    let create_extension = Sql::new("CREATE EXTENSION IF NOT EXISTS vector".to_string(), vec![]);
    if let Err(error) = execute_all(&executor, &create_extension).await {
        let message = error.to_string();
        assert!(
            std::env::var_os("NAUTILUS_REQUIRE_E2E").is_none()
                && (message.contains("not available")
                    || message.contains("could not open extension")),
            "failed to prepare pgvector for the connector E2E test: {error}"
        );
        eprintln!("skipping vector round-trip test: {error}");
        return;
    }

    for statement in [
        "DROP TABLE IF EXISTS test_vectors",
        "CREATE TABLE test_vectors (id INT PRIMARY KEY, embedding vector(3))",
    ] {
        execute_all(&executor, &Sql::new(statement.to_string(), vec![]))
            .await
            .unwrap_or_else(|e| panic!("failed to run '{statement}': {e:?}"));
    }

    let embedding = vec![1.0f32, 2.5, -3.25];
    execute_all(
        &executor,
        &Sql::new(
            "INSERT INTO test_vectors (id, embedding) VALUES ($1, $2::vector)".to_string(),
            vec![Value::I32(1), Value::Vector(embedding.clone())],
        ),
    )
    .await
    .expect("failed to insert a vector value");

    let rows = execute_all(
        &executor,
        &Sql::new(
            "SELECT embedding FROM test_vectors WHERE id = $1".to_string(),
            vec![Value::I32(1)],
        ),
    )
    .await
    .expect("failed to read the vector value back");

    assert_eq!(rows.len(), 1, "expected the inserted row back");
    assert_eq!(
        rows[0].get("embedding"),
        Some(&Value::Vector(embedding)),
        "a vector column must decode from pgvector's binary wire format"
    );

    execute_all(
        &executor,
        &Sql::new("DROP TABLE IF EXISTS test_vectors".to_string(), vec![]),
    )
    .await
    .ok();
}

#[tokio::test]
#[ignore = "requires a running PostgreSQL instance (run `docker-compose up -d` first)"]
async fn test_a_lock_that_cannot_be_taken_is_classified() {
    use nautilus_connector::SqlxErrorKind;

    let executor = pg_common::setup_executor()
        .await
        .expect("Failed to create executor");
    let pool = executor.pool();
    sqlx::query("CREATE TABLE IF NOT EXISTS test_lock_probe (id INT PRIMARY KEY)")
        .execute(pool)
        .await
        .expect("create table");
    sqlx::query("INSERT INTO test_lock_probe (id) VALUES (1) ON CONFLICT DO NOTHING")
        .execute(pool)
        .await
        .expect("insert row");

    let mut holder = pool.begin().await.expect("begin");
    sqlx::query("SELECT id FROM test_lock_probe WHERE id = 1 FOR UPDATE")
        .fetch_all(&mut *holder)
        .await
        .expect("lock row");
    let err = sqlx::query("SELECT id FROM test_lock_probe WHERE id = 1 FOR UPDATE NOWAIT")
        .fetch_all(pool)
        .await
        .expect_err("the row is locked");
    holder.rollback().await.expect("rollback");

    assert_eq!(
        SqlxErrorKind::from_sqlx(&err),
        SqlxErrorKind::LockNotAvailable,
        "{err}"
    );
}

#[tokio::test]
#[ignore = "requires a running PostgreSQL instance (run `docker-compose up -d` first)"]
async fn test_creating_an_existing_table_or_index_is_a_duplicate_object() {
    use nautilus_connector::SqlxErrorKind;

    let executor = pg_common::setup_executor()
        .await
        .expect("Failed to create executor");
    executor
        .execute_raw("DROP TABLE IF EXISTS test_dup_probe")
        .await
        .expect("drop table");
    executor
        .execute_raw("CREATE TABLE test_dup_probe (id INT PRIMARY KEY, email TEXT)")
        .await
        .expect("create table");
    executor
        .execute_raw("CREATE INDEX test_dup_probe_email ON test_dup_probe (email)")
        .await
        .expect("create index");

    for stmt in [
        "CREATE TABLE test_dup_probe (id INT PRIMARY KEY)",
        "CREATE INDEX test_dup_probe_email ON test_dup_probe (email)",
        "CREATE TYPE test_dup_probe AS ENUM ('a')",
    ] {
        let err = executor.execute_raw(stmt).await.expect_err(stmt);
        assert_eq!(err.sqlx_kind(), SqlxErrorKind::DuplicateObject, "{err}");
    }

    executor
        .execute_raw("DROP TABLE test_dup_probe")
        .await
        .expect("drop table");
}

#[tokio::test]
#[ignore = "requires a running PostgreSQL instance (run `docker-compose up -d` first)"]
async fn test_special_values_read_apart_from_null() {
    use time::macros::{date, datetime};
    use time::{Date, PrimitiveDateTime};

    let executor = pg_common::setup_executor()
        .await
        .expect("Failed to create executor");
    let select = Sql::new(
        "SELECT 'NaN'::float8 AS nan, 'Infinity'::float8 AS inf, '-Infinity'::real AS neg, \
         'NaN'::numeric AS num_nan, 'Infinity'::numeric AS num_inf, '-Infinity'::numeric AS num_neg, \
         'infinity'::timestamp AS ts_inf, '-infinity'::timestamptz AS tz_neg, 'infinity'::date AS day_inf, \
         '10000-01-01'::timestamp AS ts_big, '0044-03-15 BC'::date AS day_bc, \
         ARRAY['infinity', '-infinity', '2026-01-02']::timestamp[] AS ts_list, \
         ARRAY['NaN', '1.5']::numeric[] AS num_list"
            .to_string(),
        vec![],
    );
    let rows = execute_all(&executor, &select)
        .await
        .expect("Failed to select");
    let value = |name: &str| rows[0].get(name).cloned().unwrap();

    assert!(matches!(value("nan"), Value::F64(v) if v.is_nan()));
    assert_eq!(value("inf"), Value::F64(f64::INFINITY));
    assert_eq!(value("neg"), Value::F32(f32::NEG_INFINITY));
    for (name, text) in [
        ("num_nan", "NaN"),
        ("num_inf", "Infinity"),
        ("num_neg", "-Infinity"),
    ] {
        assert_eq!(value(name), Value::WideDecimal(text.to_string()), "{name}");
    }
    assert_eq!(value("ts_inf"), Value::DateTime(PrimitiveDateTime::MAX));
    assert_eq!(
        value("tz_neg"),
        Value::DateTimeTz(PrimitiveDateTime::MIN.assume_utc())
    );
    assert_eq!(value("day_inf"), Value::Date(Date::MAX));
    assert_eq!(
        value("ts_big"),
        Value::DateTime(datetime!(+10000-01-01 0:00))
    );
    assert_eq!(value("day_bc"), Value::Date(date!(-0043 - 03 - 15)));
    assert_eq!(
        value("ts_list"),
        Value::Array(vec![
            Value::DateTime(PrimitiveDateTime::MAX),
            Value::DateTime(PrimitiveDateTime::MIN),
            Value::DateTime(datetime!(2026-01-02 0:00)),
        ])
    );
    assert_eq!(
        value("num_list"),
        Value::Array(vec![
            Value::WideDecimal("NaN".to_string()),
            nautilus_core::parse_decimal("1.5").unwrap(),
        ])
    );
}
