//! Parameter binding: a [`Value`] handed to sqlx as a PostgreSQL parameter.
//!
//! Arrays bind as typed slices when every element shares a type, and the
//! values PostgreSQL has no sqlx type for — vectors and composites — are bound
//! as the literal text the server parses back.

use nautilus_core::{NullType, Value};
use sqlx::postgres::types::{PgHstore, PgInterval};

use super::{arrays::push_pg_array_element, binary::format_pg_bytea_hex, numeric::PgNumericText};
use crate::SqlxQuery;
use crate::error::{ConnectorError as Error, Result};
use crate::utils::WholeMicroseconds;

#[derive(Debug, Clone, PartialEq)]
enum PgArrayBinding {
    Strings(Vec<Option<String>>),
    Bytes(Vec<Option<Vec<u8>>>),
    Json(Vec<Option<serde_json::Value>>),
    Hstores(Vec<Option<PgHstore>>),
    Geometries(Vec<Option<String>>),
    Geographies(Vec<Option<String>>),
    I32s(Vec<Option<i32>>),
    I64s(Vec<Option<i64>>),
    F64s(Vec<Option<f64>>),
    F32s(Vec<Option<f32>>),
    Bools(Vec<Option<bool>>),
    Decimals(Vec<Option<rust_decimal::Decimal>>),
    Numerics(Vec<Option<PgNumericText>>),
    Uuids(Vec<Option<uuid::Uuid>>),
    DateTimes(Vec<Option<time::PrimitiveDateTime>>),
    DateTimeTzs(Vec<Option<time::OffsetDateTime>>),
    Dates(Vec<Option<time::Date>>),
    Times(Vec<Option<time::Time>>),
    Intervals(Vec<Option<PgInterval>>),
}

/// Collect a homogeneous slice of [`Value`]s into a typed vector for array binding.
///
/// Matches every element against `Value::$variant`, applying `$elem => $map` to
/// extract the bound element. Nulls keep their position, and any element of
/// a different type produces a descriptive `expected $expected` error.
macro_rules! collect_pg_array {
    ($items:expr, $variant:ident, $elem:pat => $map:expr, $expected:literal) => {{
        let mut values = Vec::with_capacity($items.len());
        for (idx, item) in $items.iter().enumerate() {
            match item {
                Value::$variant($elem) => values.push(Some($map)),
                Value::Null => values.push(None),
                other => {
                    return Err(Error::database_msg(format!(
                        "PostgreSQL array element at index {} has type {:?}; expected {}",
                        idx, other, $expected
                    )));
                }
            }
        }
        values
    }};
}

