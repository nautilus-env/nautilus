//! Column-independent coercions shared by every layer that applies schema hints.
//!
//! These primitives know nothing about rows, column positions or the error type
//! of their caller: they answer with the coerced [`Value`] or with the reason it
//! could not be produced, so the connector and the engine can keep their own
//! error mapping while sharing one implementation per hint.

use std::str::FromStr;

use nautilus_core::{Interval, Value, parse_date, parse_datetime, parse_datetime_tz, parse_time};
use uuid::Uuid;

/// Schema-aware coercion hint for a single projected column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueHint {
    /// Parse textual / numeric values into [`Value::Decimal`].
    Decimal,
    /// Parse textual values into [`Value::DateTime`].
    DateTime,
    /// Read a stored UTC date and time, or text, as [`Value::DateTimeTz`].
    ///
    /// MySQL and SQLite have no zoned timestamp: the column holds UTC.
    DateTimeTz,
    /// Parse textual values into [`Value::Date`].
    Date,
    /// Parse textual values into [`Value::Time`].
    Time,
    /// Parse textual values into [`Value::Interval`].
    Interval,
    /// Narrow a float to [`Value::F32`].
    ///
    /// SQLite stores every float with 64 bits, so the `real` it hands back is
    /// the widened 32-bit value written to it.
    Float4,
    /// Parse JSON text (or wrap scalar backend values) into [`Value::Json`].
    Json,
    /// Parse textual values into [`Value::Uuid`].
    Uuid,
    /// Wrap textual values as [`Value::Geometry`].
    Geometry,
    /// Wrap textual values as [`Value::Geography`].
    Geography,
    /// Translate database enum labels to their modeled variant names.
    MappedEnum {
        /// PostgreSQL type name.
        type_name: &'static str,
        /// Pairs of logical variant names and database labels.
        mappings: &'static [(&'static str, &'static str)],
        /// Whether the column stores a list as JSON.
        json_list: bool,
    },
}

/// Why a value could not be coerced to its hinted type.
#[derive(Debug, Clone, PartialEq)]
pub enum HintMismatch {
    /// The value had the right shape but its text could not be parsed.
    Parse(String),
    /// The hint does not apply to a value of this kind.
    Incompatible(Value),
}

/// Coerce one value to its hinted type, leaving `NULL` untouched.
///
/// An array is a native array field, so each of its elements is coerced; a
/// JSON document stays whole even when it is an array.
pub fn normalize_scalar(value: Value, hint: ValueHint) -> Result<Value, HintMismatch> {
    match value {
        Value::Null => return Ok(Value::Null),
        Value::Array(items) if !matches!(hint, ValueHint::Json | ValueHint::MappedEnum { .. }) => {
            return items
                .into_iter()
                .map(|item| normalize_scalar(item, hint))
                .collect::<Result<_, _>>()
                .map(Value::Array);
        }
        _ => {}
    }

    match hint {
        ValueHint::Decimal => normalize_decimal(value),
        ValueHint::DateTime => normalize_datetime(value),
        ValueHint::DateTimeTz => normalize_datetime_tz(value),
        ValueHint::Date => normalize_date(value),
        ValueHint::Time => normalize_time(value),
        ValueHint::Interval => normalize_interval(value),
        ValueHint::Float4 => normalize_float4(value),
        ValueHint::Json => normalize_json(value),
        ValueHint::Uuid => normalize_uuid(value),
        ValueHint::Geometry => normalize_geometry(value),
        ValueHint::Geography => normalize_geography(value),
        ValueHint::MappedEnum {
            type_name,
            mappings,
            json_list,
        } => normalize_mapped_enum(value, type_name, json_list, |label| {
            mappings
                .iter()
                .find(|(_, physical)| *physical == label)
                .map(|(logical, _)| *logical)
        }),
    }
}

/// Name used for a hint in diagnostics.
pub fn hint_name(hint: ValueHint) -> &'static str {
    match hint {
        ValueHint::Decimal => "Decimal",
        ValueHint::DateTime => "DateTime",
        ValueHint::DateTimeTz => "DateTimeTz",
        ValueHint::Date => "Date",
        ValueHint::Time => "Time",
        ValueHint::Interval => "Interval",
        ValueHint::Float4 => "Float4",
        ValueHint::Json => "Json",
        ValueHint::Uuid => "Uuid",
        ValueHint::Geometry => "Geometry",
        ValueHint::Geography => "Geography",
        ValueHint::MappedEnum { type_name, .. } => type_name,
    }
}

/// Decode database labels in a scalar, a native array or a JSON-stored enum list.
pub fn normalize_mapped_enum<'a>(
    value: Value,
    type_name: &str,
    json_list: bool,
    logical_name: impl Fn(&str) -> Option<&'a str> + Copy,
) -> Result<Value, HintMismatch> {
    let value = if json_list && !matches!(value, Value::Null | Value::Array(_)) {
        match normalize_json(value)? {
            Value::Json(serde_json::Value::Array(items)) => Value::Array(
                items
                    .into_iter()
                    .map(|item| match item {
                        serde_json::Value::String(label) => Value::String(label),
                        serde_json::Value::Null => Value::Null,
                        other => Value::Json(other),
                    })
                    .collect(),
            ),
            other => return Err(HintMismatch::Incompatible(other)),
        }
    } else {
        value
    };
    match value {
        Value::Null | Value::MappedEnum(_) => Ok(value),
        Value::String(label) | Value::Enum { value: label, .. } => Ok(Value::mapped_enum(
            logical_name(&label).unwrap_or(&label),
            &label,
            type_name,
        )),
        Value::Array(items) => items
            .into_iter()
            .map(|item| normalize_mapped_enum(item, type_name, false, logical_name))
            .collect::<Result<_, _>>()
            .map(Value::Array),
        other => Err(HintMismatch::Incompatible(other)),
    }
}

