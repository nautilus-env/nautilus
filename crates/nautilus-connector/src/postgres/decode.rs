//! One row decoded through the statement's column plan.
//!
//! Every column kind the plan can carry is answered here; the families that
//! need more than one sqlx call of their own live in the sibling modules.

use nautilus_core::{Interval, Value};
use sqlx::postgres::PgRow;
use sqlx::postgres::types::{PgHstore, PgInterval};
use sqlx::{Row as SqlxRow, ValueRef};
use uuid::Uuid;

use super::arrays::parse_pg_2d_array;
use super::composite::{PgRecordLiteral, decode_pg_composite_literal};
use super::decode_plan::{PgArrayElem, PgColumnDecode, PgColumnPlan};
use super::inet::PgInet;
use super::ltree::PgLtree;
use super::numeric::PgNumericText;

fn interval_value(value: PgInterval) -> Value {
    Value::Interval(Interval::new(value.months, value.days, value.microseconds))
}

/// Decode an array whose elements may be NULL, mapping each present element.
fn decode_array<T, F>(row: &PgRow, idx: usize, context: &str, map: F) -> Result<Value>
where
    T: for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres>,
    F: Fn(T) -> Value,
{
    sqlx::Row::try_get_unchecked::<Vec<Option<T>>, _>(row, idx)
        .map(|items| {
            Value::Array(
                items
                    .into_iter()
                    .map(|item| item.map_or(Value::Null, &map))
                    .collect(),
            )
        })
        .map_err(|e| Error::row_decode(e, context))
}
use super::vector::decode_pg_vector;
use crate::Row;
use crate::error::{ConnectorError as Error, Result};

pub(super) fn decode_row_with_plan(plan: &PgColumnPlan, row: &PgRow) -> Result<Row> {
    let column_count = row.columns().len();
    if column_count != plan.kinds.len() {
        return Err(Error::row_decode_msg(format!(
            "Column plan covers {} columns but the row has {}",
            plan.kinds.len(),
            column_count
        )));
    }

    let mut row_data = Row::with_capacity(column_count);
    for (i, (name, kind)) in plan.names.iter().zip(&plan.kinds).enumerate() {
        let value = decode_value(row, i, kind)?;
        row_data.push_column(std::sync::Arc::clone(name), value);
    }

    Ok(row_data)
}

