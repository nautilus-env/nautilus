//! Untagged JSON used by transport and raw-query paths, without schema inference.

use serde::{Serialize, Serializer};

use super::Value;
use super::datetime::{IsoDate, IsoTime, date_infinity, datetime_infinity, utc_wall_time};
use super::scalar_text::{Base64String, DateTimeString, format_datetime, widen_f32};

/// The wire token of a float JSON has no number for.
fn non_finite_token(value: f64) -> &'static str {
    if value.is_nan() {
        "NaN"
    } else if value > 0.0 {
        "Infinity"
    } else {
        "-Infinity"
    }
}

fn float_json(value: f64) -> serde_json::Value {
    serde_json::Number::from_f64(value)
        .map(serde_json::Value::Number)
        .unwrap_or_else(|| serde_json::Value::String(non_finite_token(value).to_owned()))
}

fn widened_f32(value: f32) -> f64 {
    widen_f32(value).unwrap_or(f64::from(value))
}

impl Value {
    /// Convert this value into the plain JSON shape used on transport/wire paths.
    ///
    /// Unlike the serde representation of [`Value`] itself, this helper
    /// intentionally mirrors the historic untagged encoding used by the engine
    /// and generated raw-query helpers.
    ///
    /// What JSON has no spelling for travels as text: a float NaN or infinity
    /// as `"NaN"`, `"Infinity"` or `"-Infinity"`, and a datetime or date that
    /// stands for PostgreSQL's `infinity` as `"infinity"` or `"-infinity"`.
    pub fn to_json_plain(&self) -> serde_json::Value {
        match self {
            Value::Null | Value::TypedNull(_) => serde_json::Value::Null,
            Value::Bool(v) => serde_json::Value::Bool(*v),
            Value::I32(v) => serde_json::Value::Number((*v).into()),
            Value::I64(v) => serde_json::Value::Number((*v).into()),
            Value::F64(v) => float_json(*v),
            Value::F32(v) => float_json(widened_f32(*v)),
            Value::Decimal(v) => serde_json::Value::String(v.to_string()),
            Value::WideDecimal(v) => serde_json::Value::String(v.clone()),
            Value::DateTime(v) => serde_json::Value::String(match datetime_infinity(*v) {
                Some(token) => token.to_owned(),
                None => format_datetime(*v),
            }),
            Value::DateTimeTz(v) => {
                let utc = utc_wall_time(*v);
                serde_json::Value::String(match datetime_infinity(utc) {
                    Some(token) => token.to_owned(),
                    None => format_datetime(utc),
                })
            }
            Value::Date(v) => serde_json::Value::String(match date_infinity(*v) {
                Some(token) => token.to_owned(),
                None => IsoDate(*v).to_string(),
            }),
            Value::Time(v) => serde_json::Value::String(IsoTime(*v).to_string()),
            Value::Interval(v) => serde_json::Value::String(v.to_string()),
            Value::Uuid(v) => serde_json::Value::String(v.to_string()),
            Value::Json(v) => v.clone(),
            Value::Hstore(v) => serde_json::Value::Object(
                v.iter()
                    .map(|(key, value)| {
                        (
                            key.clone(),
                            value
                                .as_ref()
                                .map(|item| serde_json::Value::String(item.clone()))
                                .unwrap_or(serde_json::Value::Null),
                        )
                    })
                    .collect(),
            ),
            Value::Geometry(v) | Value::Geography(v) => serde_json::Value::String(v.clone()),
            Value::Vector(v) => serde_json::Value::Array(
                v.iter().map(|item| float_json(f64::from(*item))).collect(),
            ),
            Value::String(v) => serde_json::Value::String(v.clone()),
            Value::Bytes(v) => {
                use base64::Engine;
                serde_json::Value::String(base64::engine::general_purpose::STANDARD.encode(v))
            }
            Value::Array(v) => {
                serde_json::Value::Array(v.iter().map(Value::to_json_plain).collect())
            }
            Value::Array2D(v) => serde_json::Value::Array(
                v.iter()
                    .map(|row| {
                        serde_json::Value::Array(row.iter().map(Value::to_json_plain).collect())
                    })
                    .collect(),
            ),
            Value::Extension { value, .. } | Value::Enum { value, .. } => {
                serde_json::Value::String(value.clone())
            }
            Value::MappedEnum(value) => serde_json::Value::String(value.logical_name.clone()),
            Value::Composite { fields, .. } => {
                serde_json::Value::Array(fields.iter().map(Value::to_json_plain).collect())
            }
        }
    }
}

