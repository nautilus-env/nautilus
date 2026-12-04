use nautilus_connector::Row;
use nautilus_core::Value;
use nautilus_engine::conversion::{
    ValueHint, check_protocol_version, data_result, ensure_scalar_input, holds_structured_json,
    json_to_value, json_to_value_field, normalize_row_with_hints, normalize_rows_with_hints,
    to_snake_case,
};
use nautilus_protocol::{MIN_PROTOCOL_VERSION, PROTOCOL_VERSION, RowFormat, RowSet};
use nautilus_schema::ir::{ResolvedFieldType, ScalarType};
use serde_json::json;

#[test]
fn xml_inputs_bind_as_xml_and_reject_non_string_values() {
    let field_type = ResolvedFieldType::Scalar(ScalarType::Xml);
    assert_eq!(
        json_to_value_field(&json!("<a/>"), &field_type).unwrap(),
        Value::Extension {
            value: "<a/>".into(),
            type_name: "xml".into()
        }
    );
    assert_eq!(
        json_to_value_field(&json!(null), &field_type).unwrap(),
        Value::Null
    );
    for input in [
        json!(true),
        json!(1),
        json!(["<a/>"]),
        json!({"xml": "<a/>"}),
    ] {
        assert!(matches!(
            json_to_value_field(&input, &field_type),
            Err(nautilus_protocol::ProtocolError::InvalidParams(_))
        ));
    }
}

#[test]
fn datetime_inputs_must_parse_as_a_date_and_time() {
    let field_type = ResolvedFieldType::Scalar(ScalarType::DateTime);
    for (input, expected) in [
        ("2026-01-02T03:04:05Z", "2026-01-02T03:04:05"),
        ("2026-01-02T03:04:00+00:00", "2026-01-02T03:04:00"),
        ("2026-01-02 03:04:05.25", "2026-01-02T03:04:05.250"),
    ] {
        match json_to_value_field(&json!(input), &field_type).unwrap() {
            Value::DateTime(value) => assert_eq!(
                nautilus_core::IsoDateTime(value).to_string(),
                expected,
                "{input}"
            ),
            other => panic!("{input} should be a DateTime, got {other:?}"),
        }
    }
    assert_eq!(
        json_to_value_field(&json!(null), &field_type).unwrap(),
        Value::Null
    );
    for input in [
        json!("not a date"),
        json!("2026-01-02T03:04Z"),
        json!(1_767_323_045),
        json!(true),
        json!({ "at": "2026-01-02T03:04:05Z" }),
    ] {
        let error = json_to_value_field(&input, &field_type).unwrap_err();
        assert!(
            error.to_string().contains("is not a valid DateTime value"),
            "{input}: {error}"
        );
    }
}

#[test]
fn bytes_inputs_decode_base64_and_preserve_null_and_empty_values() {
    let field_type = ResolvedFieldType::Scalar(ScalarType::Bytes);
    assert_eq!(
        json_to_value_field(&json!("AP8QgA=="), &field_type).unwrap(),
        Value::Bytes(vec![0, 255, 16, 128])
    );
    assert_eq!(
        json_to_value_field(&json!(""), &field_type).unwrap(),
        Value::Bytes(vec![])
    );
    assert_eq!(
        json_to_value_field(&json!(null), &field_type).unwrap(),
        Value::Null
    );
    assert_eq!(
        json_to_value_field(
            &json!("AP8QgA=="),
            &ResolvedFieldType::Scalar(ScalarType::String)
        )
        .unwrap(),
        Value::String("AP8QgA==".to_string())
    );
}

#[test]
fn bytes_inputs_reject_invalid_base64_and_non_string_values() {
    let field_type = ResolvedFieldType::Scalar(ScalarType::Bytes);
    for input in [
        json!("not base64!"),
        json!("/w"),
        json!(1),
        json!([0, 255]),
        json!({"value": "AP8="}),
    ] {
        let error = json_to_value_field(&input, &field_type).unwrap_err();
        assert!(matches!(
            error,
            nautilus_protocol::ProtocolError::InvalidParams(_)
        ));
    }
}

#[test]
fn snake_case_basic_camel() {
    assert_eq!(to_snake_case("createdAt"), "created_at");
}

#[test]
fn snake_case_already_snake() {
    assert_eq!(to_snake_case("already_snake"), "already_snake");
}

#[test]
fn snake_case_pascal() {
    assert_eq!(to_snake_case("PascalCaseWord"), "pascal_case_word");
}

