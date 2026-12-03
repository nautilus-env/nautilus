//! Scalar and nullable column decoding, including owned strings and bytes.

use super::FromValue;
use crate::{Result, Value};

impl FromValue for i64 {
    fn from_value(value: &Value) -> Result<Self> {
        match value {
            Value::I64(v) => Ok(*v),
            Value::Null => Err(crate::Error::TypeError("NULL value for i64".to_string())),
            _ => Err(crate::Error::TypeError(format!(
                "expected i64, got {:?}",
                value
            ))),
        }
    }
}

impl FromValue for i32 {
    fn from_value(value: &Value) -> Result<Self> {
        match value {
            Value::I32(v) => Ok(*v),
            Value::I64(v) => (*v).try_into().map_err(|_| {
                crate::Error::TypeError(format!("i64 value {} doesn't fit in i32", v))
            }),
            Value::Null => Err(crate::Error::TypeError("NULL value for i32".to_string())),
            _ => Err(crate::Error::TypeError(format!(
                "expected i32, got {:?}",
                value
            ))),
        }
    }
}

impl FromValue for i16 {
    fn from_value(value: &Value) -> Result<Self> {
        let wide = match value {
            Value::I32(v) => i64::from(*v),
            Value::I64(v) => *v,
            Value::Null => return Err(crate::Error::TypeError("NULL value for i16".to_string())),
            _ => {
                return Err(crate::Error::TypeError(format!(
                    "expected i16, got {:?}",
                    value
                )));
            }
        };
        wide.try_into()
            .map_err(|_| crate::Error::TypeError(format!("value {} doesn't fit in i16", wide)))
    }
}

impl FromValue for String {
    fn from_value(value: &Value) -> Result<Self> {
        match value {
            Value::String(v) => Ok(v.clone()),
            Value::Null => Err(crate::Error::TypeError("NULL value for String".to_string())),
            _ => Err(crate::Error::TypeError(format!(
                "expected String, got {:?}",
                value
            ))),
        }
    }

    fn from_value_owned(value: Value) -> Result<Self> {
        match value {
            Value::String(v) => Ok(v),
            Value::Null => Err(crate::Error::TypeError("NULL value for String".to_string())),
            other => Err(crate::Error::TypeError(format!(
                "expected String, got {:?}",
                other
            ))),
        }
    }
}

impl FromValue for bool {
    fn from_value(value: &Value) -> Result<Self> {
        match value {
            Value::Bool(v) => Ok(*v),
            Value::I32(v) => match *v {
                0 => Ok(false),
                1 => Ok(true),
                other => Err(crate::Error::TypeError(format!(
                    "expected bool-compatible i32 (0 or 1), got {}",
                    other
                ))),
            },
            Value::I64(v) => match *v {
                0 => Ok(false),
                1 => Ok(true),
                other => Err(crate::Error::TypeError(format!(
                    "expected bool-compatible i64 (0 or 1), got {}",
                    other
                ))),
            },
            Value::Null => Err(crate::Error::TypeError("NULL value for bool".to_string())),
            _ => Err(crate::Error::TypeError(format!(
                "expected bool, got {:?}",
                value
            ))),
        }
    }
}

impl FromValue for f64 {
    fn from_value(value: &Value) -> Result<Self> {
        match value {
            Value::F64(v) => Ok(*v),
            Value::F32(v) => Ok(f64::from(*v)),
            Value::Null => Err(crate::Error::TypeError("NULL value for f64".to_string())),
            _ => Err(crate::Error::TypeError(format!(
                "expected f64, got {:?}",
                value
            ))),
        }
    }
}

impl FromValue for f32 {
    fn from_value(value: &Value) -> Result<Self> {
        let value = match value {
            Value::F32(v) => return Ok(*v),
            Value::F64(v) if v.is_finite() => *v,
            Value::I32(v) => *v as f64,
            Value::I64(v) => *v as f64,
            Value::Null => return Err(crate::Error::TypeError("NULL value for f32".to_string())),
            _ => {
                return Err(crate::Error::TypeError(format!(
                    "expected f32-compatible number, got {:?}",
                    value
                )));
            }
        };

        if value < f32::MIN as f64 || value > f32::MAX as f64 {
            return Err(crate::Error::TypeError(format!(
                "number {} does not fit in f32",
                value
            )));
        }

        Ok(value as f32)
    }
}