fn bindable_pg_array(items: &[Value]) -> Result<Option<PgArrayBinding>> {
    let Some(first) = items.iter().find(|item| !matches!(item, Value::Null)) else {
        return Ok(Some(PgArrayBinding::Strings(vec![None; items.len()])));
    };

    let binding = match first {
        Value::String(_) => {
            PgArrayBinding::Strings(collect_pg_array!(items, String, v => v.clone(), "String"))
        }
        Value::Bytes(_) => {
            PgArrayBinding::Bytes(collect_pg_array!(items, Bytes, v => v.clone(), "Bytes"))
        }
        Value::Json(_) => {
            PgArrayBinding::Json(collect_pg_array!(items, Json, v => v.clone(), "Json"))
        }
        // Extension values and enum labels bind as text; the dialect casts a
        // homogeneous array to its named element type's array.
        Value::Extension { .. } => PgArrayBinding::Strings(collect_pg_extension_array(items)?),
        Value::Enum { .. } | Value::MappedEnum(_) => {
            PgArrayBinding::Strings(collect_pg_enum_array(items)?)
        }
        Value::Composite { .. } => PgArrayBinding::Strings(
            items
                .iter()
                .enumerate()
                .map(|(index, item)| match item {
                    Value::Composite { fields, .. } => {
                        encode_pg_composite_literal(fields).map(Some)
                    }
                    Value::Null => Ok(None),
                    _ => Err(Error::database_msg(format!(
                        "PostgreSQL array element at index {index} must be a composite"
                    ))),
                })
                .collect::<Result<_>>()?,
        ),
        Value::Hstore(_) => PgArrayBinding::Hstores(
            collect_pg_array!(items, Hstore, v => PgHstore(v.clone()), "Hstore"),
        ),
        Value::Geometry(_) => PgArrayBinding::Geometries(
            collect_pg_array!(items, Geometry, v => v.clone(), "Geometry"),
        ),
        Value::Geography(_) => PgArrayBinding::Geographies(
            collect_pg_array!(items, Geography, v => v.clone(), "Geography"),
        ),
        Value::I32(_) => PgArrayBinding::I32s(collect_pg_array!(items, I32, v => *v, "I32")),
        Value::I64(_) => PgArrayBinding::I64s(collect_pg_array!(items, I64, v => *v, "I64")),
        Value::F64(_) => PgArrayBinding::F64s(collect_pg_array!(items, F64, v => *v, "F64")),
        Value::F32(_) => PgArrayBinding::F32s(collect_pg_array!(items, F32, v => *v, "F32")),
        Value::Bool(_) => PgArrayBinding::Bools(collect_pg_array!(items, Bool, v => *v, "Bool")),
        Value::Decimal(_) | Value::WideDecimal(_) => collect_pg_decimal_array(items)?,
        Value::Uuid(_) => PgArrayBinding::Uuids(collect_pg_array!(items, Uuid, v => *v, "Uuid")),
        Value::DateTime(_) => PgArrayBinding::DateTimes(
            collect_pg_array!(items, DateTime, v => v.whole_microseconds(), "DateTime"),
        ),
        Value::DateTimeTz(_) => PgArrayBinding::DateTimeTzs(
            collect_pg_array!(items, DateTimeTz, v => v.whole_microseconds(), "DateTimeTz"),
        ),
        Value::Date(_) => PgArrayBinding::Dates(collect_pg_array!(items, Date, v => *v, "Date")),
        Value::Time(_) => PgArrayBinding::Times(
            collect_pg_array!(items, Time, v => v.whole_microseconds(), "Time"),
        ),
        Value::Interval(_) => PgArrayBinding::Intervals(
            collect_pg_array!(items, Interval, v => pg_interval(*v), "Interval"),
        ),
        _ => return Ok(None),
    };

    Ok(Some(binding))
}

/// Decimals bind as `numeric[]`: natively while every element is a
/// [`Value::Decimal`], and as exact text once one is a [`Value::WideDecimal`].
fn collect_pg_decimal_array(items: &[Value]) -> Result<PgArrayBinding> {
    if items
        .iter()
        .all(|item| matches!(item, Value::Decimal(_) | Value::Null))
    {
        return Ok(PgArrayBinding::Decimals(
            collect_pg_array!(items, Decimal, v => *v, "Decimal"),
        ));
    }
    let mut values = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        match item {
            Value::Decimal(decimal) => values.push(Some(PgNumericText(decimal.to_string()))),
            Value::WideDecimal(text) => values.push(Some(PgNumericText(text.clone()))),
            Value::Null => values.push(None),
            other => {
                return Err(Error::database_msg(format!(
                    "PostgreSQL array element at index {} has type {:?}; expected Decimal",
                    idx, other
                )));
            }
        }
    }
    Ok(PgArrayBinding::Numerics(values))
}

fn collect_pg_extension_array(items: &[Value]) -> Result<Vec<Option<String>>> {
    let mut values = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        match item {
            Value::Extension { value, .. } | Value::String(value) => {
                values.push(Some(value.clone()))
            }
            Value::Null => values.push(None),
            other => {
                return Err(Error::database_msg(format!(
                    "PostgreSQL array element at index {} has type {:?}; expected an extension scalar",
                    idx, other
                )));
            }
        }
    }
    Ok(values)
}