#[test]
fn snake_case_single_word() {
    assert_eq!(to_snake_case("name"), "name");
}

#[test]
fn snake_case_empty() {
    assert_eq!(to_snake_case(""), "");
}

#[test]
fn snake_case_uppercase_initial() {
    assert_eq!(to_snake_case("ID"), "i_d");
}

#[test]
fn json_to_value_null() {
    let val = json_to_value(&json!(null)).unwrap();
    assert_eq!(val, Value::Null);
}

#[test]
fn json_to_value_bool_true() {
    let val = json_to_value(&json!(true)).unwrap();
    assert_eq!(val, Value::Bool(true));
}

#[test]
fn json_to_value_bool_false() {
    let val = json_to_value(&json!(false)).unwrap();
    assert_eq!(val, Value::Bool(false));
}

#[test]
fn json_to_value_i32_range() {
    let val = json_to_value(&json!(42)).unwrap();
    assert_eq!(val, Value::I32(42));
}

#[test]
fn json_to_value_i64_range() {
    let big = i64::MAX;
    let val = json_to_value(&json!(big)).unwrap();
    assert_eq!(val, Value::I64(big));
}

#[test]
fn json_to_value_float() {
    let val = json_to_value(&json!(core::f64::consts::PI)).unwrap();
    assert_eq!(val, Value::F64(core::f64::consts::PI));
}

#[test]
fn json_to_value_string() {
    let val = json_to_value(&json!("hello")).unwrap();
    assert_eq!(val, Value::String("hello".to_string()));
}

#[test]
fn uuid_spellings_bind_as_text_without_a_uuid_field() {
    let inputs = [
        "d41d8cd98f00b204e9800998ecf8427e",
        "550E8400-E29B-41D4-A716-446655440000",
        "{550e8400-e29b-41d4-a716-446655440000}",
        "urn:uuid:550e8400-e29b-41d4-a716-446655440000",
    ];
    for input in inputs {
        let value = json!(input);
        let text = Value::String(input.to_string());
        assert_eq!(json_to_value(&value).unwrap(), text);
        for scalar in [ScalarType::String, ScalarType::VarChar { length: 64 }] {
            assert_eq!(
                json_to_value_field(&value, &ResolvedFieldType::Scalar(scalar)).unwrap(),
                text
            );
        }
        assert_eq!(
            json_to_value_field(
                &value,
                &ResolvedFieldType::Scalar(ScalarType::Char { length: 64 })
            )
            .unwrap(),
            Value::Extension {
                value: input.to_string(),
                type_name: "bpchar".to_string()
            }
        );
        assert_eq!(
            json_to_value_field(&value, &ResolvedFieldType::Scalar(ScalarType::Uuid)).unwrap(),
            Value::Uuid(uuid::Uuid::parse_str(input).unwrap())
        );
    }
}

#[test]
fn json_to_value_array() {
    let val = json_to_value(&json!([1, 2, 3])).unwrap();
    assert_eq!(
        val,
        Value::Array(vec![Value::I32(1), Value::I32(2), Value::I32(3)])
    );
}

#[test]
fn json_to_value_object() {
    let obj = json!({"key": "value"});
    let val = json_to_value(&obj).unwrap();
    assert_eq!(val, Value::Json(obj));
}

#[test]
fn json_to_value_field_binds_a_bigint_as_i64_whatever_its_magnitude() {
    let bigint = ResolvedFieldType::Scalar(ScalarType::BigInt);
    for (input, expected) in [
        (json!(1), 1_i64),
        (json!(-1), -1),
        (json!(1_i64 << 40), 1 << 40),
        (json!(i64::MAX), i64::MAX),
        (json!(7.0), 7),
    ] {
        assert_eq!(
            json_to_value_field(&input, &bigint).unwrap(),
            Value::I64(expected)
        );
    }
}

#[test]
fn json_to_value_field_keeps_an_int_within_32_bits() {
    let int = ResolvedFieldType::Scalar(ScalarType::Int);
    assert_eq!(
        json_to_value_field(&json!(i32::MIN), &int).unwrap(),
        Value::I32(i32::MIN)
    );
    assert_eq!(
        json_to_value_field(&json!(3.0), &int).unwrap(),
        Value::I32(3)
    );

    for input in [json!(i64::from(i32::MAX) + 1), json!(2.5), json!(u64::MAX)] {
        let err = json_to_value_field(&input, &int).unwrap_err();
        assert!(
            err.to_string().contains("is not a valid Int"),
            "unexpected error for {input}: {err}"
        );
    }
    let err = json_to_value_field(
        &json!(u64::MAX),
        &ResolvedFieldType::Scalar(ScalarType::BigInt),
    )
    .unwrap_err();
    assert!(err.to_string().contains("is not a valid BigInt"), "{err}");
}

