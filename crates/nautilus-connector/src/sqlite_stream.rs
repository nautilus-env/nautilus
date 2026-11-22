//! SQLite row stream and value decoder.

use crate::error::{ConnectorError as Error, Result};
use crate::row_stream::RowStream;
use crate::Row;
use nautilus_core::Value;
use sqlx::sqlite::SqliteRow;
use sqlx::{Column, Row as SqlxRow, TypeInfo, ValueRef};
use std::sync::Arc;

/// Stream type for SQLite query results.
///
/// A thin alias for the shared [`RowStream`] type.
pub type SqliteRowStream<'conn> = RowStream<'conn>;

/// Decode a sqlx `SqliteRow` into a Nautilus `Row`.
///
/// Standalone single-row entry point: column names are allocated per call.
/// Multi-row paths should prefer [`decode_rows`] or [`streaming_decoder`],
/// which build the names once per statement and share them across rows.
pub(crate) fn decode_row_internal(row: SqliteRow) -> Result<Row> {
    let names = shared_column_names(&row);
    decode_row_ref(&row, &names)
}

/// Decode a batch of rows produced by a single statement, building the shared
/// column names once (on the first row).
///
/// SQLite type classification is already a direct `match` on the type name,
/// and its fallback probing depends on the runtime value, so there is no
/// per-statement plan (unlike PostgreSQL).
pub(crate) fn decode_rows(rows: &[SqliteRow]) -> Result<Vec<Row>> {
    let Some(first) = rows.first() else {
        return Ok(Vec::new());
    };
    let names = shared_column_names(first);
    rows.iter().map(|row| decode_row_ref(row, &names)).collect()
}

/// Stateful decoder for streaming paths: builds the shared column names from
/// the first row that arrives and reuses them for every subsequent row.
pub(crate) fn streaming_decoder() -> impl FnMut(SqliteRow) -> Result<Row> + Send + 'static {
    let mut names: Option<Vec<Arc<str>>> = None;
    move |row| {
        let names = names.get_or_insert_with(|| shared_column_names(&row));
        decode_row_ref(&row, names)
    }
}

fn shared_column_names(row: &SqliteRow) -> Vec<Arc<str>> {
    row.columns()
        .iter()
        .map(|column| Arc::from(column.name()))
        .collect()
}

fn decode_row_ref(row: &SqliteRow, names: &[Arc<str>]) -> Result<Row> {
    let columns = row.columns();
    if columns.len() != names.len() {
        return Err(Error::row_decode_msg(format!(
            "Shared column names cover {} columns but the row has {}",
            names.len(),
            columns.len()
        )));
    }

    let mut row_data = Row::with_capacity(columns.len());
    for (i, (column, name)) in columns.iter().zip(names).enumerate() {
        let value = decode_value(row, i, column.type_info())?;
        row_data.push_column(Arc::clone(name), value);
    }

    Ok(row_data)
}

/// Decode a value from a sqlx SQLite row by index and type.
fn decode_value(
    row: &SqliteRow,
    idx: usize,
    type_info: &sqlx::sqlite::SqliteTypeInfo,
) -> Result<Value> {
    let type_name = type_info.name();

    if let Ok(raw) = sqlx::Row::try_get_raw(row, idx) {
        if raw.is_null() {
            return Ok(Value::Null);
        }
    }

    match type_name {
        "BOOLEAN" | "BOOL" => row
            .try_get::<bool, _>(idx)
            .map(Value::Bool)
            .map_err(|e| Error::row_decode(e, "Failed to decode BOOL")),

        "INTEGER" | "INT" | "BIGINT" | "INT2" | "INT4" | "INT8" | "TINYINT" | "SMALLINT"
        | "MEDIUMINT" => {
            if let Ok(val) = row.try_get::<i64, _>(idx) {
                Ok(Value::I64(val))
            } else if let Ok(val) = row.try_get::<i32, _>(idx) {
                Ok(Value::I64(val as i64))
            } else {
                Err(Error::row_decode_msg(format!(
                    "Failed to decode integer type: {}",
                    type_name
                )))
            }
        }

        "REAL" | "FLOAT" | "DOUBLE" | "FLOAT4" | "FLOAT8" | "DOUBLE PRECISION" => {
            if let Ok(val) = row.try_get::<f64, _>(idx) {
                Ok(Value::F64(val))
            } else if let Ok(val) = row.try_get::<f32, _>(idx) {
                Ok(Value::F64(val as f64))
            } else {
                Err(Error::row_decode_msg(format!(
                    "Failed to decode float type: {}",
                    type_name
                )))
            }
        }

        "DATE" => row
            .try_get::<time::Date, _>(idx)
            .map(|d| Value::DateTime(d.midnight()))
            .map_err(|e| Error::row_decode(e, "Failed to decode DATE")),

        "DATETIME" => decode_datetime(row, idx).map(Value::DateTime),

        "TIME" => row
            .try_get::<time::Time, _>(idx)
            .map(|t| Value::String(nautilus_core::IsoTime(t).to_string()))
            .map_err(|e| Error::row_decode(e, "Failed to decode TIME")),

        "TEXT" | "VARCHAR" | "CHAR" | "CLOB" | "NAME" => row
            .try_get::<String, _>(idx)
            .map(Value::String)
            .map_err(|e| Error::row_decode(e, "Failed to decode string")),

        "BLOB" | "BYTEA" => row
            .try_get::<Vec<u8>, _>(idx)
            .map(Value::Bytes)
            .map_err(|e| Error::row_decode(e, "Failed to decode bytes")),

        _ => decode_dynamic_value(row, idx, type_name),
    }
}