fn collect_pg_enum_array(items: &[Value]) -> Result<Vec<Option<String>>> {
    let mut values = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        match item {
            Value::Enum { value, .. } => values.push(Some(value.clone())),
            Value::MappedEnum(value) => values.push(Some(value.db_label.clone())),
            Value::Null => values.push(None),
            other => {
                return Err(Error::database_msg(format!(
                    "PostgreSQL array element at index {} has type {:?}; expected Enum",
                    idx, other
                )));
            }
        }
    }
    Ok(values)
}

/// Binds a [`Value`] to a PostgreSQL sqlx query as a typed parameter.
///
/// Uses native binding for `Decimal`, `DateTime`, and `Uuid` (PG-specific), as
/// values and as array elements. Array values are bound as typed slices when the
/// element type is known; unknown or mixed-type arrays fall back to JSON string
/// serialization.
pub(crate) fn bind_value(
    query: SqlxQuery<sqlx::Postgres>,
    value: &Value,
) -> Result<SqlxQuery<sqlx::Postgres>> {
    match value {
        Value::Null => Ok(query.bind(None::<String>)),
        Value::TypedNull(kind) => Ok(match kind {
            NullType::BigInt => query.bind(None::<i64>),
            NullType::Bytes => query.bind(None::<Vec<u8>>),
            NullType::Date => query.bind(None::<time::Date>),
            NullType::DateTime => query.bind(None::<time::PrimitiveDateTime>),
            NullType::DateTimeTz => query.bind(None::<time::OffsetDateTime>),
            NullType::Decimal => query.bind(None::<rust_decimal::Decimal>),
            NullType::Interval => query.bind(None::<PgInterval>),
            NullType::Time => query.bind(None::<time::Time>),
            NullType::Uuid => query.bind(None::<uuid::Uuid>),
        }),
        Value::Bool(b) => Ok(query.bind(b)),
        Value::I32(i) => Ok(query.bind(i)),
        Value::I64(i) => Ok(query.bind(i)),
        Value::F64(f) => Ok(query.bind(f)),
        Value::F32(f) => Ok(query.bind(f)),
        Value::Decimal(d) => Ok(query.bind(d)),
        Value::WideDecimal(text) => Ok(query.bind(PgNumericText(text.clone()))),
        Value::DateTime(dt) => Ok(query.bind(dt.whole_microseconds())),
        Value::DateTimeTz(dt) => Ok(query.bind(dt.whole_microseconds())),
        Value::Date(d) => Ok(query.bind(*d)),
        Value::Time(t) => Ok(query.bind(t.whole_microseconds())),
        Value::Interval(i) => Ok(query.bind(pg_interval(*i))),
        Value::Uuid(u) => Ok(query.bind(*u)),
        Value::String(s) => Ok(query.bind(s.as_str())),
        Value::Hstore(map) => Ok(query.bind(PgHstore(map.clone()))),
        Value::Geometry(raw) | Value::Geography(raw) => Ok(query.bind(raw.as_str())),
        Value::Vector(values) => Ok(query.bind(format_pg_vector(values)?)),
        Value::Bytes(b) => Ok(query.bind(b.as_slice())),
        Value::Json(j) => Ok(query.bind(j.to_string())),
        Value::Array(items) => match bindable_pg_array(items)? {
            Some(PgArrayBinding::Strings(values)) => Ok(query.bind(values)),
            Some(PgArrayBinding::Bytes(values)) => Ok(query.bind(values)),
            Some(PgArrayBinding::Json(values)) => Ok(query.bind(values)),
            Some(PgArrayBinding::Hstores(values)) => Ok(query.bind(values)),
            Some(PgArrayBinding::Geometries(values)) => Ok(query.bind(values)),
            Some(PgArrayBinding::Geographies(values)) => Ok(query.bind(values)),
            Some(PgArrayBinding::I32s(values)) => Ok(query.bind(values)),
            Some(PgArrayBinding::I64s(values)) => Ok(query.bind(values)),
            Some(PgArrayBinding::F64s(values)) => Ok(query.bind(values)),
            Some(PgArrayBinding::F32s(values)) => Ok(query.bind(values)),
            Some(PgArrayBinding::Bools(values)) => Ok(query.bind(values)),
            Some(PgArrayBinding::Decimals(values)) => Ok(query.bind(values)),
            Some(PgArrayBinding::Numerics(values)) => Ok(query.bind(values)),
            Some(PgArrayBinding::Uuids(values)) => Ok(query.bind(values)),
            Some(PgArrayBinding::DateTimes(values)) => Ok(query.bind(values)),
            Some(PgArrayBinding::DateTimeTzs(values)) => Ok(query.bind(values)),
            Some(PgArrayBinding::Dates(values)) => Ok(query.bind(values)),
            Some(PgArrayBinding::Times(values)) => Ok(query.bind(values)),
            Some(PgArrayBinding::Intervals(values)) => Ok(query.bind(values)),
            None => {
                let strings: Vec<String> = items
                    .iter()
                    .map(|v| crate::utils::value_to_json(v).to_string())
                    .collect();
                Ok(query.bind(strings))
            }
        },
        Value::Array2D(_) => {
            // Bind 2D arrays as a JSON string.
            // sqlx does not support multi-dimensional PostgreSQL arrays directly,
            // so we serialize to JSON and let the query cast if necessary.
            Ok(query.bind(crate::utils::value_to_json(value).to_string()))
        }
        // The PG dialect already appends `::type_name` to the placeholder, so
        // we only need to bind the underlying string value here.
        Value::Extension { value, .. } | Value::Enum { value, .. } => {
            Ok(query.bind(value.as_str()))
        }
        Value::MappedEnum(value) => Ok(query.bind(value.db_label.as_str())),
        // The PG dialect appends `::type_name`; we bind the composite as its
        // record-literal text form and let PostgreSQL parse and cast it.
        Value::Composite { fields, .. } => Ok(query.bind(encode_pg_composite_literal(fields)?)),
    }
}