#[test]
fn json_to_value_field_binds_every_number_of_a_float_as_f64() {
    let float = ResolvedFieldType::Scalar(ScalarType::Float);
    for (input, expected) in [
        (json!(1), 1.0),
        (json!(-3), -3.0),
        (json!(2.5), 2.5),
        (json!(i64::MAX), i64::MAX as f64),
    ] {
        assert_eq!(
            json_to_value_field(&input, &float).unwrap(),
            Value::F64(expected)
        );
    }
}

#[test]
fn json_to_value_field_reads_a_decimal_number_from_its_json_text() {
    let decimal = ResolvedFieldType::Scalar(ScalarType::Decimal {
        precision: 10,
        scale: 2,
    });
    for (input, expected) in [
        (json!(1), "1"),
        (json!(2.5), "2.5"),
        (json!(-0.1), "-0.1"),
        (json!(1e20), "100000000000000000000"),
        (json!(1.5e-7), "0.00000015"),
    ] {
        assert_eq!(
            json_to_value_field(&input, &decimal).unwrap(),
            Value::Decimal(expected.parse().unwrap()),
            "input: {input}"
        );
    }
    assert_eq!(
        json_to_value_field(&json!(1e40), &decimal).unwrap(),
        Value::WideDecimal(format!("1{}", "0".repeat(40)))
    );
}

#[test]
fn json_to_value_field_reads_a_decimal_string_in_scientific_notation() {
    let decimal = ResolvedFieldType::Scalar(ScalarType::Decimal {
        precision: 10,
        scale: 2,
    });
    for (input, expected) in [("12.50", "12.50"), ("1E+3", "1000"), ("1E-7", "0.0000001")] {
        assert_eq!(
            json_to_value_field(&json!(input), &decimal).unwrap(),
            Value::Decimal(expected.parse().unwrap()),
            "input: {input}"
        );
    }
}

#[test]
fn json_to_value_field_refuses_an_integer_spelled_as_a_float_past_2_pow_53() {
    let bigint = ResolvedFieldType::Scalar(ScalarType::BigInt);
    assert_eq!(
        json_to_value_field(&json!(9_007_199_254_740_992.0), &bigint).unwrap(),
        Value::I64(1 << 53)
    );
    let below_i64: serde_json::Value = serde_json::from_str("-9223372036854775809").unwrap();
    for input in [below_i64, json!(9.2e18), json!(-1e19)] {
        let err = json_to_value_field(&input, &bigint).unwrap_err();
        assert!(err.to_string().contains("is not a valid BigInt"), "{err}");
    }
}

#[test]
fn numbers_booleans_and_uuids_refuse_a_value_spelled_as_another_type() {
    let decimal = ScalarType::Decimal {
        precision: 10,
        scale: 2,
    };
    for (scalar, input, name) in [
        (ScalarType::Int, json!("1234"), "Int"),
        (ScalarType::Int, json!(true), "Int"),
        (ScalarType::Int, json!({ "in": [1, 2] }), "Int"),
        (ScalarType::BigInt, json!("12345678"), "BigInt"),
        (ScalarType::SmallInt, json!("7"), "SmallInt"),
        (ScalarType::Float, json!("12345678"), "Float"),
        (ScalarType::Float, json!("NaN"), "Float"),
        (ScalarType::Boolean, json!("f"), "Boolean"),
        (ScalarType::Boolean, json!(2), "Boolean"),
        (decimal, json!(true), "Decimal"),
        (decimal, json!("12.5.0"), "Decimal"),
        (ScalarType::Uuid, json!("0123456789abcdef"), "Uuid"),
        (ScalarType::Uuid, json!(7), "Uuid"),
    ] {
        let error = json_to_value_field(&input, &ResolvedFieldType::Scalar(scalar)).unwrap_err();
        assert!(
            error
                .to_string()
                .contains(&format!("is not a valid {name} value; expected")),
            "{input}: {error}"
        );
    }
    for scalar in [
        ScalarType::Int,
        ScalarType::BigInt,
        ScalarType::SmallInt,
        ScalarType::Float,
        decimal,
        ScalarType::Boolean,
        ScalarType::Uuid,
    ] {
        assert_eq!(
            json_to_value_field(&json!(null), &ResolvedFieldType::Scalar(scalar)).unwrap(),
            Value::Null
        );
    }
    assert_eq!(
        json_to_value_field(
            &json!(false),
            &ResolvedFieldType::Scalar(ScalarType::Boolean)
        )
        .unwrap(),
        Value::Bool(false)
    );
    assert_eq!(
        json_to_value_field(
            &json!("123e4567e89b12d3a456426614174000"),
            &ResolvedFieldType::Scalar(ScalarType::Uuid)
        )
        .unwrap(),
        Value::Uuid("123e4567-e89b-12d3-a456-426614174000".parse().unwrap())
    );
}