/// Serializes a borrowed [`Value`] in the same plain JSON shape produced by
/// [`Value::to_json_plain`], writing directly into the serializer.
///
/// Unlike `to_json_plain`, no intermediate `serde_json::Value` tree is built:
/// strings, arrays, hstore maps and composites are serialized by reference.
/// Used on the hot row-serialization path; `to_json_plain` remains for callers
/// that need an owned `serde_json::Value`. The two are kept in sync by
/// equivalence tests over every variant.
pub struct PlainValueRef<'a>(pub &'a Value);

/// Serializes an `f64` as a JSON number, or as its token when not finite.
struct PlainF64(f64);

impl Serialize for PlainF64 {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if self.0.is_finite() {
            serializer.serialize_f64(self.0)
        } else {
            serializer.serialize_str(non_finite_token(self.0))
        }
    }
}

struct PlainSliceRef<'a>(&'a [Value]);

impl Serialize for PlainSliceRef<'_> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.collect_seq(self.0.iter().map(PlainValueRef))
    }
}

impl Serialize for PlainValueRef<'_> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self.0 {
            Value::Null | Value::TypedNull(_) => serializer.serialize_unit(),
            Value::Bool(v) => serializer.serialize_bool(*v),
            Value::I32(v) => serializer.serialize_i32(*v),
            Value::I64(v) => serializer.serialize_i64(*v),
            Value::F64(v) => PlainF64(*v).serialize(serializer),
            Value::F32(v) => PlainF64(widened_f32(*v)).serialize(serializer),
            Value::Decimal(v) => serializer.collect_str(v),
            Value::WideDecimal(v) => serializer.serialize_str(v),
            Value::DateTime(v) => match datetime_infinity(*v) {
                Some(token) => serializer.serialize_str(token),
                None => DateTimeString(*v).serialize(serializer),
            },
            Value::DateTimeTz(v) => {
                let utc = utc_wall_time(*v);
                match datetime_infinity(utc) {
                    Some(token) => serializer.serialize_str(token),
                    None => DateTimeString(utc).serialize(serializer),
                }
            }
            Value::Date(v) => match date_infinity(*v) {
                Some(token) => serializer.serialize_str(token),
                None => serializer.collect_str(&IsoDate(*v)),
            },
            Value::Time(v) => serializer.collect_str(&IsoTime(*v)),
            Value::Interval(v) => serializer.collect_str(v),
            Value::Uuid(v) => serializer.collect_str(v),
            Value::Json(v) => v.serialize(serializer),
            Value::Hstore(v) => serializer.collect_map(v.iter()),
            Value::Geometry(v) | Value::Geography(v) => serializer.serialize_str(v),
            Value::Vector(v) => serializer.collect_seq(v.iter().map(|item| PlainF64(*item as f64))),
            Value::String(v) => serializer.serialize_str(v),
            Value::Bytes(v) => Base64String(v).serialize(serializer),
            Value::Array(v) => serializer.collect_seq(v.iter().map(PlainValueRef)),
            Value::Array2D(v) => serializer.collect_seq(v.iter().map(|row| PlainSliceRef(row))),
            Value::Extension { value, .. } | Value::Enum { value, .. } => {
                serializer.serialize_str(value)
            }
            Value::MappedEnum(value) => serializer.serialize_str(&value.logical_name),
            Value::Composite { fields, .. } => {
                serializer.collect_seq(fields.iter().map(PlainValueRef))
            }
        }
    }
}

