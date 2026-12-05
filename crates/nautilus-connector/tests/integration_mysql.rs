//! Integration tests for MySQL executor.
//!
//! These tests require a running MySQL database.
//! Run `docker-compose up -d` before running these tests, then execute
//! `cargo test -p nautilus-orm-connector --test integration_mysql -- --ignored --test-threads=1`.
//! Optionally override the connection URL with `MYSQL_URL`.

#[path = "common/assertions.rs"]
mod assertions;
#[path = "common/mysql.rs"]
mod mysql_common;

use assertions::{
    StandardUserExpectation, assert_duplicate_projection, assert_null_user_row,
    assert_positional_projection, assert_sequential_user_rows, assert_standard_user_row,
};
use futures::stream::StreamExt;
use nautilus_connector::{ConnectorPoolOptions, Executor, MysqlExecutor, execute_all};
use nautilus_core::Value;
use nautilus_dialect::Sql;
use serde_json::json;

#[tokio::test]
#[ignore = "requires a running MySQL instance (run `docker-compose up -d` first)"]
async fn test_mysql_executor_connection() {
    let executor = mysql_common::setup_executor().await;
    assert!(
        executor.is_ok(),
        "Failed to connect to database: {:?}",
        executor.err()
    );
}

#[tokio::test]
#[ignore = "requires a running MySQL instance (run `docker-compose up -d` first)"]
async fn test_execute_query_no_results() {
    let executor = mysql_common::setup_executor()
        .await
        .expect("Failed to create executor");
    mysql_common::setup_test_users_table(&executor)
        .await
        .expect("Failed to setup table");

    let sql = Sql::new(
        "SELECT * FROM test_users WHERE id = ?".to_string(),
        vec![Value::I64(999)],
    );

    let rows = execute_all(&executor, &sql)
        .await
        .expect("Failed to execute query");
    assert_eq!(rows.len(), 0, "Expected no rows");
}

#[tokio::test]
#[ignore = "requires a running MySQL instance (run `docker-compose up -d` first)"]
async fn test_insert_and_select() {
    let executor = mysql_common::setup_executor()
        .await
        .expect("Failed to create executor");
    mysql_common::setup_test_users_table(&executor)
        .await
        .expect("Failed to setup table");

    let insert = Sql::new(
        "REPLACE INTO test_users (id, name, email, age, score, active, data) VALUES (?, ?, ?, ?, ?, ?, ?)".to_string(),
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
        "SELECT id, name, email, age, score, active, data FROM test_users WHERE id = ?".to_string(),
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
}

#[tokio::test]
#[ignore = "requires a running MySQL instance (run `docker-compose up -d` first)"]
async fn test_json_column_decodes_to_value_json() {
    let executor = mysql_common::setup_executor()
        .await
        .expect("Failed to create executor");

    execute_all(
        &executor,
        &Sql::new("DROP TABLE IF EXISTS test_json_values".to_string(), vec![]),
    )
    .await
    .expect("Failed to drop JSON table");
    execute_all(
        &executor,
        &Sql::new(
            "CREATE TABLE test_json_values (id BIGINT PRIMARY KEY, payload JSON NOT NULL)"
                .to_string(),
            vec![],
        ),
    )
    .await
    .expect("Failed to create JSON table");

    let payload = json!({
        "etaMinutes": 10,
        "weekendDelivery": true,
        "nested": {
            "carrier": "local-courier"
        }
    });
    execute_all(
        &executor,
        &Sql::new(
            "INSERT INTO test_json_values (id, payload) VALUES (?, ?)".to_string(),
            vec![Value::I64(1), Value::Json(payload.clone())],
        ),
    )
    .await
    .expect("Failed to insert JSON payload");

    let rows = execute_all(
        &executor,
        &Sql::new(
            "SELECT payload FROM test_json_values WHERE id = ?".to_string(),
            vec![Value::I64(1)],
        ),
    )
    .await
    .expect("Failed to select JSON payload");

    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get("payload"), Some(&Value::Json(payload)));
}