fn decode_dynamic_value(row: &SqliteRow, idx: usize, type_name: &str) -> Result<Value> {
    // SQLite + sqlx may report "NULL" type info for non-null values stored in
    // columns declared with custom affinities such as DECIMAL(...) or JSON.
    // Fall back to probing the runtime value instead of trusting the declared
    // type name here.
    if let Ok(val) = row.try_get::<i64, _>(idx) {
        Ok(Value::I64(val))
    } else if let Ok(val) = row.try_get::<f64, _>(idx) {
        Ok(Value::F64(val))
    } else if let Ok(val) = row.try_get::<String, _>(idx) {
        Ok(Value::String(val))
    } else if let Ok(val) = row.try_get::<Vec<u8>, _>(idx) {
        Ok(Value::Bytes(val))
    } else {
        Err(Error::row_decode_msg(format!(
            "Unsupported type '{}' at column {}",
            type_name, idx
        )))
    }
}

/// A `DATETIME` in any of the storage forms SQLite tools write: the ISO texts
/// and unix seconds sqlx reads as `PrimitiveDateTime`, text with an offset,
/// whose wall-clock time is kept, and a REAL Julian day.
fn decode_datetime(row: &SqliteRow, idx: usize) -> Result<time::PrimitiveDateTime> {
    let storage = sqlx::Row::try_get_raw(row, idx)
        .map_err(|e| Error::row_decode(e, "Failed to decode DATETIME"))?
        .type_info()
        .name()
        .to_string();
    if storage == "REAL" {
        let days = row
            .try_get_unchecked::<f64, _>(idx)
            .map_err(|e| Error::row_decode(e, "Failed to decode DATETIME"))?;
        return julian_day(days).ok_or_else(|| {
            Error::row_decode_msg(format!("Failed to decode DATETIME: Julian day {days}"))
        });
    }
    match row.try_get::<time::PrimitiveDateTime, _>(idx) {
        Ok(value) => Ok(value),
        Err(first) => row
            .try_get::<time::OffsetDateTime, _>(idx)
            .map(|value| time::PrimitiveDateTime::new(value.date(), value.time()))
            .map_err(|_| Error::row_decode(first, "Failed to decode DATETIME")),
    }
}

/// A Julian day number as a UTC date and time, to the nanosecond.
fn julian_day(days: f64) -> Option<time::PrimitiveDateTime> {
    const UNIX_EPOCH_JULIAN_DAY: f64 = 2_440_587.5;
    let timestamp = (days - UNIX_EPOCH_JULIAN_DAY) * 86_400.0;
    if !timestamp.is_finite() {
        return None;
    }
    let seconds = timestamp.floor();
    let nanos = ((timestamp - seconds) * 1e9) as i64;
    let value = time::OffsetDateTime::from_unix_timestamp_nanos(
        i128::from(seconds as i64) * 1_000_000_000 + i128::from(nanos),
    )
    .ok()?;
    Some(time::PrimitiveDateTime::new(value.date(), value.time()))
}