/// Infer an internal value from JSON without schema metadata.
///
/// Numbers are coerced to `I32` before `I64` when they fit, then `F64`.
/// Arrays of arrays are **not** auto-promoted to `Array2D` here; that
/// promotion happens in the connector stream decoders where full schema
/// knowledge is available.
pub(crate) fn json_to_value_ref(json: &serde_json::Value) -> Value {
    match json {
        serde_json::Value::Null => Value::Null,
        serde_json::Value::Bool(b) => Value::Bool(*b),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                if i >= i32::MIN as i64 && i <= i32::MAX as i64 {
                    Value::I32(i as i32)
                } else {
                    Value::I64(i)
                }
            } else if let Some(f) = n.as_f64() {
                Value::F64(f)
            } else {
                Value::String(n.to_string())
            }
        }
        serde_json::Value::String(s) => Value::String(s.clone()),
        serde_json::Value::Array(arr) => Value::Array(arr.iter().map(json_to_value_ref).collect()),
        serde_json::Value::Object(_) => Value::Json(json.clone()),
    }
}

#[cfg(test)]
mod tests {
    use core::f64;
    use std::collections::BTreeMap;

    use super::{PlainValueRef, Value, json_to_value_ref};
    use crate::value::test_values::plain_equivalence_samples;

    #[test]
    fn test_value_to_json_plain_primitives() {
        assert_eq!(Value::Null.to_json_plain(), serde_json::Value::Null);
        assert_eq!(
            Value::Bool(true).to_json_plain(),
            serde_json::Value::Bool(true)
        );
        assert_eq!(Value::I32(42).to_json_plain().as_i64(), Some(42));
        assert_eq!(
            Value::I64(9007199254740991).to_json_plain().as_i64(),
            Some(9007199254740991)
        );
        assert_eq!(
            Value::F64(f64::consts::PI).to_json_plain().as_f64(),
            Some(f64::consts::PI)
        );
        assert_eq!(
            Value::String("hello world".to_string())
                .to_json_plain()
                .as_str(),
            Some("hello world")
        );
    }

    #[test]
    fn test_value_to_json_plain_special_scalars() {
        use rust_decimal::Decimal;
        let dec = Decimal::new(12345, 2);
        let dt = time::macros::datetime!(2026-02-18 10:30:45);
        use uuid::Uuid;
        let id = Uuid::parse_str("550e8400-e29b-41d4-a716-446655440000").unwrap();
        assert_eq!(Value::Decimal(dec).to_json_plain().as_str(), Some("123.45"));
        assert!(
            Value::DateTime(dt)
                .to_json_plain()
                .as_str()
                .unwrap()
                .starts_with("2026-02-18T10:30:45")
        );
        assert_eq!(
            Value::Uuid(id).to_json_plain().as_str(),
            Some("550e8400-e29b-41d4-a716-446655440000")
        );
        assert_eq!(
            Value::Bytes(vec![72, 101, 108, 108, 111])
                .to_json_plain()
                .as_str(),
            Some("SGVsbG8=")
        );
    }

    #[test]
    fn new_scalars_use_the_text_their_columns_print() {
        let instant = time::macros::datetime!(2026-02-18 12:30:45.5 +02:00);
        assert_eq!(
            Value::DateTimeTz(instant).to_json_plain(),
            serde_json::json!("2026-02-18T10:30:45.500Z")
        );
        assert_eq!(
            Value::Date(time::macros::date!(2026 - 02 - 18)).to_json_plain(),
            serde_json::json!("2026-02-18")
        );
        assert_eq!(
            Value::Time(time::macros::time!(07:05:00.25)).to_json_plain(),
            serde_json::json!("07:05:00.250")
        );
        assert_eq!(
            Value::Interval(super::super::Interval::new(14, 3, 1_500_000)).to_json_plain(),
            serde_json::json!("P1Y2M3DT1.5S")
        );
    }

    #[test]
    fn f32_values_keep_the_digits_that_were_written() {
        assert_eq!(
            serde_json::to_string(&Value::F32(0.1).to_json_plain()).unwrap(),
            "0.1"
        );
        assert_eq!(
            serde_json::to_string(&PlainValueRef(&Value::F32(0.1))).unwrap(),
            "0.1"
        );
    }