fn normalize_decimal(value: Value) -> Result<Value, HintMismatch> {
    match value {
        Value::Decimal(decimal) => Ok(Value::Decimal(decimal)),
        Value::I32(n) => parse_decimal(&n.to_string()),
        Value::I64(n) => parse_decimal(&n.to_string()),
        Value::F64(n) if n.is_finite() => decimal_from_float(n),
        Value::String(raw) => parse_decimal(&raw),
        other => Err(HintMismatch::Incompatible(other)),
    }
}

/// Read a float that stands for a decimal, as SQLite stores one, to the
/// [`f64::DIGITS`] significant digits a float holds exactly.
///
/// The digits past them are the float's own rounding: the sum of `0.1` and
/// `0.2` would read `0.30000000000000004`. A decimal of at most that many
/// digits reads back as written, as SQLite also prints it.
fn decimal_from_float(n: f64) -> Result<Value, HintMismatch> {
    let digits = (f64::DIGITS - 1) as usize;
    rust_decimal::Decimal::from_scientific_lossy(&format!("{n:.digits$e}"))
        .map(|decimal| Value::Decimal(decimal.normalize()))
        .map_err(|_| HintMismatch::Parse(n.to_string()))
}

fn normalize_datetime(value: Value) -> Result<Value, HintMismatch> {
    match value {
        Value::DateTime(dt) => Ok(Value::DateTime(dt)),
        Value::String(raw) => parse_datetime(&raw)
            .map(Value::DateTime)
            .ok_or(HintMismatch::Parse(raw)),
        other => Err(HintMismatch::Incompatible(other)),
    }
}

fn normalize_datetime_tz(value: Value) -> Result<Value, HintMismatch> {
    match value {
        Value::DateTimeTz(dt) => Ok(Value::DateTimeTz(dt)),
        Value::DateTime(dt) => Ok(Value::DateTimeTz(dt.assume_utc())),
        Value::String(raw) => parse_datetime_tz(&raw)
            .map(Value::DateTimeTz)
            .ok_or(HintMismatch::Parse(raw)),
        other => Err(HintMismatch::Incompatible(other)),
    }
}

fn normalize_date(value: Value) -> Result<Value, HintMismatch> {
    match value {
        Value::Date(date) => Ok(Value::Date(date)),
        Value::String(raw) => parse_date(&raw)
            .map(Value::Date)
            .ok_or(HintMismatch::Parse(raw)),
        other => Err(HintMismatch::Incompatible(other)),
    }
}

fn normalize_time(value: Value) -> Result<Value, HintMismatch> {
    match value {
        Value::Time(time) => Ok(Value::Time(time)),
        Value::String(raw) => parse_time(&raw)
            .map(Value::Time)
            .ok_or(HintMismatch::Parse(raw)),
        other => Err(HintMismatch::Incompatible(other)),
    }
}

fn normalize_interval(value: Value) -> Result<Value, HintMismatch> {
    match value {
        Value::Interval(interval) => Ok(Value::Interval(interval)),
        Value::String(raw) => raw
            .parse::<Interval>()
            .map(Value::Interval)
            .map_err(|_| HintMismatch::Parse(raw)),
        other => Err(HintMismatch::Incompatible(other)),
    }
}

fn normalize_float4(value: Value) -> Result<Value, HintMismatch> {
    match value {
        Value::F32(n) => Ok(Value::F32(n)),
        Value::F64(n) => Ok(Value::F32(n as f32)),
        Value::I32(n) => Ok(Value::F32(n as f32)),
        Value::I64(n) => Ok(Value::F32(n as f32)),
        Value::String(raw) => raw
            .parse::<f32>()
            .map(Value::F32)
            .map_err(|_| HintMismatch::Parse(raw)),
        other => Err(HintMismatch::Incompatible(other)),
    }
}

fn normalize_json(value: Value) -> Result<Value, HintMismatch> {
    match value {
        Value::Json(json) => Ok(Value::Json(json)),
        Value::String(raw) => serde_json::from_str::<serde_json::Value>(&raw)
            .map(Value::Json)
            .map_err(|_| HintMismatch::Parse(raw)),
        other => Ok(Value::Json(other.to_json_plain())),
    }
}

fn normalize_uuid(value: Value) -> Result<Value, HintMismatch> {
    match value {
        Value::Uuid(uuid) => Ok(Value::Uuid(uuid)),
        Value::String(raw) => Uuid::parse_str(&raw)
            .map(Value::Uuid)
            .map_err(|_| HintMismatch::Parse(raw)),
        other => Err(HintMismatch::Incompatible(other)),
    }
}

fn normalize_geometry(value: Value) -> Result<Value, HintMismatch> {
    match value {
        Value::Geometry(raw) | Value::String(raw) => Ok(Value::Geometry(raw)),
        other => Err(HintMismatch::Incompatible(other)),
    }
}

fn normalize_geography(value: Value) -> Result<Value, HintMismatch> {
    match value {
        Value::Geography(raw) | Value::String(raw) => Ok(Value::Geography(raw)),
        other => Err(HintMismatch::Incompatible(other)),
    }
}

fn parse_decimal(raw: &str) -> Result<Value, HintMismatch> {
    rust_decimal::Decimal::from_str(raw)
        .map(Value::Decimal)
        .map_err(|_| HintMismatch::Parse(raw.to_string()))
}