#[test]
fn json_and_jsonb_fields_accept_objects_and_arrays() {
    for scalar in [ScalarType::Json, ScalarType::Jsonb] {
        let field_type = ResolvedFieldType::Scalar(scalar);
        assert!(holds_structured_json(&field_type, false));
        for input in [json!({"a": 1}), json!([1, 2])] {
            assert!(ensure_scalar_input(&input, &field_type, false, "payload").is_ok());
        }
    }
    let text = ResolvedFieldType::Scalar(ScalarType::String);
    assert!(ensure_scalar_input(&json!({"a": 1}), &text, false, "label").is_err());
}

#[test]
fn json_to_value_field_hstore_object() {
    let val = json_to_value_field(
        &json!({"display_name": "Bob", "nickname": null}),
        &ResolvedFieldType::Scalar(ScalarType::Hstore),
    )
    .unwrap();
    assert_eq!(
        val,
        Value::Hstore(std::collections::BTreeMap::from([
            ("display_name".to_string(), Some("Bob".to_string())),
            ("nickname".to_string(), None),
        ]))
    );
}

#[test]
fn json_to_value_field_hstore_array_of_objects() {
    let val = json_to_value_field(
        &json!([
            {"display_name": "Bob", "nickname": null},
            {"display_name": "OpenAI", "nickname": "oai"}
        ]),
        &ResolvedFieldType::Scalar(ScalarType::Hstore),
    )
    .unwrap();
    assert_eq!(
        val,
        Value::Array(vec![
            Value::Hstore(std::collections::BTreeMap::from([
                ("display_name".to_string(), Some("Bob".to_string())),
                ("nickname".to_string(), None),
            ])),
            Value::Hstore(std::collections::BTreeMap::from([
                ("display_name".to_string(), Some("OpenAI".to_string())),
                ("nickname".to_string(), Some("oai".to_string())),
            ])),
        ])
    );
}

#[test]
fn json_to_value_field_hstore_rejects_non_string_values() {
    let err = json_to_value_field(
        &json!({"display_name": 42}),
        &ResolvedFieldType::Scalar(ScalarType::Hstore),
    )
    .unwrap_err();
    assert!(matches!(
        err,
        nautilus_protocol::ProtocolError::InvalidParams(_)
    ));
    assert!(err.to_string().contains("strings or nulls"));
}

#[test]
fn json_to_value_field_vector_array() {
    let val = json_to_value_field(
        &json!([0.1, 0.2, 0.3]),
        &ResolvedFieldType::Scalar(ScalarType::Vector { dimension: 3 }),
    )
    .unwrap();
    assert_eq!(val, Value::Vector(vec![0.1, 0.2, 0.3]));
}

#[test]
fn json_to_value_field_vector_rejects_wrong_dimension() {
    let err = json_to_value_field(
        &json!([0.1, 0.2]),
        &ResolvedFieldType::Scalar(ScalarType::Vector { dimension: 3 }),
    )
    .unwrap_err();
    assert!(err.to_string().contains("schema requires 3"));
}

#[test]
fn json_to_value_field_postgis_spatial_strings() {
    let geom = json_to_value_field(
        &json!("POINT(1 2)"),
        &ResolvedFieldType::Scalar(ScalarType::Geometry),
    )
    .unwrap();
    let geog = json_to_value_field(
        &json!("SRID=4326;POINT(1 2)"),
        &ResolvedFieldType::Scalar(ScalarType::Geography),
    )
    .unwrap();

    assert_eq!(geom, Value::Geometry("POINT(1 2)".to_string()));
    assert_eq!(geog, Value::Geography("SRID=4326;POINT(1 2)".to_string()));
}