    #[test]
    fn values_json_has_no_number_for_travel_as_tokens() {
        let cases = [
            (Value::F64(<f64>::NAN), "NaN"),
            (Value::F64(<f64>::INFINITY), "Infinity"),
            (Value::F64(<f64>::NEG_INFINITY), "-Infinity"),
            (Value::F32(f32::NAN), "NaN"),
            (Value::F32(f32::NEG_INFINITY), "-Infinity"),
            (Value::DateTime(time::PrimitiveDateTime::MAX), "infinity"),
            (Value::DateTime(time::PrimitiveDateTime::MIN), "-infinity"),
            (
                Value::DateTimeTz(time::PrimitiveDateTime::MAX.assume_utc()),
                "infinity",
            ),
            (Value::Date(time::Date::MAX), "infinity"),
            (Value::Date(time::Date::MIN), "-infinity"),
            (
                Value::DateTime(time::macros::datetime!(+10000-01-01 00:00)),
                "+10000-01-01T00:00:00Z",
            ),
            (
                Value::Date(time::macros::date!(+294276-12-31)),
                "+294276-12-31",
            ),
        ];
        for (value, token) in cases {
            assert_eq!(value.to_json_plain(), serde_json::json!(token), "{value:?}");
            assert_eq!(
                serde_json::to_value(PlainValueRef(&value)).unwrap(),
                serde_json::json!(token),
                "{value:?}"
            );
        }
    }

    #[test]
    fn test_value_to_json_plain_json_and_arrays() {
        use serde_json::json;
        let object = json!({"name": "Alice", "age": 30});
        assert_eq!(Value::Json(object.clone()).to_json_plain(), object);

        let value = Value::Array(vec![
            Value::String("a".to_string()),
            Value::String("b".to_string()),
            Value::String("c".to_string()),
        ]);

        let json = value.to_json_plain();
        assert_eq!(json[0].as_str(), Some("a"));
        assert_eq!(json[1].as_str(), Some("b"));
        assert_eq!(json[2].as_str(), Some("c"));
    }

    #[test]
    fn test_value_to_json_plain_hstore() {
        let value = Value::Hstore(BTreeMap::from([
            ("display_name".to_string(), Some("Bob".to_string())),
            ("nickname".to_string(), None),
        ]));

        assert_eq!(
            value.to_json_plain(),
            serde_json::json!({
                "display_name": "Bob",
                "nickname": null
            })
        );
    }

    #[test]
    fn test_value_to_json_plain_vector() {
        let json = Value::Vector(vec![1.0, 2.5, 3.25]).to_json_plain();
        assert_eq!(json, serde_json::json!([1.0, 2.5, 3.25]));
    }

    #[test]
    fn test_value_plain_json_array2d_roundtrip_stays_untyped_without_schema() {
        let value = Value::Array2D(vec![
            vec![Value::I32(1), Value::I32(2)],
            vec![Value::I32(3), Value::I32(4)],
        ]);

        let json = value.to_json_plain();
        assert_eq!(json[0][0].as_i64(), Some(1));
        assert_eq!(json[0][1].as_i64(), Some(2));
        assert_eq!(json[1][0].as_i64(), Some(3));
        assert_eq!(json[1][1].as_i64(), Some(4));

        let expected = Value::Array(vec![
            Value::Array(vec![Value::I32(1), Value::I32(2)]),
            Value::Array(vec![Value::I32(3), Value::I32(4)]),
        ]);
        assert_eq!(json_to_value_ref(&json), expected);
    }

    #[test]
    fn test_plain_value_ref_matches_to_json_plain_tree() {
        for value in plain_equivalence_samples() {
            let via_ref = serde_json::to_value(PlainValueRef(&value)).unwrap();
            assert_eq!(via_ref, value.to_json_plain(), "variant: {:?}", value);
        }
    }

    #[test]
    fn test_plain_value_ref_matches_to_json_plain_string() {
        for value in plain_equivalence_samples() {
            let via_ref = serde_json::to_string(&PlainValueRef(&value)).unwrap();
            let via_tree = serde_json::to_string(&value.to_json_plain()).unwrap();
            assert_eq!(via_ref, via_tree, "variant: {:?}", value);
        }
    }
}