/// A [`Value::WideDecimal`] reads as `rust_decimal` parses its text: rounded
/// past 28 fractional digits, and refused at 2^96 or more.
impl FromValue for rust_decimal::Decimal {
    fn from_value(value: &Value) -> Result<Self> {
        match value {
            Value::Decimal(v) => Ok(*v),
            Value::String(v) | Value::WideDecimal(v) => {
                v.parse::<rust_decimal::Decimal>().map_err(|e| {
                    crate::Error::TypeError(format!(
                        "failed to parse Decimal from string {:?}: {}",
                        v, e
                    ))
                })
            }
            Value::Null => Err(crate::Error::TypeError(
                "NULL value for Decimal".to_string(),
            )),
            _ => Err(crate::Error::TypeError(format!(
                "expected Decimal, got {:?}",
                value
            ))),
        }
    }
}

impl FromValue for time::PrimitiveDateTime {
    fn from_value(value: &Value) -> Result<Self> {
        match value {
            Value::DateTime(v) => Ok(*v),
            Value::DateTimeTz(v) => Ok(crate::value::utc_wall_time(*v)),
            Value::String(v) => crate::value::parse_datetime(v).ok_or_else(|| {
                crate::Error::TypeError(format!("failed to parse DateTime from string {:?}", v))
            }),
            Value::Null => Err(crate::Error::TypeError(
                "NULL value for DateTime".to_string(),
            )),
            _ => Err(crate::Error::TypeError(format!(
                "expected DateTime, got {:?}",
                value
            ))),
        }
    }
}

impl FromValue for time::OffsetDateTime {
    fn from_value(value: &Value) -> Result<Self> {
        match value {
            Value::DateTimeTz(v) => Ok(*v),
            Value::DateTime(v) => Ok(v.assume_utc()),
            Value::String(v) => crate::value::parse_datetime_tz(v).ok_or_else(|| {
                crate::Error::TypeError(format!("failed to parse DateTimeTz from string {:?}", v))
            }),
            Value::Null => Err(crate::Error::TypeError(
                "NULL value for DateTimeTz".to_string(),
            )),
            _ => Err(crate::Error::TypeError(format!(
                "expected DateTimeTz, got {:?}",
                value
            ))),
        }
    }
}

impl FromValue for time::Date {
    fn from_value(value: &Value) -> Result<Self> {
        match value {
            Value::Date(v) => Ok(*v),
            Value::String(v) => crate::value::parse_date(v).ok_or_else(|| {
                crate::Error::TypeError(format!("failed to parse Date from string {:?}", v))
            }),
            Value::Null => Err(crate::Error::TypeError("NULL value for Date".to_string())),
            _ => Err(crate::Error::TypeError(format!(
                "expected Date, got {:?}",
                value
            ))),
        }
    }
}

impl FromValue for time::Time {
    fn from_value(value: &Value) -> Result<Self> {
        match value {
            Value::Time(v) => Ok(*v),
            Value::String(v) => crate::value::parse_time(v).ok_or_else(|| {
                crate::Error::TypeError(format!("failed to parse Time from string {:?}", v))
            }),
            Value::Null => Err(crate::Error::TypeError("NULL value for Time".to_string())),
            _ => Err(crate::Error::TypeError(format!(
                "expected Time, got {:?}",
                value
            ))),
        }
    }
}

impl FromValue for crate::Interval {
    fn from_value(value: &Value) -> Result<Self> {
        match value {
            Value::Interval(v) => Ok(*v),
            Value::String(v) => v
                .parse()
                .map_err(|e: crate::ParseIntervalError| crate::Error::TypeError(e.to_string())),
            Value::Null => Err(crate::Error::TypeError(
                "NULL value for Interval".to_string(),
            )),
            _ => Err(crate::Error::TypeError(format!(
                "expected Interval, got {:?}",
                value
            ))),
        }
    }
}

