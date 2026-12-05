//! Composite types on both directions of the wire.
//!
//! A written value is checked against the type's fields, then projected onto
//! their declared order for binding as a PostgreSQL record, or kept as the
//! JSON document a column stored as JSON holds. The record literal PostgreSQL
//! answers with is decoded back into a JSON object keyed by the composite's
//! field names.

use std::fmt;

use nautilus_core::Value;
use nautilus_protocol::ProtocolError;
use nautilus_schema::ir::{CompositeFieldIr, CompositeTypeIr, ResolvedFieldType, ScalarType};
use serde_json::{Map as JsonMap, Value as JsonValue};

use super::input::{holds_structured_json, json_to_value_field};

/// The model field a composite value is written to, and its position when the
/// field is a list, to name the value in an error.
#[derive(Clone, Copy)]
pub(crate) struct CompositeSite<'a> {
    pub(crate) field: &'a str,
    pub(crate) index: Option<usize>,
}

impl fmt::Display for CompositeSite<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.index {
            Some(index) => write!(f, "{}[{index}]", self.field),
            None => f.write_str(self.field),
        }
    }
}

/// Convert a JSON value into a [`Value::Composite`] for a PostgreSQL native
/// composite-type column.
///
/// The incoming object is checked by [`checked_composite_fields`], then
/// projected onto the composite type's fields **in their declared order** so
/// the resulting record literal lines up with the column's structure. An
/// optional field left out becomes `Value::Null` (an empty slot in the
/// literal). The carried type name is the composite's physical SQL name
/// (`@@map` value or the lowercased logical name, e.g. `ChampionStats` ->
/// `championstats`) so the dialect can emit the required `$n::championstats`
/// cast.
pub(crate) fn json_to_value_composite(
    json: &JsonValue,
    composite: &CompositeTypeIr,
    site: CompositeSite<'_>,
) -> Result<Value, ProtocolError> {
    match json {
        JsonValue::Null => Ok(Value::Null),
        JsonValue::Object(object) => {
            let fields = checked_composite_fields(object, composite, site)?
                .into_iter()
                .map(|(field, value)| match (field.is_array, value) {
                    (true, Some(JsonValue::Array(items))) => items
                        .iter()
                        .map(|item| native_composite_scalar(item, &field.field_type))
                        .collect::<Result<_, _>>()
                        .map(Value::Array),
                    _ => native_composite_scalar(
                        value.unwrap_or(&JsonValue::Null),
                        &field.field_type,
                    ),
                })
                .collect::<Result<_, _>>()?;
            Ok(Value::Composite {
                type_name: composite.db_name.clone(),
                fields,
            })
        }
        other => Err(not_an_object(composite, site, other)),
    }
}

fn native_composite_scalar(
    json: &JsonValue,
    field_type: &ResolvedFieldType,
) -> Result<Value, ProtocolError> {
    if !json.is_null()
        && matches!(
            field_type,
            ResolvedFieldType::Scalar(ScalarType::Json | ScalarType::Jsonb)
        )
    {
        return Ok(Value::Json(json.clone()));
    }
    json_to_value_field(json, field_type)
}

/// A value of `composite` as the JSON document a column stored as JSON holds.
///
/// The object is checked as [`json_to_value_composite`] checks it. The fields
/// it writes are kept under their schema names, the names reads, `orderBy` and
/// the typed clients use, in declaration order; each value keeps the spelling
/// it was written with.
pub(crate) fn composite_document(
    json: &JsonValue,
    composite: &CompositeTypeIr,
    site: CompositeSite<'_>,
) -> Result<JsonValue, ProtocolError> {
    match json {
        JsonValue::Null => Ok(JsonValue::Null),
        JsonValue::Object(object) => Ok(JsonValue::Object(
            checked_composite_fields(object, composite, site)?
                .into_iter()
                .filter_map(|(field, value)| Some((field.logical_name.clone(), value?.clone())))
                .collect(),
        )),
        other => Err(not_an_object(composite, site, other)),
    }
}