#[tokio::test]
#[ignore = "requires a running MySQL instance (run `docker-compose up -d` first)"]
async fn test_row_positional_access() {
    let executor = mysql_common::setup_executor()
        .await
        .expect("Failed to create executor");
    mysql_common::setup_test_users_table(&executor)
        .await
        .expect("Failed to setup table");

    let insert = Sql::new(
        "REPLACE INTO test_users (id, name, age, score, active) VALUES (?, ?, ?, ?, ?)".to_string(),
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
        "SELECT id, name, email FROM test_users WHERE id = ?".to_string(),
        vec![Value::I64(2)],
    );

    let rows = execute_all(&executor, &select)
        .await
        .expect("Failed to select");
    assert_eq!(rows.len(), 1);
    assert_positional_projection(&rows[0], 2, "Bob");
}

#[tokio::test]
#[ignore = "requires a running MySQL instance (run `docker-compose up -d` first)"]
async fn test_row_iterator() {
    let executor = mysql_common::setup_executor()
        .await
        .expect("Failed to create executor");
    mysql_common::setup_test_users_table(&executor)
        .await
        .expect("Failed to setup table");

    let insert = Sql::new(
        "REPLACE INTO test_users (id, name, email, age, score, active, data) VALUES (?, ?, ?, ?, ?, ?, ?)".to_string(),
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
        "SELECT id, name FROM test_users WHERE id = ?".to_string(),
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
}

#[tokio::test]
#[ignore = "requires a running MySQL instance (run `docker-compose up -d` first)"]
async fn test_null_values() {
    let executor = mysql_common::setup_executor()
        .await
        .expect("Failed to create executor");
    mysql_common::setup_test_users_table(&executor)
        .await
        .expect("Failed to setup table");

    let insert = Sql::new(
        "REPLACE INTO test_users (id, name) VALUES (?, ?)".to_string(),
        vec![Value::I64(4), Value::String("David".to_string())],
    );
    execute_all(&executor, &insert)
        .await
        .expect("Failed to insert");

    let select = Sql::new(
        "SELECT id, name, email, age, score, active, data FROM test_users WHERE id = ?".to_string(),
        vec![Value::I64(4)],
    );

    let rows = execute_all(&executor, &select)
        .await
        .expect("Failed to select");
    assert_null_user_row(&rows[0], 4, "David");
}

#[tokio::test]
#[ignore = "requires a running MySQL instance (run `docker-compose up -d` first)"]
async fn test_duplicate_column_names() {
    let executor = mysql_common::setup_executor()
        .await
        .expect("Failed to create executor");
    mysql_common::setup_test_users_table(&executor)
        .await
        .expect("Failed to setup table");

    let insert = Sql::new(
        "REPLACE INTO test_users (id, name, email, age, score, active) VALUES (?, ?, ?, ?, ?, ?)"
            .to_string(),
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
        "SELECT id, name, id FROM test_users WHERE id = ?".to_string(),
        vec![Value::I64(5)],
    );

    let rows = execute_all(&executor, &select)
        .await
        .expect("Failed to select");
    assert_duplicate_projection(&rows[0], 5, "Eve");
}

#[tokio::test]
#[ignore = "requires a running MySQL instance (run `docker-compose up -d` first)"]
async fn test_multiple_rows() {
    let executor = mysql_common::setup_executor()
        .await
        .expect("Failed to create executor");
    mysql_common::setup_test_users_table(&executor)
        .await
        .expect("Failed to setup table");

    for i in 10..15 {
        let insert = Sql::new(
            "REPLACE INTO test_users (id, name, email, age, score, active) VALUES (?, ?, ?, ?, ?, ?)".to_string(),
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
        "SELECT id, name FROM test_users WHERE id >= ? AND id < ? ORDER BY id".to_string(),
        vec![Value::I64(10), Value::I64(15)],
    );

    let rows = execute_all(&executor, &select)
        .await
        .expect("Failed to select");
    assert_eq!(rows.len(), 5);
    assert_sequential_user_rows(&rows, 10);
}

#[tokio::test]
#[ignore = "requires a running MySQL instance (run `docker-compose up -d` first)"]
async fn test_streaming_execution() {
    let executor = mysql_common::setup_executor()
        .await
        .expect("Failed to create executor");
    mysql_common::setup_test_users_table(&executor)
        .await
        .expect("Failed to setup table");

    for i in 20..25 {
        let insert = Sql::new(
            "REPLACE INTO test_users (id, name, email, age, score, active) VALUES (?, ?, ?, ?, ?, ?)".to_string(),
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
        "SELECT id, name FROM test_users WHERE id >= ? AND id < ? ORDER BY id".to_string(),
        vec![Value::I64(20), Value::I64(25)],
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
}

/// Drop a streaming `execute()` mid-iteration and verify the pool stays
/// usable. With a single-connection pool, a connection that was leaked or
/// returned dirty after the drop would surface here as an acquire timeout on
/// the follow-up query.
#[tokio::test]
#[ignore = "requires a running MySQL instance (run `docker-compose up -d` first)"]
async fn test_streaming_drop_mid_iteration_keeps_pool_usable() {
    use std::time::Duration;

    let pool_options = ConnectorPoolOptions::default()
        .max_connections(1)
        .min_connections(1)
        .acquire_timeout(Duration::from_secs(2));
    let executor = MysqlExecutor::new_with_options(&mysql_common::database_url(), pool_options)
        .await
        .expect("Failed to create executor");
    mysql_common::setup_test_users_table(&executor)
        .await
        .expect("Failed to setup table");

    for i in 100..120 {
        let insert = Sql::new(
            "REPLACE INTO test_users (id, name, email, age, score, active) VALUES (?, ?, ?, ?, ?, ?)".to_string(),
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
        "SELECT id FROM test_users WHERE id >= ? AND id < ? ORDER BY id".to_string(),
        vec![Value::I64(100), Value::I64(120)],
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
}

#[tokio::test]
#[ignore = "requires a running MySQL instance (run `docker-compose up -d` first)"]
async fn every_mysql_pool_connection_rejects_truncation() {
    let executor = mysql_common::setup_executor().await.unwrap();
    let mut connections = Vec::new();
    for _ in 0..2 {
        let mut connection = executor.pool().acquire().await.unwrap();
        sqlx::query("CREATE TEMPORARY TABLE truncate_probe (label VARCHAR(5))")
            .execute(&mut *connection)
            .await
            .unwrap();
        let overflow = sqlx::query("INSERT INTO truncate_probe VALUES ('too long')")
            .execute(&mut *connection)
            .await
            .unwrap_err();
        assert!(overflow.to_string().contains("Data too long"), "{overflow}");
        sqlx::query("INSERT INTO truncate_probe VALUES ('short')")
            .execute(&mut *connection)
            .await
            .unwrap();
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM truncate_probe")
            .fetch_one(&mut *connection)
            .await
            .unwrap();
        assert_eq!(count, 1);
        connections.push(connection);
    }
}

#[tokio::test]
#[ignore = "requires a running MySQL instance (run `docker-compose up -d` first)"]
async fn test_decimal_and_datetime_decoding() {
    use rust_decimal::Decimal;

    let executor = mysql_common::setup_executor()
        .await
        .expect("Failed to create executor");
    let create_table = Sql::new(
        r#"
            CREATE TABLE IF NOT EXISTS typed_values (
                id BIGINT PRIMARY KEY,
                amount DECIMAL(10, 2) NOT NULL,
                created_at DATETIME NOT NULL
            )
        "#
        .to_string(),
        vec![],
    );
    execute_all(&executor, &create_table)
        .await
        .expect("Failed to create typed_values table");

    let expected_amount = Decimal::new(12345, 2);
    let expected_dt = time::macros::datetime!(2026-03-30 12:34:56);

    let insert = Sql::new(
        "REPLACE INTO typed_values (id, amount, created_at) VALUES (?, ?, ?)".to_string(),
        vec![
            Value::I64(1),
            Value::Decimal(expected_amount),
            Value::DateTime(expected_dt),
        ],
    );
    execute_all(&executor, &insert)
        .await
        .expect("Failed to insert typed row");

    let select = Sql::new(
        "SELECT amount, created_at FROM typed_values WHERE id = ?".to_string(),
        vec![Value::I64(1)],
    );
    let rows = execute_all(&executor, &select)
        .await
        .expect("Failed to select typed row");

    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.get("amount"), Some(&Value::Decimal(expected_amount)));
    assert_eq!(row.get("created_at"), Some(&Value::DateTime(expected_dt)));
}

#[tokio::test]
#[ignore = "requires a running MySQL instance (run `docker-compose up -d` first)"]
async fn test_a_lock_that_cannot_be_taken_is_classified() {
    use nautilus_connector::SqlxErrorKind;

    let executor = mysql_common::setup_executor()
        .await
        .expect("Failed to create executor");
    let pool = executor.pool();
    sqlx::query("CREATE TABLE IF NOT EXISTS test_lock_probe (id INT PRIMARY KEY)")
        .execute(pool)
        .await
        .expect("create table");
    sqlx::query("INSERT IGNORE INTO test_lock_probe (id) VALUES (1)")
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
#[ignore = "requires a running MySQL instance (run `docker-compose up -d` first)"]
async fn test_creating_an_existing_table_or_index_is_a_duplicate_object() {
    use nautilus_connector::SqlxErrorKind;

    let executor = mysql_common::setup_executor()
        .await
        .expect("Failed to create executor");
    executor
        .execute_raw("DROP TABLE IF EXISTS test_dup_probe")
        .await
        .expect("drop table");
    executor
        .execute_raw("CREATE TABLE test_dup_probe (id INT PRIMARY KEY, email VARCHAR(64))")
        .await
        .expect("create table");
    executor
        .execute_raw("CREATE INDEX test_dup_probe_email ON test_dup_probe (email)")
        .await
        .expect("create index");

    for stmt in [
        "CREATE TABLE test_dup_probe (id INT PRIMARY KEY)",
        "CREATE INDEX test_dup_probe_email ON test_dup_probe (email)",
    ] {
        let err = executor.execute_raw(stmt).await.expect_err(stmt);
        assert_eq!(err.sqlx_kind(), SqlxErrorKind::DuplicateObject, "{err}");
    }

    let err = executor
        .execute_raw("INSERT INTO test_dup_probe (id) VALUES (1), (1)")
        .await
        .expect_err("duplicate row");
    assert_eq!(err.sqlx_kind(), SqlxErrorKind::UniqueConstraint, "{err}");

    executor
        .execute_raw("DROP TABLE test_dup_probe")
        .await
        .expect("drop table");
}

#[tokio::test]
#[ignore = "requires a running MySQL instance (run `docker-compose up -d` first)"]
async fn test_literal_keys_keep_their_backslashes_in_every_sql_mode() {
    use nautilus_core::{Expr, Select};
    use nautilus_dialect::{Dialect, MysqlDialect};
    use sqlx::{Connection, Row};

    let key = r"a\' OR 1=1 -- \b";
    let select = Select::from_table("test_literal_probe")
        .computed(
            Expr::json_build_object(vec![(
                key.to_string(),
                Expr::qualified_column("test_literal_probe", "id"),
            )]),
            "obj",
        )
        .build()
        .unwrap();
    let sql = MysqlDialect.render_select(&select).unwrap().text;

    let mut conn = sqlx::MySqlConnection::connect(&mysql_common::database_url())
        .await
        .expect("connection");
    for stmt in [
        "DROP TABLE IF EXISTS test_literal_probe",
        "CREATE TABLE test_literal_probe (id INT PRIMARY KEY)",
        "INSERT INTO test_literal_probe (id) VALUES (7)",
    ] {
        sqlx::query(stmt).execute(&mut conn).await.expect(stmt);
    }

    for mode in ["", ",NO_BACKSLASH_ESCAPES"] {
        let set_mode = format!("SET SESSION sql_mode = CONCAT(@@GLOBAL.sql_mode, '{mode}')");
        sqlx::query(sqlx::AssertSqlSafe(set_mode.as_str()))
            .execute(&mut conn)
            .await
            .expect("set sql_mode");
        let row = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
            .fetch_one(&mut conn)
            .await
            .unwrap_or_else(|e| panic!("[{mode}] {e}: {sql}"));
        let obj: serde_json::Value = row.try_get(0).expect("json column");
        assert_eq!(obj, json!({ key: 7 }), "[{mode}] {sql}");
    }

    sqlx::query("DROP TABLE test_literal_probe")
        .execute(&mut conn)
        .await
        .expect("drop table");
}
