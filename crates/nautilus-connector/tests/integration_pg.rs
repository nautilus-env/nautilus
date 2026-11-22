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
    assert_duplicate_projection, assert_null_user_row, assert_positional_projection,
    assert_sequential_user_rows, assert_standard_user_row, StandardUserExpectation,
};
use futures::stream::StreamExt;
use nautilus_connector::{execute_all, ConnectorPoolOptions, Executor, PgExecutor};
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
async fn test_execute_query_no_results() {
    let executor = pg_common::setup_executor()
        .await
        .expect("Failed to create executor");
    pg_common::setup_test_users_table(&executor)
        .await
        .expect("Failed to setup table");

    let sql = Sql {
        text: "SELECT * FROM test_users WHERE id = $1".to_string(),
        params: vec![Value::I64(999)],
    };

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

    let insert = Sql {
        text: "INSERT INTO test_users (id, name, email, age, score, active, data) VALUES ($1, $2, $3, $4, $5, $6, $7)".to_string(),
        params: vec![
            Value::I64(1),
            Value::String("Alice".to_string()),
            Value::String("alice@example.com".to_string()),
            Value::I64(30),
            Value::F64(95.5),
            Value::Bool(true),
            Value::Bytes(vec![1, 2, 3]),
        ],
    };
    execute_all(&executor, &insert)
        .await
        .expect("Failed to insert");

    let select = Sql {
        text: "SELECT id, name, email, age, score, active, data FROM test_users WHERE id = $1"
            .to_string(),
        params: vec![Value::I64(1)],
    };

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

    let insert = Sql {
        text: "INSERT INTO test_users (id, name, age, score, active) VALUES ($1, $2, $3, $4, $5)"
            .to_string(),
        params: vec![
            Value::I64(2),
            Value::String("Bob".to_string()),
            Value::I64(25),
            Value::F64(88.0),
            Value::Bool(false),
        ],
    };
    execute_all(&executor, &insert)
        .await
        .expect("Failed to insert");

    let select = Sql {
        text: "SELECT id, name, email FROM test_users WHERE id = $1".to_string(),
        params: vec![Value::I64(2)],
    };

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

    let insert = Sql {
        text: "INSERT INTO test_users (id, name, email, age, score, active, data) VALUES ($1, $2, $3, $4, $5, $6, $7)".to_string(),
        params: vec![
            Value::I64(3),
            Value::String("Charlie".to_string()),
            Value::String("charlie@example.com".to_string()),
            Value::I64(35),
            Value::F64(92.0),
            Value::Bool(true),
            Value::Bytes(vec![]),
        ],
    };
    execute_all(&executor, &insert)
        .await
        .expect("Failed to insert");

    let select = Sql {
        text: "SELECT id, name FROM test_users WHERE id = $1".to_string(),
        params: vec![Value::I64(3)],
    };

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

    let insert = Sql {
        text: "INSERT INTO test_users (id, name, email, age, score, active, data) VALUES ($1, $2, DEFAULT, DEFAULT, DEFAULT, DEFAULT, DEFAULT)".to_string(),
        params: vec![
            Value::I64(4),
            Value::String("David".to_string()),
        ],
    };
    execute_all(&executor, &insert)
        .await
        .expect("Failed to insert");

    let select = Sql {
        text: "SELECT id, name, email, age, score, active, data FROM test_users WHERE id = $1"
            .to_string(),
        params: vec![Value::I64(4)],
    };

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

    let insert = Sql {
        text: "INSERT INTO test_users (id, name, email, age, score, active) VALUES ($1, $2, $3, $4, $5, $6)".to_string(),
        params: vec![
            Value::I64(5),
            Value::String("Eve".to_string()),
            Value::String("eve@example.com".to_string()),
            Value::I64(28),
            Value::F64(90.0),
            Value::Bool(true),
        ],
    };
    execute_all(&executor, &insert)
        .await
        .expect("Failed to insert");

    let select = Sql {
        text: "SELECT id, name, id FROM test_users WHERE id = $1".to_string(),
        params: vec![Value::I64(5)],
    };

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
        let insert = Sql {
            text: "INSERT INTO test_users (id, name, email, age, score, active) VALUES ($1, $2, $3, $4, $5, $6)".to_string(),
            params: vec![
                Value::I64(i),
                Value::String(format!("User{}", i)),
                Value::String(format!("user{}@example.com", i)),
                Value::I64(20 + i),
                Value::F64(80.0 + i as f64),
                Value::Bool(i % 2 == 0),
            ],
        };
        execute_all(&executor, &insert)
            .await
            .expect("Failed to insert");
    }

    let select = Sql {
        text: "SELECT id, name FROM test_users WHERE id >= $1 ORDER BY id".to_string(),
        params: vec![Value::I64(10)],
    };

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
        let insert = Sql {
            text: "INSERT INTO test_users (id, name, email, age, score, active) VALUES ($1, $2, $3, $4, $5, $6)".to_string(),
            params: vec![
                Value::I64(i),
                Value::String(format!("StreamUser{}", i)),
                Value::String(format!("stream{}@example.com", i)),
                Value::I64(20 + i),
                Value::F64(80.0 + i as f64),
                Value::Bool(true),
            ],
        };
        execute_all(&executor, &insert)
            .await
            .expect("Failed to insert");
    }

    let select = Sql {
        text: "SELECT id, name FROM test_users WHERE id >= $1 ORDER BY id".to_string(),
        params: vec![Value::I64(20)],
    };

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
        let insert = Sql {
            text: "INSERT INTO test_users (id, name, email, age, score, active) VALUES ($1, $2, $3, $4, $5, $6)".to_string(),
            params: vec![
                Value::I64(i),
                Value::String(format!("DropUser{}", i)),
                Value::String(format!("drop{}@example.com", i)),
                Value::I64(20 + i),
                Value::F64(80.0 + i as f64),
                Value::Bool(true),
            ],
        };
        execute_all(&executor, &insert)
            .await
            .expect("Failed to insert");
    }

    let select = Sql {
        text: "SELECT id FROM test_users WHERE id >= $1 ORDER BY id".to_string(),
        params: vec![Value::I64(100)],
    };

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

    let create_extension = Sql {
        text: "CREATE EXTENSION IF NOT EXISTS vector".to_string(),
        params: vec![],
    };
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
        execute_all(
            &executor,
            &Sql {
                text: statement.to_string(),
                params: vec![],
            },
        )
        .await
        .unwrap_or_else(|e| panic!("failed to run '{statement}': {e:?}"));
    }

    let embedding = vec![1.0f32, 2.5, -3.25];
    execute_all(
        &executor,
        &Sql {
            text: "INSERT INTO test_vectors (id, embedding) VALUES ($1, $2::vector)".to_string(),
            params: vec![Value::I32(1), Value::Vector(embedding.clone())],
        },
    )
    .await
    .expect("failed to insert a vector value");

    let rows = execute_all(
        &executor,
        &Sql {
            text: "SELECT embedding FROM test_vectors WHERE id = $1".to_string(),
            params: vec![Value::I32(1)],
        },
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
        &Sql {
            text: "DROP TABLE IF EXISTS test_vectors".to_string(),
            params: vec![],
        },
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
