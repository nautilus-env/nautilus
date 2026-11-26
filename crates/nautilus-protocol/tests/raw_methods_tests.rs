//! Contracts of the raw SQL methods.

use nautilus_protocol::*;
use serde_json::json;

#[test]
fn test_raw_method_names() {
    assert_eq!(QUERY_RAW, "query.queryRaw");
    assert_eq!(EXECUTE_RAW, "query.executeRaw");
}

#[test]
fn test_raw_sql_params_take_whole_text_and_default_to_no_params() {
    let params: RawSqlParams =
        serde_json::from_value(json!({"protocolVersion": 2, "sql": "SELECT 1"})).unwrap();
    assert_eq!(params.sql, RawSql::Text("SELECT 1".to_string()));
    assert!(params.params.is_empty());
    assert!(params.param_types.is_empty());
    assert!(params.transaction_id.is_none());
}

#[test]
fn test_raw_sql_params_take_pieces_and_typed_params() {
    let params: RawSqlParams = serde_json::from_value(json!({
        "protocolVersion": 2,
        "sql": ["SELECT * FROM posts WHERE created_at > ", " AND id = ", ""],
        "params": ["2026-01-02T03:04:05Z", 7],
        "paramTypes": ["DateTimeTz", null],
        "transactionId": "tx-1",
    }))
    .unwrap();
    assert_eq!(
        params.sql,
        RawSql::Pieces(vec![
            "SELECT * FROM posts WHERE created_at > ".to_string(),
            " AND id = ".to_string(),
            String::new(),
        ])
    );
    assert_eq!(params.params, vec![json!("2026-01-02T03:04:05Z"), json!(7)]);
    assert_eq!(
        params.param_types,
        vec![Some(RawParamType::DateTimeTz), None]
    );
    assert_eq!(params.transaction_id.as_deref(), Some("tx-1"));
}

#[test]
fn test_raw_sql_params_round_trip_and_leave_out_what_is_empty() {
    let json = serde_json::to_value(RawSqlParams {
        protocol_version: 2,
        sql: RawSql::Text("SELECT * FROM users WHERE id = ? AND name = ?".to_string()),
        params: vec![json!(7), json!("Alice")],
        param_types: Vec::new(),
        transaction_id: None,
    })
    .unwrap();
    assert_eq!(
        json,
        json!({
            "protocolVersion": 2,
            "sql": "SELECT * FROM users WHERE id = ? AND name = ?",
            "params": [7, "Alice"],
        })
    );
}

#[test]
fn test_every_raw_param_type_keeps_its_field_type_name() {
    let names = [
        "BigInt",
        "Bytes",
        "Date",
        "DateTime",
        "DateTimeTz",
        "Decimal",
        "Interval",
        "Time",
        "Uuid",
    ];
    for name in names {
        let parsed: RawParamType = serde_json::from_value(json!(name)).unwrap();
        assert_eq!(serde_json::to_value(parsed).unwrap(), json!(name));
    }
}

#[test]
fn test_raw_sql_params_reject_what_they_do_not_know() {
    let not_sql = serde_json::from_value::<RawSqlParams>(json!({
        "protocolVersion": 2,
        "sql": 7,
    }))
    .unwrap_err();
    assert!(
        not_sql.to_string().contains("`sql` must be a string"),
        "{not_sql}"
    );

    let unknown_type = serde_json::from_value::<RawSqlParams>(json!({
        "protocolVersion": 2,
        "sql": "SELECT ?",
        "params": ["x"],
        "paramTypes": ["Text"],
    }))
    .unwrap_err();
    assert!(unknown_type.to_string().contains("Text"), "{unknown_type}");

    let misspelled = serde_json::from_value::<RawSqlParams>(json!({
        "protocolVersion": 2,
        "sql": "SELECT ?",
        "param": [1],
    }))
    .unwrap_err();
    assert!(misspelled.to_string().contains("param"), "{misspelled}");
}