fn pg_interval(interval: nautilus_core::Interval) -> PgInterval {
    PgInterval {
        months: interval.months,
        days: interval.days,
        microseconds: interval.microseconds,
    }
}

/// Encode composite-type field values as a PostgreSQL record literal, e.g.
/// `("0","0","")`. Every non-NULL field is double-quoted (PostgreSQL strips the
/// quotes and re-parses each field with the target column's input function), and
/// NULL fields are emitted as an empty slot. This keeps the encoder free of
/// per-type quoting heuristics.
fn encode_pg_composite_literal(fields: &[Value]) -> Result<String> {
    let mut out = String::with_capacity(fields.len().saturating_mul(8) + 2);
    out.push('(');
    for (idx, field) in fields.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        if let Some(text) = composite_field_text(field)? {
            push_quoted_composite_field(&mut out, &text);
        }
        // `None` => SQL NULL => empty slot.
    }
    out.push(')');
    Ok(out)
}

/// Render a single composite field value to the text PostgreSQL expects inside a
/// record literal. Returns `None` for NULL fields.
fn composite_field_text(value: &Value) -> Result<Option<String>> {
    let text = match value {
        Value::Null | Value::TypedNull(_) => return Ok(None),
        Value::Bool(b) => if *b { "t" } else { "f" }.to_string(),
        Value::I32(i) => i.to_string(),
        Value::I64(i) => i.to_string(),
        Value::F64(f) => f.to_string(),
        Value::F32(f) => f.to_string(),
        Value::Decimal(d) => d.to_string(),
        Value::WideDecimal(text) => text.clone(),
        Value::DateTime(dt) => {
            let dt = dt.whole_microseconds();
            format!(
                "{} {}",
                nautilus_core::IsoDate(dt.date()),
                nautilus_core::IsoTime(dt.time())
            )
        }
        Value::DateTimeTz(dt) => {
            let utc = nautilus_core::utc_wall_time(dt.whole_microseconds());
            format!(
                "{} {}+00",
                nautilus_core::IsoDate(utc.date()),
                nautilus_core::IsoTime(utc.time())
            )
        }
        Value::Date(d) => nautilus_core::IsoDate(*d).to_string(),
        Value::Bytes(bytes) => format_pg_bytea_hex(bytes),
        Value::Time(t) => nautilus_core::IsoTime(t.whole_microseconds()).to_string(),
        Value::Interval(i) => i.to_string(),
        Value::Uuid(u) => u.to_string(),
        Value::String(s) => s.clone(),
        Value::Extension { value, .. } | Value::Enum { value, .. } => value.clone(),
        Value::MappedEnum(value) => value.db_label.clone(),
        Value::Geometry(raw) | Value::Geography(raw) => raw.clone(),
        Value::Vector(values) => format_pg_vector(values)?,
        Value::Json(j) => j.to_string(),
        Value::Composite { fields, .. } => encode_pg_composite_literal(fields)?,
        Value::Array(values) => {
            let mut array = String::from("{");
            for (index, item) in values.iter().enumerate() {
                if index != 0 {
                    array.push(',');
                }
                push_pg_array_element(&mut array, composite_field_text(item)?.as_deref());
            }
            array.push('}');
            array
        }
        other => crate::utils::value_to_json(other).to_string(),
    };
    Ok(Some(text))
}

