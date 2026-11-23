//! The JSON every handler answers with.
//!
//! A result is serialized once, by `sonic-rs`, into the bytes the transport
//! writes: the [`ResultJson`] it becomes is never parsed or copied again on
//! the way out.

use nautilus_connector::Row;
use nautilus_core::PlainValueRef;
use nautilus_protocol::{ProtocolError, ResultJson};
use serde::Serialize;

/// Most bytes [`write_rows`] reserves ahead; a larger result grows as usual.
const MAX_RESERVED_BYTES: usize = 16 * 1024 * 1024;

/// Serializes a [`Row`] as a JSON object keyed by column name, borrowing the
/// names and values.
struct RowRef<'a>(&'a Row);

impl Serialize for RowRef<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (name, value) in self.0.iter() {
            map.serialize_entry(name, &PlainValueRef(value))?;
        }
        map.end()
    }
}

#[derive(Serialize)]
struct CountResult<T> {
    count: T,
}

fn write_json<T: Serialize + ?Sized>(out: &mut Vec<u8>, value: &T) -> Result<(), ProtocolError> {
    sonic_rs::to_writer(out, value)
        .map_err(|e| ProtocolError::Internal(format!("Failed to serialize the result: {e}")))
}

/// Write `rows` as a JSON array of objects.
///
/// The buffer is sized from the first row, with an eighth to spare, so a large
/// result is not regrown on the way; the reservation is capped because the
/// first row need not be typical.
fn write_rows(out: &mut Vec<u8>, rows: &[Row]) -> Result<(), ProtocolError> {
    out.push(b'[');
    let mut rows = rows.iter();
    if let Some(first) = rows.next() {
        let start = out.len();
        write_json(out, &RowRef(first))?;
        let rest = (out.len() - start + 1).saturating_mul(rows.len());
        out.reserve(rest.saturating_add(rest / 8).min(MAX_RESERVED_BYTES) + 2);
        for row in rows {
            out.push(b',');
            write_json(out, &RowRef(row))?;
        }
    }
    out.push(b']');
    Ok(())
}

/// Serialize a handler's result.
pub(crate) fn result_json<T: Serialize + ?Sized>(value: &T) -> Result<ResultJson, ProtocolError> {
    let mut out = Vec::with_capacity(128);
    write_json(&mut out, value)?;
    Ok(ResultJson::from_serialized(out))
}

/// `{"data":[…]}`: the rows a read answers with.
pub fn data_result(rows: &[Row]) -> Result<ResultJson, ProtocolError> {
    let mut out = Vec::with_capacity(256);
    out.extend_from_slice(b"{\"data\":");
    write_rows(&mut out, rows)?;
    out.push(b'}');
    Ok(ResultJson::from_serialized(out))
}

/// `{"count":N,"data":[…]}`: the rows a write returned, and how many.
pub(crate) fn mutation_result(rows: &[Row]) -> Result<ResultJson, ProtocolError> {
    let mut out = Vec::with_capacity(256);
    out.extend_from_slice(b"{\"count\":");
    write_json(&mut out, &rows.len())?;
    out.extend_from_slice(b",\"data\":");
    write_rows(&mut out, rows)?;
    out.push(b'}');
    Ok(ResultJson::from_serialized(out))
}

/// `{"count":N}`: what a method that answers with a count alone returns.
pub(crate) fn count_result<T: Serialize>(count: T) -> Result<ResultJson, ProtocolError> {
    result_json(&CountResult { count })
}

#[cfg(test)]
mod tests {
    use nautilus_core::Value;

    use super::*;

    fn row(id: i64, name: &str) -> Row {
        Row::new(vec![
            ("users__id".to_string(), Value::I64(id)),
            ("users__name".to_string(), Value::String(name.to_string())),
        ])
    }

    fn text(result: ResultJson) -> String {
        String::from_utf8(result.as_bytes().to_vec()).unwrap()
    }

    #[test]
    fn rows_of_any_size_after_the_first_are_written_whole() {
        let rows = vec![
            row(1, "a"),
            row(2, &"long ".repeat(400)),
            row(3, ""),
            row(4, "\"quoted\"\n"),
        ];
        let expected = serde_json::json!({
            "data": rows
                .iter()
                .map(|row| {
                    row.iter()
                        .map(|(name, value)| (name.to_string(), value.to_json_plain()))
                        .collect::<serde_json::Map<_, _>>()
                })
                .collect::<Vec<_>>()
        });

        let written = text(data_result(&rows).unwrap());

        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&written).unwrap(),
            expected
        );
        assert_eq!(written, serde_json::to_string(&expected).unwrap());
    }

    #[test]
    fn each_result_shape_is_one_json_object() {
        assert_eq!(text(data_result(&[]).unwrap()), r#"{"data":[]}"#);
        assert_eq!(
            text(mutation_result(&[row(7, "x")]).unwrap()),
            r#"{"count":1,"data":[{"users__id":7,"users__name":"x"}]}"#
        );
        assert_eq!(
            text(mutation_result(&[]).unwrap()),
            r#"{"count":0,"data":[]}"#
        );
        assert_eq!(text(count_result(42_i64).unwrap()), r#"{"count":42}"#);
        assert_eq!(
            text(result_json(&serde_json::json!({"valid": true})).unwrap()),
            r#"{"valid":true}"#
        );
    }

    #[test]
    fn a_large_first_row_does_not_reserve_past_the_cap() {
        let rows: Vec<Row> = std::iter::once(row(0, &"x".repeat(1024 * 1024)))
            .chain((1..64).map(|id| row(id, "y")))
            .collect();
        let mut out = Vec::new();

        write_rows(&mut out, &rows).unwrap();

        assert!(
            out.capacity() <= 2 * MAX_RESERVED_BYTES,
            "{}",
            out.capacity()
        );
        let parsed: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(parsed.as_array().unwrap().len(), 64);
    }
}
