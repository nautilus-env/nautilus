//! Verify MySQL isolation through the engine's transaction registry.
//!
//! Each protocol isolation level is checked on the server for both commit and
//! rollback. Reusing one pooled connection verifies that subsequent transactions
//! return to default isolation while preserving only committed writes.

#[allow(dead_code)]
mod common;
#[path = "../../nautilus-connector/tests/common/mysql_isolation.rs"]
mod mysql_isolation;

use std::time::Duration;

use nautilus_connector::ConnectorPoolOptions;
use nautilus_dialect::Sql;
use nautilus_engine::{EngineState, state::DatabaseClient};
use nautilus_migrate::{DatabaseProvider, DdlGenerator};
use nautilus_protocol::{IsolationLevel, PROTOCOL_VERSION};
use serde_json::json;

#[tokio::test]
#[ignore = "requires dedicated MySQL with performance_schema access via MYSQL_URL"]
async fn engine_mysql_isolation_is_effective_and_connection_is_reused() {
    let observer = mysql_isolation::observer().await;
    let schema = nautilus_schema::validate_schema_source(
        r#"
datasource db {
  provider = "mysql"
  url = env("DATABASE_URL")
}

model Probe {
  id Int @id
}
"#,
    )
    .unwrap()
    .ir;
    let state = EngineState::new_with_pool_options(
        schema,
        mysql_isolation::database_url(),
        None,
        ConnectorPoolOptions::new().max_connections(1),
    )
    .await
    .unwrap();
    let DatabaseClient::Mysql(client) = state.client() else {
        panic!("expected MySQL client");
    };
    let pool = client.executor().pool();
    let id = mysql_isolation::connection_id(pool).await;
    client
        .executor()
        .execute_raw("CREATE TEMPORARY TABLE isolation_probe (value INT) ENGINE=InnoDB")
        .await
        .unwrap();
    let mut committed = 0i64;

    for level in [
        IsolationLevel::ReadUncommitted,
        IsolationLevel::ReadCommitted,
        IsolationLevel::RepeatableRead,
        IsolationLevel::Serializable,
    ] {
        for commit in [true, false] {
            state
                .begin_transaction("override".to_string(), Duration::from_secs(10), Some(level))
                .await
                .unwrap();
            mysql_isolation::assert_level(&observer, id, level.as_sql()).await;
            state
                .execute_query_on(
                    &Sql::new("INSERT INTO isolation_probe VALUES (1)".to_string(), vec![]),
                    "isolation probe",
                    Some("override"),
                )
                .await
                .unwrap();
            if commit {
                state.commit_transaction("override").await.unwrap();
                committed += 1;
            } else {
                state.rollback_transaction("override").await.unwrap();
            }
            assert_eq!(mysql_isolation::connection_id(pool).await, id);
            let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM isolation_probe")
                .fetch_one(pool)
                .await
                .unwrap();
            assert_eq!(rows, committed);
            state
                .begin_transaction("default".to_string(), Duration::from_secs(10), None)
                .await
                .unwrap();
            mysql_isolation::assert_level(&observer, id, "REPEATABLE READ").await;
            state.rollback_transaction("default").await.unwrap();
            assert_eq!(mysql_isolation::connection_id(pool).await, id);
        }
    }
}

#[tokio::test]
#[ignore = "requires MySQL; set NAUTILUS_TEST_MYSQL_URL"]
async fn mysql_returning_uses_current_rows_that_match_the_write() {
    let url = std::env::var("NAUTILUS_TEST_MYSQL_URL").expect("set NAUTILUS_TEST_MYSQL_URL");
    let table = format!("mutation_targets_{}", uuid::Uuid::new_v4().simple());
    let ir = common::parse_ir(&format!(
        r#"datasource db {{
  provider = "mysql"
  url = env("DATABASE_URL")
}}
model Item {{
  id Int @id
  label String
  @@map("{table}")
}}"#
    ));
    let ddl = DdlGenerator::new(DatabaseProvider::Mysql)
        .generate_create_tables(&ir)
        .unwrap();
    let state = EngineState::new(ir, url, None).await.unwrap();
    state.execute_ddl_sql(ddl).await.unwrap();
    state
        .execute_affected_on(
            &Sql::new(
                format!("INSERT INTO `{table}` VALUES (1, 'before')"),
                vec![],
            ),
            "seed row",
            None,
        )
        .await
        .unwrap();

    let tx = "repeatable-read";
    state
        .begin_transaction(
            tx.into(),
            Duration::from_secs(10),
            Some(IsolationLevel::RepeatableRead),
        )
        .await
        .unwrap();
    let read = common::call_rpc_json(&state, "query.findUnique", json!({
        "protocolVersion": PROTOCOL_VERSION, "model": "Item", "transactionId": tx, "filter": {"id": 1},
    })).await;
    assert_eq!(read["data"][0][format!("{table}__label")], "before");
    state
        .execute_affected_on(
            &Sql::new(format!("UPDATE `{table}` SET label = 'after'"), vec![]),
            "commit competing update",
            None,
        )
        .await
        .unwrap();

    for method in ["query.update", "query.delete"] {
        let mut params = json!({
            "protocolVersion": PROTOCOL_VERSION, "model": "Item", "transactionId": tx,
            "filter": {"label": "before"}, "returnData": true,
        });
        if method == "query.update" {
            params["data"] = json!({"label": "wrong"});
        }
        let result = common::call_rpc_json(&state, method, params).await;
        assert_eq!(result["count"], 0, "{method}");
        assert_eq!(result["data"], json!([]), "{method}");
    }
    state.commit_transaction(tx).await.unwrap();

    let deleted = common::call_rpc_json(&state, "query.delete", json!({
        "protocolVersion": PROTOCOL_VERSION, "model": "Item", "filter": {"id": 1}, "returnData": true,
    })).await;
    assert_eq!(deleted["count"], 1);
    assert_eq!(deleted["data"][0][format!("{table}__label")], "after");
    state
        .execute_ddl_sql(vec![format!("DROP TABLE `{table}`")])
        .await
        .unwrap();
}
