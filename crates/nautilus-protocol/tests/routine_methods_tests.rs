//! Contracts of the methods that call functions and procedures.

use nautilus_protocol::*;
use serde_json::json;

#[test]
fn test_routine_method_names() {
    assert_eq!(QUERY_CALL_FUNCTION, "query.callFunction");
    assert_eq!(QUERY_CALL_PROCEDURE, "query.callProcedure");
}

#[test]
fn test_call_params_name_an_overload_and_its_arguments() {
    let params: CallRoutineParams = serde_json::from_value(json!({
        "protocolVersion": 2,
        "schema": "app",
        "name": "posts_by_mood",
        "argTypes": ["\"mood\"", "integer"],
        "args": {"wanted": "Happy"},
        "transactionId": "tx-1",
    }))
    .unwrap();
    assert_eq!(params.schema.as_deref(), Some("app"));
    assert_eq!(params.name, "posts_by_mood");
    assert_eq!(params.arg_types, vec!["\"mood\"", "integer"]);
    assert_eq!(params.args.get("wanted"), Some(&json!("Happy")));
    assert_eq!(params.transaction_id.as_deref(), Some("tx-1"));
}

#[test]
fn test_call_params_default_to_no_arguments_and_leave_out_what_is_empty() {
    let params: CallRoutineParams =
        serde_json::from_value(json!({"protocolVersion": 2, "name": "ping"})).unwrap();
    assert!(params.schema.is_none());
    assert!(params.arg_types.is_empty());
    assert!(params.args.is_empty());
    assert_eq!(
        serde_json::to_value(&params).unwrap(),
        json!({"protocolVersion": 2, "name": "ping", "argTypes": [], "args": {}})
    );
}

#[test]
fn test_call_params_refuse_unknown_fields() {
    let error = serde_json::from_value::<CallRoutineParams>(json!({
        "protocolVersion": 2,
        "name": "ping",
        "arguments": {},
    }))
    .unwrap_err();
    assert!(
        error.to_string().contains("unknown field `arguments`"),
        "{error}"
    );
}
