use nautilus_engine::{EngineState, handlers};
use nautilus_migrate::{DatabaseProvider, DdlGenerator};
use nautilus_protocol::{RowSet, RpcRequest, RpcResponse};
use nautilus_schema::validate_schema_source;
use tempfile::TempDir;

pub fn parse_ir(source: &str) -> nautilus_schema::ir::SchemaIr {
    validate_schema_source(source)
        .expect("validation failed")
        .ir
}

fn sqlite_db_url(prefix: &str) -> (String, TempDir) {
    let dir = tempfile::Builder::new()
        .prefix(prefix)
        .tempdir()
        .expect("failed to create sqlite test directory");

    let path = dir.path().join("test.db");
    std::fs::File::create(&path).expect("failed to create sqlite test file");
    let url = format!("sqlite:///{}", path.to_string_lossy().replace('\\', "/"));
    (url, dir)
}

pub async fn sqlite_state(prefix: &str, schema_source: &str) -> (EngineState, TempDir) {
    let schema = parse_ir(schema_source);
    let (database_url, temp_dir) = sqlite_db_url(prefix);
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

#[allow(dead_code)]
pub async fn call_rpc_response(
    state: &EngineState,
    method: &str,
    params: serde_json::Value,
) -> RpcResponse {
    handlers::handle_request_inline(
        state,
        RpcRequest {
            jsonrpc: "2.0".to_string(),
            id: None,
            method: method.to_string(),
            params: serde_json::value::to_raw_value(&params).expect("params should serialize"),
            trace_context: None,
        },
    )
    .await
}

#[allow(dead_code)]
pub async fn call_embedded(
    state: &EngineState,
    method: &str,
    params: serde_json::Value,
) -> handlers::EmbeddedResponse {
    handlers::handle_request_embedded(
        state,
        RpcRequest {
            jsonrpc: "2.0".to_string(),
            id: None,
            method: method.to_string(),
            params: serde_json::value::to_raw_value(&params).expect("params should serialize"),
            trace_context: None,
        },
    )
    .await
    .unwrap_or_else(|error| panic!("embedded {method} failed: {error}"))
}

#[allow(dead_code)]
pub async fn call_rpc_json(
    state: &EngineState,
    method: &str,
    params: serde_json::Value,
) -> serde_json::Value {
    let response = call_rpc_response(state, method, params).await;
    if let Some(error) = response.error {
        panic!("RPC {method} failed ({}): {}", error.code, error.message);
    }

    let result = serde_json::from_slice(response.result.expect("missing rpc result").as_bytes())
        .expect("failed to parse rpc result");
    keyed_result(result)
}

/// A result with its rows as version 1 writes them: a row set, in the result
/// or in each result of a batch, becomes `"data"` with one object per row.
#[allow(dead_code)]
pub fn keyed_result(mut result: serde_json::Value) -> serde_json::Value {
    if let Some(results) = result.get_mut("results").and_then(|r| r.as_array_mut()) {
        for each in results {
            *each = keyed_result(each.take());
        }
        return result;
    }
    let Some(object) = result.as_object_mut() else {
        return result;
    };
    if !(object.contains_key("columns") && object.contains_key("rows")) {
        return result;
    }
    let rows = RowSet {
        columns: serde_json::from_value(object.remove("columns").unwrap())
            .expect("row set columns"),
        rows: serde_json::from_value(object.remove("rows").unwrap()).expect("row set rows"),
    };
    let keyed = rows.into_keyed().expect("rows that match their columns");
    object.insert("data".to_string(), serde_json::Value::Array(keyed));
    result
}