fn not_an_object(
    composite: &CompositeTypeIr,
    site: CompositeSite<'_>,
    value: &JsonValue,
) -> ProtocolError {
    ProtocolError::InvalidParams(format!(
        "Composite type '{}' of field '{site}' expects a JSON object, got {value}",
        composite.logical_name
    ))
}

/// The value `object` writes to each field of `composite`, in declaration
/// order, `None` for a field it leaves out.
///
/// A key may be a field's name or its `@map` name. Refused: a key the type
/// does not declare, a field written under both names, a required field left
/// out or null, and a value that is not one of the field's type. Unchecked, a
/// document stored as JSON kept any of them, and a client then read a value
/// that does not match its type.
fn checked_composite_fields<'a>(
    object: &'a JsonMap<String, JsonValue>,
    composite: &'a CompositeTypeIr,
    site: CompositeSite<'_>,
) -> Result<Vec<(&'a CompositeFieldIr, Option<&'a JsonValue>)>, ProtocolError> {
    let type_name = &composite.logical_name;
    if let Some(key) = object.keys().find(|key| {
        !composite
            .fields
            .iter()
            .any(|field| field.logical_name == **key || field.db_name == **key)
    }) {
        return Err(ProtocolError::InvalidParams(format!(
            "Composite type '{type_name}' of field '{site}' has no field '{key}'"
        )));
    }
    composite
        .fields
        .iter()
        .map(|field| {
            let name = &field.logical_name;
            let value = match (object.get(name), object.get(&field.db_name)) {
                (Some(_), Some(_)) if field.db_name != *name => {
                    return Err(ProtocolError::InvalidParams(format!(
                        "Field '{site}.{name}' of composite type '{type_name}' is written twice, as '{name}' and '{}'",
                        field.db_name
                    )));
                }
                (Some(value), _) | (None, Some(value)) => Some(value),
                (None, None) => None,
            };
            match value {
                None | Some(JsonValue::Null) if field.is_required => {
                    Err(ProtocolError::InvalidParams(format!(
                        "Field '{site}.{name}' of composite type '{type_name}' is required{}",
                        if value.is_some() { ", got null" } else { "" }
                    )))
                }
                Some(written) if !written.is_null() => {
                    check_composite_field_value(written, field, site)?;
                    Ok((field, value))
                }
                _ => Ok((field, value)),
            }
        })
        .collect()
}