impl FromValue for uuid::Uuid {
    fn from_value(value: &Value) -> Result<Self> {
        match value {
            Value::Uuid(v) => Ok(*v),
            Value::String(v) => uuid::Uuid::parse_str(v).map_err(|e| {
                crate::Error::TypeError(format!("failed to parse Uuid from string {:?}: {}", v, e))
            }),
            Value::Null => Err(crate::Error::TypeError("NULL value for Uuid".to_string())),
            _ => Err(crate::Error::TypeError(format!(
                "expected Uuid, got {:?}",
                value
            ))),
        }
    }
}

impl FromValue for serde_json::Value {
    fn from_value(value: &Value) -> Result<Self> {
        match value {
            Value::Null => Err(crate::Error::TypeError("NULL value for Json".to_string())),
            other => Ok(other.to_json_plain()),
        }
    }

    fn from_value_owned(value: Value) -> Result<Self> {
        match value {
            Value::Null => Err(crate::Error::TypeError("NULL value for Json".to_string())),
            other => Ok(other.to_json_plain()),
        }
    }
}

impl FromValue for Vec<u8> {
    fn from_value(value: &Value) -> Result<Self> {
        match value {
            Value::Bytes(v) => Ok(v.clone()),
            Value::Null => Err(crate::Error::TypeError("NULL value for Bytes".to_string())),
            _ => Err(crate::Error::TypeError(format!(
                "expected Bytes, got {:?}",
                value
            ))),
        }
    }

    fn from_value_owned(value: Value) -> Result<Self> {
        match value {
            Value::Bytes(v) => Ok(v),
            Value::Null => Err(crate::Error::TypeError("NULL value for Bytes".to_string())),
            other => Err(crate::Error::TypeError(format!(
                "expected Bytes, got {:?}",
                other
            ))),
        }
    }
}

impl<T: FromValue> FromValue for Option<T> {
    fn from_value(value: &Value) -> Result<Self> {
        match value {
            Value::Null => Ok(None),
            _ => T::from_value(value).map(Some),
        }
    }

    fn from_value_owned(value: Value) -> Result<Self> {
        match value {
            Value::Null => Ok(None),
            _ => T::from_value_owned(value).map(Some),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{FromValue, Value};

    #[test]
    fn uuid_and_decimal_scalars_accept_string_values() {
        let uuid = uuid::Uuid::from_value(&Value::String(
            "550e8400-e29b-41d4-a716-446655440000".to_string(),
        ))
        .unwrap();
        let decimal =
            rust_decimal::Decimal::from_value(&Value::String("12.34".to_string())).unwrap();

        assert_eq!(uuid.to_string(), "550e8400-e29b-41d4-a716-446655440000");
        assert_eq!(decimal.to_string(), "12.34");
    }

    #[test]
    fn date_and_time_scalars_accept_their_wire_text() {
        assert_eq!(
            time::Date::from_value(&Value::String("2026-02-18".to_string())).unwrap(),
            time::macros::date!(2026 - 02 - 18)
        );
        assert_eq!(
            time::Time::from_value(&Value::String("10:30:00.5".to_string())).unwrap(),
            time::macros::time!(10:30:00.5)
        );
        assert_eq!(
            time::OffsetDateTime::from_value(&Value::String(
                "2026-02-18T12:30:00+02:00".to_string()
            ))
            .unwrap(),
            time::macros::datetime!(2026-02-18 10:30:00 UTC)
        );
        assert_eq!(
            crate::Interval::from_value(&Value::String("P1M".to_string())).unwrap(),
            crate::Interval::new(1, 0, 0)
        );
    }

    #[test]
    fn i16_rejects_values_outside_its_range() {
        assert_eq!(i16::from_value(&Value::I32(-32768)).unwrap(), i16::MIN);
        assert!(i16::from_value(&Value::I32(40_000)).is_err());
        assert!(i16::from_value(&Value::I64(i64::MAX)).is_err());
    }
}