/// Decode a value from a sqlx row by index, using the pre-resolved column kind.
fn decode_value(row: &PgRow, idx: usize, kind: &PgColumnDecode) -> Result<Value> {
    if let Ok(is_null) = sqlx::Row::try_get_raw(row, idx).map(|raw| raw.is_null())
        && is_null
    {
        return Ok(Value::Null);
    }

    match kind {
        PgColumnDecode::Composite => row
            .try_get_raw(idx)
            .map_err(|e| Error::row_decode(e, "Failed to read composite value"))
            .and_then(decode_pg_composite_literal)
            .map(Value::String),
        PgColumnDecode::CompositeArray => decode_array(
            row,
            idx,
            "Failed to decode composite array",
            |item: PgRecordLiteral| Value::String(item.0),
        ),

        PgColumnDecode::Bool => sqlx::Row::try_get_unchecked::<bool, _>(row, idx)
            .map(Value::Bool)
            .map_err(|e| Error::row_decode(e, "Failed to decode BOOL")),

        PgColumnDecode::Int2 => sqlx::Row::try_get_unchecked::<i16, _>(row, idx)
            .map(|value| Value::I64(value as i64))
            .map_err(|e| Error::row_decode(e, "Failed to decode INT2")),

        PgColumnDecode::Int4 => sqlx::Row::try_get_unchecked::<i32, _>(row, idx)
            .map(|value| Value::I64(value as i64))
            .map_err(|e| Error::row_decode(e, "Failed to decode INT4")),

        PgColumnDecode::Int8 => sqlx::Row::try_get_unchecked::<i64, _>(row, idx)
            .map(Value::I64)
            .map_err(|e| Error::row_decode(e, "Failed to decode INT8")),

        PgColumnDecode::Float4 => sqlx::Row::try_get_unchecked::<f32, _>(row, idx)
            .map(Value::F32)
            .map_err(|e| Error::row_decode(e, "Failed to decode FLOAT4")),

        PgColumnDecode::Float8 => sqlx::Row::try_get_unchecked::<f64, _>(row, idx)
            .map(Value::F64)
            .map_err(|e| Error::row_decode(e, "Failed to decode FLOAT8")),

        PgColumnDecode::Text => sqlx::Row::try_get_unchecked::<String, _>(row, idx)
            .map(Value::String)
            .map_err(|e| Error::row_decode(e, "Failed to decode string")),

        PgColumnDecode::Ltree => sqlx::Row::try_get_unchecked::<PgLtree, _>(row, idx)
            .map(|path| Value::String(path.0))
            .map_err(|e| Error::row_decode(e, "Failed to decode LTREE")),

        PgColumnDecode::Geometry => sqlx::Row::try_get_unchecked::<String, _>(row, idx)
            .map(Value::Geometry)
            .map_err(|e| Error::row_decode(e, "Failed to decode GEOMETRY")),

        PgColumnDecode::Geography => sqlx::Row::try_get_unchecked::<String, _>(row, idx)
            .map(Value::Geography)
            .map_err(|e| Error::row_decode(e, "Failed to decode GEOGRAPHY")),

        PgColumnDecode::Hstore => sqlx::Row::try_get_unchecked::<PgHstore, _>(row, idx)
            .map(|map| Value::Hstore(map.0))
            .map_err(|e| Error::row_decode(e, "Failed to decode HSTORE")),

        PgColumnDecode::Vector => decode_pg_vector(row, idx),

        PgColumnDecode::Bytes => sqlx::Row::try_get_unchecked::<Vec<u8>, _>(row, idx)
            .map(Value::Bytes)
            .map_err(|e| Error::row_decode(e, "Failed to decode bytes")),

        PgColumnDecode::Uuid => sqlx::Row::try_get_unchecked::<Uuid, _>(row, idx)
            .map(Value::Uuid)
            .map_err(|e| Error::row_decode(e, "Failed to decode UUID")),

        PgColumnDecode::Timestamp => {
            sqlx::Row::try_get_unchecked::<time::PrimitiveDateTime, _>(row, idx)
                .map(Value::DateTime)
                .map_err(|e| Error::row_decode(e, "Failed to decode TIMESTAMP"))
        }

        PgColumnDecode::TimestampTz => {
            sqlx::Row::try_get_unchecked::<time::OffsetDateTime, _>(row, idx)
                .map(Value::DateTimeTz)
                .map_err(|e| Error::row_decode(e, "Failed to decode TIMESTAMPTZ"))
        }

        PgColumnDecode::Date => sqlx::Row::try_get_unchecked::<time::Date, _>(row, idx)
            .map(Value::Date)
            .map_err(|e| Error::row_decode(e, "Failed to decode DATE")),

        PgColumnDecode::Time => sqlx::Row::try_get_unchecked::<time::Time, _>(row, idx)
            .map(Value::Time)
            .map_err(|e| Error::row_decode(e, "Failed to decode TIME")),

        PgColumnDecode::Interval => sqlx::Row::try_get_unchecked::<PgInterval, _>(row, idx)
            .map(interval_value)
            .map_err(|e| Error::row_decode(e, "Failed to decode INTERVAL")),

        PgColumnDecode::Inet => sqlx::Row::try_get_unchecked::<PgInet, _>(row, idx)
            .map(|address| Value::String(address.0))
            .map_err(|e| Error::row_decode(e, "Failed to decode INET")),

        PgColumnDecode::Numeric => sqlx::Row::try_get_unchecked::<PgNumericText, _>(row, idx)
            .map_err(|e| Error::row_decode(e, "Failed to decode NUMERIC"))
            .and_then(|number| {
                number.into_value().map_err(|message| {
                    Error::row_decode_msg(format!("Failed to decode NUMERIC: {message}"))
                })
            }),

        // Handle PostgreSQL 2D array types (TEXT[][], INT4[][], etc.)
        // sqlx doesn't support 2D array decoding natively, so we decode
        // the text representation and parse the PostgreSQL array literal.
        PgColumnDecode::Array2D(element_type) => {
            sqlx::Row::try_get_unchecked::<String, _>(row, idx)
                .map_err(|e| Error::row_decode(e, "Failed to decode 2D array"))
                .and_then(|s| parse_pg_2d_array(&s, element_type))
        }

        PgColumnDecode::Array(element) => match element {
            PgArrayElem::Ltree => sqlx::Row::try_get_unchecked::<Vec<Option<PgLtree>>, _>(row, idx)
                .map(|paths| {
                    Value::Array(
                        paths
                            .into_iter()
                            .map(|path| path.map_or(Value::Null, |path| Value::String(path.0)))
                            .collect(),
                    )
                })
                .map_err(|e| Error::row_decode(e, "Failed to decode LTREE[]")),
            PgArrayElem::Text => sqlx::Row::try_get_unchecked::<Vec<String>, _>(row, idx)
                .map(|vec| Value::Array(vec.into_iter().map(Value::String).collect()))
                .map_err(|e| Error::row_decode(e, "Failed to decode TEXT[]")),
            PgArrayElem::Geometry => sqlx::Row::try_get_unchecked::<Vec<String>, _>(row, idx)
                .map(|vec| Value::Array(vec.into_iter().map(Value::Geometry).collect()))
                .map_err(|e| Error::row_decode(e, "Failed to decode GEOMETRY[]")),
            PgArrayElem::Geography => sqlx::Row::try_get_unchecked::<Vec<String>, _>(row, idx)
                .map(|vec| Value::Array(vec.into_iter().map(Value::Geography).collect()))
                .map_err(|e| Error::row_decode(e, "Failed to decode GEOGRAPHY[]")),
            PgArrayElem::Hstore => sqlx::Row::try_get_unchecked::<Vec<PgHstore>, _>(row, idx)
                .map(|vec| {
                    Value::Array(vec.into_iter().map(|item| Value::Hstore(item.0)).collect())
                })
                .map_err(|e| Error::row_decode(e, "Failed to decode HSTORE[]")),
            PgArrayElem::Int2 => sqlx::Row::try_get_unchecked::<Vec<i16>, _>(row, idx)
                .map(|vec| {
                    Value::Array(
                        vec.into_iter()
                            .map(|item| Value::I32(item as i32))
                            .collect(),
                    )
                })
                .map_err(|e| Error::row_decode(e, "Failed to decode SMALLINT[]")),
            PgArrayElem::Int4 => sqlx::Row::try_get_unchecked::<Vec<i32>, _>(row, idx)
                .map(|vec| Value::Array(vec.into_iter().map(Value::I32).collect()))
                .map_err(|e| Error::row_decode(e, "Failed to decode INT[]")),
            PgArrayElem::Int8 => sqlx::Row::try_get_unchecked::<Vec<i64>, _>(row, idx)
                .map(|vec| Value::Array(vec.into_iter().map(Value::I64).collect()))
                .map_err(|e| Error::row_decode(e, "Failed to decode BIGINT[]")),
            PgArrayElem::Float4 => sqlx::Row::try_get_unchecked::<Vec<f32>, _>(row, idx)
                .map(|vec| Value::Array(vec.into_iter().map(Value::F32).collect()))
                .map_err(|e| Error::row_decode(e, "Failed to decode REAL[]")),
            PgArrayElem::Float8 => sqlx::Row::try_get_unchecked::<Vec<f64>, _>(row, idx)
                .map(|vec| Value::Array(vec.into_iter().map(Value::F64).collect()))
                .map_err(|e| Error::row_decode(e, "Failed to decode FLOAT[]")),
            PgArrayElem::Bool => sqlx::Row::try_get_unchecked::<Vec<bool>, _>(row, idx)
                .map(|vec| Value::Array(vec.into_iter().map(Value::Bool).collect()))
                .map_err(|e| Error::row_decode(e, "Failed to decode BOOL[]")),
            PgArrayElem::Numeric => sqlx::Row::try_get_unchecked::<Vec<PgNumericText>, _>(row, idx)
                .map_err(|e| Error::row_decode(e, "Failed to decode NUMERIC[]"))
                .and_then(|numbers| {
                    numbers
                        .into_iter()
                        .map(PgNumericText::into_value)
                        .collect::<std::result::Result<_, _>>()
                        .map(Value::Array)
                        .map_err(|message| {
                            Error::row_decode_msg(format!("Failed to decode NUMERIC[]: {message}"))
                        })
                }),
            PgArrayElem::Uuid => sqlx::Row::try_get_unchecked::<Vec<Uuid>, _>(row, idx)
                .map(|vec| Value::Array(vec.into_iter().map(Value::Uuid).collect()))
                .map_err(|e| Error::row_decode(e, "Failed to decode UUID[]")),
            PgArrayElem::Timestamp => {
                sqlx::Row::try_get_unchecked::<Vec<time::PrimitiveDateTime>, _>(row, idx)
                    .map(|vec| Value::Array(vec.into_iter().map(Value::DateTime).collect()))
                    .map_err(|e| Error::row_decode(e, "Failed to decode TIMESTAMP[]"))
            }
            PgArrayElem::TimestampTz => {
                sqlx::Row::try_get_unchecked::<Vec<time::OffsetDateTime>, _>(row, idx)
                    .map(|vec| Value::Array(vec.into_iter().map(Value::DateTimeTz).collect()))
                    .map_err(|e| Error::row_decode(e, "Failed to decode TIMESTAMPTZ[]"))
            }
            PgArrayElem::Date => {
                decode_array::<time::Date, _>(row, idx, "Failed to decode DATE[]", Value::Date)
            }
            PgArrayElem::Time => {
                decode_array::<time::Time, _>(row, idx, "Failed to decode TIME[]", Value::Time)
            }
            PgArrayElem::Interval => decode_array::<PgInterval, _>(
                row,
                idx,
                "Failed to decode INTERVAL[]",
                interval_value,
            ),
            PgArrayElem::Inet => {
                decode_array::<PgInet, _>(row, idx, "Failed to decode INET[]", |address| {
                    Value::String(address.0)
                })
            }
            PgArrayElem::Unsupported(element_type) => Err(Error::row_decode_msg(format!(
                "Unsupported array element type: {}",
                element_type
            ))),
        },

        PgColumnDecode::Json => sqlx::Row::try_get_unchecked::<serde_json::Value, _>(row, idx)
            .map(Value::Json)
            .map_err(|e| Error::row_decode(e, "Failed to decode JSON")),

        PgColumnDecode::Unknown(type_name) => {
            // For unknown types (custom enums, domains, composite types, etc.)
            // we bypass sqlx's type-compatibility check so the raw text
            // representation is returned regardless of the server-side type OID.
            sqlx::Row::try_get_unchecked::<String, _>(row, idx)
                .map(Value::String)
                .map_err(|e| {
                    Error::row_decode_msg(format!(
                        "Unsupported type '{}' at column {}: {}",
                        type_name, idx, e
                    ))
                })
        }
    }
}