/// Refuse a value written to one field of a composite that is not one of the
/// field's type, or for a list field an array of them.
fn check_composite_field_value(
    value: &JsonValue,
    field: &CompositeFieldIr,
    site: CompositeSite<'_>,
) -> Result<(), ProtocolError> {
    let name = &field.logical_name;
    let check = |value: &JsonValue, index: Option<usize>| {
        let path = || match index {
            Some(index) => format!("{site}.{name}[{index}]"),
            None => format!("{site}.{name}"),
        };
        if (value.is_object() || value.is_array())
            && !holds_structured_json(&field.field_type, false)
        {
            return Err(ProtocolError::InvalidParams(format!(
                "Field '{}' holds a single value, got {value}",
                path()
            )));
        }
        json_to_value_field(value, &field.field_type)
            .map(drop)
            .map_err(|error| match error {
                ProtocolError::InvalidParams(message) => {
                    ProtocolError::InvalidParams(format!("Field '{}': {message}", path()))
                }
                other => other,
            })
    };
    if !field.is_array {
        return check(value, None);
    }
    let JsonValue::Array(items) = value else {
        return Err(ProtocolError::InvalidParams(format!(
            "Field '{site}.{name}' is a list and takes an array, got {value}"
        )));
    };
    items
        .iter()
        .enumerate()
        .filter(|(_, item)| !item.is_null())
        .try_for_each(|(index, item)| check(item, Some(index)))
}
/// Decode a PostgreSQL composite column (returned by the connector as the raw
/// record-literal text, e.g. `(0,3,1.5)`) into a [`Value::Json`] object keyed by
/// the composite type's field names, with each field coerced to its schema type.
pub fn normalize_composite_value(
    column: &str,
    index: usize,
    value: Value,
    composite: &CompositeTypeIr,
) -> Result<Value, ProtocolError> {
    let raw = match value {
        Value::String(raw) => raw,
        Value::Array(items) => {
            return items
                .into_iter()
                .map(|item| normalize_composite_value(column, index, item, composite))
                .collect::<Result<_, _>>()
                .map(Value::Array);
        }
        // Already an object (e.g. a JSON-stored composite) or an otherwise
        // structured value — leave it untouched.
        other => return Ok(other),
    };

    let parts = parse_pg_record_literal(&raw).ok_or_else(|| {
        ProtocolError::DatabaseExecution(format!(
            "Failed to decode composite '{}' for column '{}' at position {} from value {:?}",
            composite.logical_name, column, index, raw
        ))
    })?;

    let mut object = serde_json::Map::with_capacity(composite.fields.len());
    for (field_index, field) in composite.fields.iter().enumerate() {
        let part = parts.get(field_index).and_then(Option::as_deref);
        let value = match (field.is_array, part) {
            (_, None) => JsonValue::Null,
            (true, Some(part)) => {
                let items = nautilus_connector::parse_pg_array_literal(part).map_err(|error| {
                    ProtocolError::DatabaseExecution(format!(
                        "Failed to decode '{}.{}' in column '{column}': {error}",
                        composite.logical_name, field.logical_name,
                    ))
                })?;
                JsonValue::Array(
                    items
                        .iter()
                        .map(|item| {
                            item.as_deref().map_or(JsonValue::Null, |text| {
                                composite_scalar_to_json(text, &field.field_type)
                            })
                        })
                        .collect(),
                )
            }
            (false, Some(part)) => composite_scalar_to_json(part, &field.field_type),
        };
        object.insert(field.logical_name.clone(), value);
    }

    Ok(Value::Json(serde_json::Value::Object(object)))
}

/// Coerce a parsed field or array element into the JSON value of its type.
fn composite_scalar_to_json(raw: &str, field_type: &ResolvedFieldType) -> JsonValue {
    match field_type {
        ResolvedFieldType::Enum {
            variant_mappings, ..
        } => {
            let logical = variant_mappings
                .iter()
                .find(|(_, label)| label == raw)
                .map_or(raw, |(logical, _)| logical.as_str());
            serde_json::Value::String(logical.to_owned())
        }
        ResolvedFieldType::Scalar(ScalarType::Int | ScalarType::BigInt | ScalarType::SmallInt) => {
            raw.parse::<i64>()
                .ok()
                .map(|n| serde_json::Value::Number(n.into()))
                .unwrap_or_else(|| serde_json::Value::String(raw.to_string()))
        }
        ResolvedFieldType::Scalar(ScalarType::Float | ScalarType::Float4) => raw
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map(serde_json::Value::Number)
            .unwrap_or_else(|| serde_json::Value::String(raw.to_string())),
        ResolvedFieldType::Scalar(ScalarType::Boolean) => match raw {
            "t" | "true" | "TRUE" | "1" => serde_json::Value::Bool(true),
            "f" | "false" | "FALSE" | "0" => serde_json::Value::Bool(false),
            other => serde_json::Value::String(other.to_string()),
        },
        ResolvedFieldType::Scalar(ScalarType::DateTime) => nautilus_core::parse_datetime(raw)
            .map(|value| Value::DateTime(value).to_json_plain())
            .unwrap_or_else(|| serde_json::Value::String(raw.to_string())),
        ResolvedFieldType::Scalar(ScalarType::DateTimeTz) => {
            let has_hour_only_offset = raw.len() >= 3 && {
                let offset = &raw.as_bytes()[raw.len() - 3..];
                matches!(offset[0], b'+' | b'-') && offset[1..].iter().all(u8::is_ascii_digit)
            };
            let expanded;
            let raw = if has_hour_only_offset {
                expanded = format!("{raw}:00");
                &expanded
            } else {
                raw
            };
            nautilus_core::parse_datetime_tz(raw)
                .map(|value| Value::DateTimeTz(value).to_json_plain())
                .unwrap_or_else(|| serde_json::Value::String(raw.to_string()))
        }
        ResolvedFieldType::Scalar(ScalarType::Json | ScalarType::Jsonb) => {
            serde_json::from_str(raw).unwrap_or_else(|_| JsonValue::String(raw.to_owned()))
        }
        ResolvedFieldType::Scalar(ScalarType::Bytes) => decode_composite_bytes(raw)
            .map(|bytes| Value::Bytes(bytes).to_json_plain())
            .unwrap_or_else(|| JsonValue::String(raw.to_owned())),
        _ => serde_json::Value::String(raw.to_string()),
    }
}