/// Append `text` as a double-quoted composite field, escaping `"` and `\`.
fn push_quoted_composite_field(out: &mut String, text: &str) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\"\""),
            '\\' => out.push_str("\\\\"),
            _ => out.push(ch),
        }
    }
    out.push('"');
}

fn format_pg_vector(values: &[f32]) -> Result<String> {
    let mut out = String::with_capacity(values.len().saturating_mul(8) + 2);
    out.push('[');
    for (idx, value) in values.iter().enumerate() {
        if !value.is_finite() {
            return Err(Error::database_msg(format!(
                "PostgreSQL vector element at index {} is not finite",
                idx
            )));
        }
        if idx > 0 {
            out.push(',');
        }
        out.push_str(&value.to_string());
    }
    out.push(']');
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bindable_pg_array_keeps_homogeneous_strings() {
        let binding = bindable_pg_array(&[
            Value::String("a".to_string()),
            Value::String("b".to_string()),
        ])
        .expect("string array should bind");

        assert_eq!(
            binding,
            Some(PgArrayBinding::Strings(vec![
                Some("a".to_string()),
                Some("b".to_string())
            ]))
        );
    }

    #[test]
    fn bindable_pg_array_keeps_nulls_in_typed_arrays() {
        let binding = bindable_pg_array(&[Value::Null, Value::I32(1), Value::Null]).unwrap();
        assert_eq!(
            binding,
            Some(PgArrayBinding::I32s(vec![None, Some(1), None]))
        );
    }

    #[test]
    fn composite_literal_encodes_scalar_fields() {
        let literal = encode_pg_composite_literal(&[
            Value::I32(0),
            Value::I32(3),
            Value::F64(1.5),
            Value::Bool(true),
        ])
        .expect("composite should encode");

        assert_eq!(literal, "(\"0\",\"3\",\"1.5\",\"t\")");
    }

    #[test]
    fn composite_literal_emits_empty_slot_for_null() {
        let literal =
            encode_pg_composite_literal(&[Value::I32(7), Value::Null, Value::String("x".into())])
                .expect("composite should encode");

        assert_eq!(literal, "(\"7\",,\"x\")");
    }

    #[test]
    fn composite_literal_escapes_quotes_and_backslashes() {
        let literal =
            encode_pg_composite_literal(&[Value::String("a\"b\\c".into())]).expect("should encode");

        assert_eq!(literal, "(\"a\"\"b\\\\c\")");
    }

    #[test]
    fn bindable_pg_array_keeps_homogeneous_hstores() {
        let binding = bindable_pg_array(&[
            Value::Hstore(std::collections::BTreeMap::from([(
                "display_name".to_string(),
                Some("Bob".to_string()),
            )])),
            Value::Hstore(std::collections::BTreeMap::from([(
                "nickname".to_string(),
                None,
            )])),
        ])
        .expect("hstore array should bind");

        assert_eq!(
            binding,
            Some(PgArrayBinding::Hstores(vec![
                Some(PgHstore(std::collections::BTreeMap::from([(
                    "display_name".to_string(),
                    Some("Bob".to_string()),
                )]))),
                Some(PgHstore(std::collections::BTreeMap::from([(
                    "nickname".to_string(),
                    None,
                )]))),
            ]))
        );
    }

    #[test]
    fn bindable_pg_array_rejects_mixed_typed_arrays() {
        let err =
            bindable_pg_array(&[Value::Bool(true), Value::String("nope".to_string())]).unwrap_err();
        assert!(err.to_string().contains("expected Bool"));
    }

    #[test]
    fn bindable_pg_array_falls_back_for_unsupported_types() {
        let binding = bindable_pg_array(&[Value::Array(vec![Value::I32(1)])])
            .expect("unsupported arrays should fall back");
        assert_eq!(binding, None);
    }

    #[test]
    fn bindable_pg_array_binds_decimals_uuids_and_datetimes_as_their_own_types() {
        let price = rust_decimal::Decimal::new(150, 2);
        let id = uuid::Uuid::from_u128(7);
        let at = time::macros::datetime!(2026-01-02 03:04:05);

        assert_eq!(
            bindable_pg_array(&[Value::Decimal(price)]).unwrap(),
            Some(PgArrayBinding::Decimals(vec![Some(price)]))
        );
        assert_eq!(
            bindable_pg_array(&[Value::Uuid(id)]).unwrap(),
            Some(PgArrayBinding::Uuids(vec![Some(id)]))
        );
        assert_eq!(
            bindable_pg_array(&[Value::DateTime(at)]).unwrap(),
            Some(PgArrayBinding::DateTimes(vec![Some(at)]))
        );
        let err =
            bindable_pg_array(&[Value::Uuid(id), Value::String("text".to_string())]).unwrap_err();
        assert!(err.to_string().contains("expected Uuid"));
    }

    #[test]
    fn bindable_pg_array_binds_decimals_as_text_once_one_is_wide() {
        let price = rust_decimal::Decimal::new(150, 2);
        let wide = "123456789012345678901234567890".to_string();

        for items in [
            vec![Value::Decimal(price), Value::WideDecimal(wide.clone())],
            vec![Value::WideDecimal(wide.clone()), Value::Decimal(price)],
        ] {
            let Some(PgArrayBinding::Numerics(values)) = bindable_pg_array(&items).unwrap() else {
                panic!("{items:?} should bind as numeric text");
            };
            let texts: Vec<&str> = values
                .iter()
                .flatten()
                .map(|value| value.0.as_str())
                .collect();
            assert!(texts.contains(&"1.50") && texts.contains(&wide.as_str()));
        }
        let values = bindable_pg_array(&[Value::WideDecimal(wide.clone()), Value::Null]).unwrap();
        assert_eq!(
            values,
            Some(PgArrayBinding::Numerics(vec![
                Some(PgNumericText(wide)),
                None
            ]))
        );
    }

    #[test]
    fn bindable_pg_array_binds_the_new_scalars_as_their_own_types() {
        let at = time::macros::datetime!(2026-01-02 03:04:05 UTC);
        let day = time::macros::date!(2026 - 01 - 02);
        let clock = time::macros::time!(03:04:05);
        let span = nautilus_core::Interval::new(1, 2, 3);

        assert_eq!(
            bindable_pg_array(&[Value::F32(0.5)]).unwrap(),
            Some(PgArrayBinding::F32s(vec![Some(0.5)]))
        );
        assert_eq!(
            bindable_pg_array(&[Value::DateTimeTz(at)]).unwrap(),
            Some(PgArrayBinding::DateTimeTzs(vec![Some(at)]))
        );
        assert_eq!(
            bindable_pg_array(&[Value::Date(day)]).unwrap(),
            Some(PgArrayBinding::Dates(vec![Some(day)]))
        );
        assert_eq!(
            bindable_pg_array(&[Value::Time(clock)]).unwrap(),
            Some(PgArrayBinding::Times(vec![Some(clock)]))
        );
        assert_eq!(
            bindable_pg_array(&[Value::Interval(span)]).unwrap(),
            Some(PgArrayBinding::Intervals(vec![Some(PgInterval {
                months: 1,
                days: 2,
                microseconds: 3
            })]))
        );
    }

    #[test]
    fn composite_literal_spells_temporal_fields_as_postgres_reads_them() {
        let literal = encode_pg_composite_literal(&[
            Value::DateTimeTz(time::macros::datetime!(2026-01-02 05:04:05.5 +02:00)),
            Value::Date(time::macros::date!(2026 - 01 - 02)),
            Value::Time(time::macros::time!(03:04:05)),
            Value::Interval(nautilus_core::Interval::new(1, 0, 0)),
            Value::F32(0.1),
        ])
        .unwrap();

        assert_eq!(
            literal,
            "(\"2026-01-02 03:04:05.500+00\",\"2026-01-02\",\"03:04:05\",\"P1M\",\"0.1\")"
        );
    }

    #[test]
    fn temporal_values_are_cut_to_whole_microseconds_in_arrays_and_composites() {
        let late = time::macros::datetime!(1999-12-31 23:59:59.999_999_500);
        let cut = time::macros::datetime!(1999-12-31 23:59:59.999_999);
        let clock = time::macros::time!(23:59:59.999_999_999);

        assert_eq!(
            bindable_pg_array(&[Value::DateTime(late)]).unwrap(),
            Some(PgArrayBinding::DateTimes(vec![Some(cut)]))
        );
        assert_eq!(
            bindable_pg_array(&[Value::DateTimeTz(late.assume_utc())]).unwrap(),
            Some(PgArrayBinding::DateTimeTzs(vec![Some(cut.assume_utc())]))
        );
        assert_eq!(
            bindable_pg_array(&[Value::Time(clock)]).unwrap(),
            Some(PgArrayBinding::Times(vec![Some(
                time::macros::time!(23:59:59.999_999)
            )]))
        );
        assert_eq!(
            encode_pg_composite_literal(&[
                Value::DateTime(late),
                Value::DateTimeTz(late.assume_utc()),
                Value::Time(clock),
            ])
            .unwrap(),
            "(\"1999-12-31 23:59:59.999999\",\"1999-12-31 23:59:59.999999+00\",\"23:59:59.999999\")"
        );
    }

    #[test]
    fn bindable_pg_array_binds_enum_labels_as_text() {
        let label = |value: &str| Value::Enum {
            value: value.to_string(),
            type_name: "orderstatus".to_string(),
        };

        assert_eq!(
            bindable_pg_array(&[label("PENDING"), label("SHIPPED")]).unwrap(),
            Some(PgArrayBinding::Strings(vec![
                Some("PENDING".to_string()),
                Some("SHIPPED".to_string())
            ])),
            "a JSON-text fallback would bind each label in quotes"
        );
        let err = bindable_pg_array(&[label("PENDING"), Value::String("SHIPPED".to_string())])
            .unwrap_err();
        assert!(err.to_string().contains("expected Enum"));
    }

    #[test]
    fn format_pg_vector_uses_pgvector_text_literal() {
        assert_eq!(format_pg_vector(&[1.0, 2.5, 3.25]).unwrap(), "[1,2.5,3.25]");
    }

    #[test]
    fn format_pg_vector_rejects_non_finite_values() {
        let err = format_pg_vector(&[1.0, f32::NAN]).unwrap_err();
        assert!(err.to_string().contains("not finite"));
    }
}