#[test]
fn json_to_value_field_postgis_spatial_array() {
    let val = json_to_value_field(
        &json!(["POINT(1 2)", "POINT(3 4)"]),
        &ResolvedFieldType::Scalar(ScalarType::Geometry),
    )
    .unwrap();

    assert_eq!(
        val,
        Value::Array(vec![
            Value::Geometry("POINT(1 2)".to_string()),
            Value::Geometry("POINT(3 4)".to_string()),
        ])
    );
}

const KEYED: RowFormat = RowFormat::for_version(MIN_PROTOCOL_VERSION);
const COMPACT: RowFormat = RowFormat::for_version(PROTOCOL_VERSION);

/// The rows of a version 1 result, after checking that the version 2 result
/// for them keys back to the same objects.
fn data_rows(rows: &[Row]) -> Vec<serde_json::Value> {
    let result = data_result(rows, KEYED).unwrap();
    let mut body: serde_json::Value = serde_json::from_slice(result.as_bytes()).unwrap();
    let keyed = match body["data"].take() {
        serde_json::Value::Array(rows) => rows,
        other => panic!("data should be an array: {other}"),
    };
    let compact: RowSet =
        serde_json::from_slice(data_result(rows, COMPACT).unwrap().as_bytes()).unwrap();
    assert_eq!(compact.into_keyed().unwrap(), keyed);
    keyed
}

#[test]
fn data_result_empty() {
    assert_eq!(
        data_result(&[], KEYED).unwrap().as_bytes(),
        br#"{"data":[]}"#
    );
    assert_eq!(
        data_result(&[], COMPACT).unwrap().as_bytes(),
        br#"{"columns":[],"rows":[]}"#
    );
}

#[test]
fn data_result_single_row() {
    let row = Row::new(vec![
        ("id".to_string(), Value::I64(1)),
        ("name".to_string(), Value::String("Alice".to_string())),
    ]);
    let parsed = data_rows(&[row]);
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0]["id"], json!(1));
    assert_eq!(parsed[0]["name"], json!("Alice"));
}

#[test]
fn data_result_multiple_rows() {
    let rows = vec![
        Row::new(vec![("x".to_string(), Value::I32(10))]),
        Row::new(vec![("x".to_string(), Value::I32(20))]),
    ];
    assert_eq!(
        data_result(&rows, KEYED).unwrap().as_bytes(),
        br#"{"data":[{"x":10},{"x":20}]}"#
    );
    assert_eq!(
        data_result(&rows, COMPACT).unwrap().as_bytes(),
        br#"{"columns":["x"],"rows":[[10],[20]]}"#
    );
}

#[test]
fn data_result_uses_plain_json_for_enum_values() {
    let row = Row::new(vec![(
        "role".to_string(),
        Value::Enum {
            value: "USER".to_string(),
            type_name: "role".to_string(),
        },
    )]);
    assert_eq!(data_rows(&[row]), vec![json!({ "role": "USER" })]);
}