fn decode_composite_bytes(raw: &str) -> Option<Vec<u8>> {
    let hex = raw.strip_prefix("\\x")?.as_bytes();
    let (pairs, remainder) = hex.as_chunks::<2>();
    if !remainder.is_empty() {
        return None;
    }
    pairs
        .iter()
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect()
}

/// Parse a PostgreSQL record/composite literal into its top-level fields.
///
/// Returns `None` when `input` is not parenthesised. Each field is `None` for an
/// unquoted empty slot (SQL NULL) or `Some(text)` with quotes stripped and the
/// `""`/`\\` escapes decoded. Mirrors the encoder in the PostgreSQL connector.
fn parse_pg_record_literal(input: &str) -> Option<Vec<Option<String>>> {
    let trimmed = input.trim();
    let inner = trimmed.strip_prefix('(')?.strip_suffix(')')?;

    let mut fields = Vec::new();
    let mut chars = inner.chars().peekable();

    loop {
        let mut buf = String::new();
        let mut quoted = false;

        if matches!(chars.peek(), Some('"')) {
            quoted = true;
            chars.next(); // opening quote
            while let Some(ch) = chars.next() {
                match ch {
                    '"' => {
                        if matches!(chars.peek(), Some('"')) {
                            chars.next();
                            buf.push('"');
                        } else {
                            break; // closing quote
                        }
                    }
                    '\\' => {
                        if let Some(next) = chars.next() {
                            buf.push(next);
                        }
                    }
                    other => buf.push(other),
                }
            }
        } else {
            while let Some(&ch) = chars.peek() {
                if ch == ',' {
                    break;
                }
                buf.push(ch);
                chars.next();
            }
        }

        // An unquoted empty field is SQL NULL; a quoted empty field is "".
        fields.push(if !quoted && buf.is_empty() {
            None
        } else {
            Some(buf)
        });

        match chars.peek() {
            Some(',') => {
                chars.next();
            }
            _ => break,
        }
    }

    Some(fields)
}
#[cfg(test)]
mod composite_tests {
    use super::*;
    use nautilus_schema::validate_schema_source;

    const SITE: CompositeSite<'static> = CompositeSite {
        field: "address",
        index: None,
    };

    fn address_composite() -> CompositeTypeIr {
        let schema = r#"
datasource db {
  provider = "postgresql"
  url      = "postgres://localhost/test"
}

type Address {
  street String
  number Int
  lat    Float
}

model User {
  id      Int     @id @default(autoincrement())
  address Address
}
"#;
        validate_schema_source(schema)
            .expect("schema should validate")
            .ir
            .composite_types
            .remove("Address")
            .expect("Address composite type missing")
    }

    fn parcel_composite() -> CompositeTypeIr {
        let schema = r#"
datasource db {
  provider = "sqlite"
  url      = "file:test.db"
}

enum Kind {
  BOX
  BAG @map("bag")
}

type Parcel {
  city     String
  zipCode  Int?      @map("zip_code")
  kind     Kind?
  sentAt   DateTime?
  tags     String[]
  extra    Json?
}

model Shipment {
  id     Int     @id
  parcel Parcel? @store(json)
}
"#;
        validate_schema_source(schema)
            .expect("schema should validate")
            .ir
            .composite_types
            .remove("Parcel")
            .expect("Parcel composite type missing")
    }

    fn refusal(json: serde_json::Value) -> String {
        match composite_document(&json, &parcel_composite(), SITE) {
            Err(ProtocolError::InvalidParams(message)) => message,
            other => panic!("{json} should be refused, got {other:?}"),
        }
    }

    #[test]
    fn document_keeps_written_fields_under_their_schema_names() {
        let document = composite_document(
            &serde_json::json!({
                "tags": ["a", null],
                "zip_code": 1.0,
                "city": "Rome",
                "kind": null,
                "extra": { "any": ["shape"] },
            }),
            &parcel_composite(),
            SITE,
        )
        .expect("should be accepted");
        assert_eq!(
            serde_json::to_string(&document).unwrap(),
            r#"{"city":"Rome","zipCode":1.0,"kind":null,"tags":["a",null],"extra":{"any":["shape"]}}"#
        );
    }

    #[test]
    fn document_refuses_what_its_type_does_not_hold() {
        for (json, expected) in [
            (
                serde_json::json!({}),
                "Field 'address.city' of composite type 'Parcel' is required",
            ),
            (
                serde_json::json!({ "city": null }),
                "Field 'address.city' of composite type 'Parcel' is required, got null",
            ),
            (
                serde_json::json!({ "city": "R", "bogus": 1 }),
                "Composite type 'Parcel' of field 'address' has no field 'bogus'",
            ),
            (
                serde_json::json!({ "city": "R", "zipCode": 1, "zip_code": 2 }),
                "Field 'address.zipCode' of composite type 'Parcel' is written twice, as 'zipCode' and 'zip_code'",
            ),
            (
                serde_json::json!({ "city": 5 }),
                "Field 'address.city': 5 is not a valid String value; expected a string",
            ),
            (
                serde_json::json!({ "city": "R", "zipCode": "notint" }),
                "Field 'address.zipCode': \"notint\" is not a valid Int value; expected an integer",
            ),
            (
                serde_json::json!({ "city": "R", "kind": "bag" }),
                "Field 'address.kind': 'bag' is not a variant of enum Kind; expected one of: BOX, BAG",
            ),
            (
                serde_json::json!({ "city": "R", "sentAt": "not a date" }),
                "Field 'address.sentAt': 'not a date' is not a valid DateTime value",
            ),
            (
                serde_json::json!({ "city": { "name": "R" } }),
                "Field 'address.city' holds a single value, got {\"name\":\"R\"}",
            ),
            (
                serde_json::json!({ "city": "R", "tags": "a" }),
                "Field 'address.tags' is a list and takes an array, got \"a\"",
            ),
            (
                serde_json::json!({ "city": "R", "tags": ["a", 2] }),
                "Field 'address.tags[1]': 2 is not a valid String value",
            ),
        ] {
            let message = refusal(json.clone());
            assert!(message.starts_with(expected), "{json}: {message}");
        }
    }

    #[test]
    fn list_element_is_named_by_its_position() {
        let site = CompositeSite {
            field: "parcels",
            index: Some(2),
        };
        let error =
            composite_document(&serde_json::json!("Rome"), &parcel_composite(), site).unwrap_err();
        assert_eq!(
            error.to_string(),
            ProtocolError::InvalidParams(
                "Composite type 'Parcel' of field 'parcels[2]' expects a JSON object, got \"Rome\""
                    .to_string()
            )
            .to_string()
        );
    }

    #[test]
    fn composite_object_projects_fields_in_declared_order() {
        let composite = address_composite();
        let json = serde_json::json!({
            "lat": 1.5,
            "street": "Main",
            "number": 3,
        });

        let value = json_to_value_composite(&json, &composite, SITE).expect("should convert");

        assert_eq!(
            value,
            Value::Composite {
                type_name: "address".to_string(),
                fields: vec![
                    Value::String("Main".to_string()),
                    Value::I32(3),
                    Value::F64(1.5)
                ],
            }
        );
    }

    #[test]
    fn composite_uses_mapped_type_name_for_cast() {
        let schema = r#"
datasource db {
  provider = "postgresql"
  url      = "postgres://localhost/test"
}

type Address {
  street String
  zip    String @map("zip_code")
  @@map("address_t")
}

model User {
  id      Int     @id @default(autoincrement())
  address Address
}
"#;
        let composite = validate_schema_source(schema)
            .expect("schema should validate")
            .ir
            .composite_types
            .remove("Address")
            .expect("Address composite type missing");

        // Input keyed by the @map'd db name is also accepted.
        let json = serde_json::json!({ "street": "Main", "zip_code": "12345" });
        let value = json_to_value_composite(&json, &composite, SITE).expect("should convert");

        assert_eq!(
            value,
            Value::Composite {
                type_name: "address_t".to_string(),
                fields: vec![
                    Value::String("Main".to_string()),
                    Value::String("12345".to_string()),
                ],
            }
        );
    }

    #[test]
    fn composite_optional_keys_left_out_become_null_slots() {
        let schema = r#"
datasource db {
  provider = "postgresql"
  url      = "postgres://localhost/test"
}

type Address {
  street String
  unit   Int?
}

model User {
  id      Int     @id
  address Address
}
"#;
        let composite = validate_schema_source(schema)
            .expect("schema should validate")
            .ir
            .composite_types
            .remove("Address")
            .expect("Address composite type missing");

        let value =
            json_to_value_composite(&serde_json::json!({ "street": "Main" }), &composite, SITE)
                .expect("should convert");
        assert_eq!(
            value,
            Value::Composite {
                type_name: "address".to_string(),
                fields: vec![Value::String("Main".to_string()), Value::Null],
            }
        );

        for (json, expected) in [
            (
                serde_json::json!({ "unit": 5 }),
                "Field 'address.street' of composite type 'Address' is required",
            ),
            (
                serde_json::json!({ "street": "Main", "floor": 2 }),
                "Composite type 'Address' of field 'address' has no field 'floor'",
            ),
        ] {
            let error = json_to_value_composite(&json, &composite, SITE).unwrap_err();
            assert!(error.to_string().contains(expected), "{json}: {error}");
        }
    }

    #[test]
    fn composite_null_input_is_null() {
        let composite = address_composite();
        let value = json_to_value_composite(&serde_json::Value::Null, &composite, SITE)
            .expect("should convert");
        assert_eq!(value, Value::Null);
    }

    #[test]
    fn composite_non_object_is_rejected() {
        let composite = address_composite();
        let err =
            json_to_value_composite(&serde_json::json!("oops"), &composite, SITE).unwrap_err();
        assert!(err.to_string().contains("expects a JSON object"));
    }

    #[test]
    fn record_literal_parses_unquoted_and_quoted_fields() {
        let parts = parse_pg_record_literal("(0,\"3\",1.5)").expect("should parse");
        assert_eq!(
            parts,
            vec![
                Some("0".to_string()),
                Some("3".to_string()),
                Some("1.5".to_string())
            ]
        );
    }

    #[test]
    fn record_literal_distinguishes_null_from_empty_string() {
        let parts = parse_pg_record_literal("(,\"\")").expect("should parse");
        assert_eq!(parts, vec![None, Some(String::new())]);
    }

    #[test]
    fn record_literal_decodes_escapes() {
        let parts = parse_pg_record_literal("(\"a\"\"b\\\\c\")").expect("should parse");
        assert_eq!(parts, vec![Some("a\"b\\c".to_string())]);
    }

    #[test]
    fn record_literal_rejects_non_parenthesised() {
        assert!(parse_pg_record_literal("0,1,2").is_none());
    }

    #[test]
    fn composite_string_is_decoded_into_typed_object() {
        let composite = address_composite();
        let decoded = normalize_composite_value(
            "users__address",
            0,
            Value::String("(Main,3,1.5)".to_string()),
            &composite,
        )
        .expect("should decode");

        assert_eq!(
            decoded,
            Value::Json(serde_json::json!({
                "street": "Main",
                "number": 3,
                "lat": 1.5,
            }))
        );
    }
}