#[test]
fn normalize_row_with_hints_parses_schema_aware_values() {
    let row = Row::new(vec![
        ("price".to_string(), Value::F64(12.34)),
        ("sum".to_string(), Value::F32(0.3)),
        (
            "profile".to_string(),
            Value::String(r#"{"name":"Alice","active":true}"#.to_string()),
        ),
        (
            "external_id".to_string(),
            Value::String("550e8400-e29b-41d4-a716-446655440000".to_string()),
        ),
        (
            "created_at".to_string(),
            Value::String("2026-03-30T12:34:56Z".to_string()),
        ),
    ]);

    let normalized = normalize_row_with_hints(
        row,
        &[
            Some(ValueHint::Decimal),
            Some(ValueHint::Float),
            Some(ValueHint::Json),
            Some(ValueHint::Uuid),
            Some(ValueHint::DateTime),
        ],
    )
    .unwrap();

    assert_eq!(
        normalized.get("price"),
        Some(&Value::Decimal(rust_decimal::Decimal::new(1234, 2)))
    );
    assert_eq!(normalized.get("sum"), Some(&Value::F64(f64::from(0.3_f32))));
    assert_eq!(
        normalized.get("profile"),
        Some(&Value::Json(json!({"name":"Alice","active":true})))
    );
    assert_eq!(
        normalized.get("external_id"),
        Some(&Value::Uuid(
            uuid::Uuid::parse_str("550e8400-e29b-41d4-a716-446655440000").unwrap()
        ))
    );
    assert_eq!(
        normalized.get("created_at"),
        Some(&Value::DateTime(
            time::macros::datetime!(2026-03-30 12:34:56)
        ))
    );
}

#[test]
fn normalize_rows_with_hints_rejects_invalid_json() {
    let rows = vec![Row::new(vec![(
        "profile".to_string(),
        Value::String("not-json".to_string()),
    )])];

    let err = normalize_rows_with_hints(rows, &[Some(ValueHint::Json)]).unwrap_err();
    assert!(matches!(
        err,
        nautilus_protocol::ProtocolError::DatabaseExecution(_)
    ));
    assert!(err.to_string().contains("profile"));
}

#[test]
fn normalize_row_with_hints_returns_original_row_when_all_hints_are_none() {
    let row = Row::new(vec![
        ("id".to_string(), Value::I64(1)),
        ("payload".to_string(), Value::Bytes(vec![1, 2, 3])),
    ]);
    let id_name_ptr = row.columns()[0].0.as_ptr();
    let payload_name_ptr = row.columns()[1].0.as_ptr();
    let payload_value_ptr = match &row.columns()[1].1 {
        Value::Bytes(bytes) => bytes.as_ptr(),
        other => panic!("expected bytes value, got {other:?}"),
    };

    let normalized = normalize_row_with_hints(row, &[None, None]).unwrap();

    assert_eq!(normalized.columns()[0].0.as_ptr(), id_name_ptr);
    assert_eq!(normalized.columns()[1].0.as_ptr(), payload_name_ptr);
    match &normalized.columns()[1].1 {
        Value::Bytes(bytes) => assert_eq!(bytes.as_ptr(), payload_value_ptr),
        _ => panic!("expected bytes value"),
    }
    assert_eq!(normalized.get("id"), Some(&Value::I64(1)));
    assert_eq!(
        normalized.get("payload"),
        Some(&Value::Bytes(vec![1, 2, 3]))
    );
}

#[test]
fn protocol_version_ok() {
    assert!(check_protocol_version(nautilus_protocol::PROTOCOL_VERSION).is_ok());
}

#[test]
fn protocol_version_v1_accepted() {
    assert!(check_protocol_version(1).is_ok());
}

#[test]
fn protocol_version_mismatch() {
    assert!(check_protocol_version(nautilus_protocol::PROTOCOL_VERSION + 1).is_err());
}

#[test]
fn protocol_version_zero_rejected() {
    assert!(check_protocol_version(0).is_err());
}

#[test]
fn the_new_scalars_convert_to_their_own_values() {
    let scalar = |scalar| ResolvedFieldType::Scalar(scalar);
    let cases = [
        (ScalarType::SmallInt, json!(-32768), Value::I32(-32768)),
        (ScalarType::Float4, json!(0.1), Value::F32(0.1)),
        (
            ScalarType::DateTimeTz,
            json!("2026-01-02T05:04:05+02:00"),
            Value::DateTimeTz(time::macros::datetime!(2026-01-02 03:04:05 UTC)),
        ),
        (
            ScalarType::Date,
            json!("2026-01-02"),
            Value::Date(time::macros::date!(2026 - 01 - 02)),
        ),
        (
            ScalarType::Time,
            json!("03:04"),
            Value::Time(time::macros::time!(03:04)),
        ),
        (
            ScalarType::Interval,
            json!("P1M2DT3H"),
            Value::Interval(nautilus_core::Interval::new(1, 2, 3 * 3_600_000_000)),
        ),
        (
            ScalarType::Inet,
            json!("::1"),
            Value::Extension {
                value: "::1".into(),
                type_name: "inet".into(),
            },
        ),
        (
            ScalarType::Cidr,
            json!("10.0.0.0/8"),
            Value::Extension {
                value: "10.0.0.0/8".into(),
                type_name: "cidr".into(),
            },
        ),
    ];
    for (ty, input, expected) in cases {
        assert_eq!(
            json_to_value_field(&input, &scalar(ty)).unwrap(),
            expected,
            "{ty:?}"
        );
        assert_eq!(
            json_to_value_field(&json!(null), &scalar(ty)).unwrap(),
            Value::Null
        );
    }
    for (ty, input) in [
        (ScalarType::SmallInt, json!(32768)),
        (ScalarType::Float4, json!(1e39)),
        (ScalarType::Float4, json!("0.1")),
        (ScalarType::Date, json!(20260102)),
        (ScalarType::Time, json!("3:04")),
        (ScalarType::Interval, json!("1 day")),
        (ScalarType::Inet, json!(true)),
    ] {
        assert!(
            json_to_value_field(&input, &scalar(ty)).is_err(),
            "{ty:?} should reject {input}"
        );
    }
}
