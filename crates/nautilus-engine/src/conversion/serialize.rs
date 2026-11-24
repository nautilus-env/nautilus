//! The JSON every handler answers with.
//!
//! A result is serialized once, by `sonic-rs`, into the bytes the transport
//! writes: the [`ResultJson`] it becomes is never parsed or copied again on
//! the way out. Rows go out in the [`RowFormat`] of the request they answer:
//! objects keyed by column name for protocol version 1, a
//! [`RowSet`](nautilus_protocol::RowSet) from version 2.

use std::sync::Arc;

use nautilus_connector::Row;
use nautilus_core::{PlainValueRef, Value};
use nautilus_protocol::{IncludeColumn, ProtocolError, ResultJson, RowColumn, RowFormat};
use serde::Serialize;
use serde::ser::{Error as _, SerializeMap, SerializeSeq};
use serde_json::Value as JsonValue;

/// Most bytes [`write_each`] reserves ahead; a larger result grows as usual.
const MAX_RESERVED_BYTES: usize = 16 * 1024 * 1024;

/// How a result writes its rows: the format of the request's protocol version
/// and the relation includes whose children the rows carry.
#[derive(Debug, Clone, Copy)]
pub struct RowLayout<'a> {
    format: RowFormat,
    includes: &'a [IncludeColumn],
}

impl RowLayout<'static> {
    /// Rows without include columns, answering a request of
    /// `protocol_version`.
    pub const fn flat(protocol_version: u32) -> Self {
        Self::with_includes(protocol_version, &[])
    }
}

impl<'a> RowLayout<'a> {
    /// Rows that carry the include columns `includes`, answering a request of
    /// `protocol_version`.
    ///
    /// Every one of `includes` must be a column of the rows: a compact row set
    /// describes it in its header and writes its children as rows.
    pub const fn with_includes(protocol_version: u32, includes: &'a [IncludeColumn]) -> Self {
        Self {
            format: RowFormat::for_version(protocol_version),
            includes,
        }
    }
}

/// Serializes a [`Row`] as a JSON object keyed by column name, borrowing the
/// names and values.
struct RowRef<'a>(&'a Row);

impl Serialize for RowRef<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (name, value) in self.0.iter() {
            map.serialize_entry(name, &PlainValueRef(value))?;
        }
        map.end()
    }
}

/// The `columns` of a row set: those of its first row, each by name or, for
/// an include, by its layout.
struct Columns<'a> {
    first: &'a Row,
    includes: &'a [Option<&'a IncludeColumn>],
}

impl Serialize for Columns<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.includes.len()))?;
        for ((name, _), include) in self.first.iter().zip(self.includes) {
            match include {
                Some(include) => seq.serialize_element(*include)?,
                None => seq.serialize_element(name)?,
            }
        }
        seq.end()
    }
}

/// A row as an array of cells, in the order of the first row's columns.
struct CompactRow<'a> {
    row: &'a Row,
    first: &'a Row,
    includes: &'a [Option<&'a IncludeColumn>],
}

impl Serialize for CompactRow<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let columns = self.row.columns();
        let header = self.first.columns();
        let same_columns = columns.len() == header.len()
            && columns
                .iter()
                .zip(header)
                .all(|((name, _), (expected, _))| Arc::ptr_eq(name, expected) || name == expected);
        if !same_columns {
            return Err(S::Error::custom(
                "the rows of one result do not have the same columns",
            ));
        }

        let mut seq = serializer.serialize_seq(Some(columns.len()))?;
        for ((_, value), include) in columns.iter().zip(self.includes) {
            match include {
                Some(include) => seq.serialize_element(&IncludeCell { value, include })?,
                None => seq.serialize_element(&PlainValueRef(value))?,
            }
        }
        seq.end()
    }
}

/// The cell of an include column in a top-level row.
struct IncludeCell<'a> {
    value: &'a Value,
    include: &'a IncludeColumn,
}

impl Serialize for IncludeCell<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.value {
            Value::Null => serializer.serialize_unit(),
            Value::Json(children) => ChildCell {
                value: children,
                include: self.include,
            }
            .serialize(serializer),
            _ => Err(S::Error::custom(format!(
                "include column '{}' holds a value instead of child rows",
                self.include.name
            ))),
        }
    }
}

/// The children of one include, held as the objects version 1 writes: an
/// array of child rows for a to-many include, one child row or `null` for a
/// to-one include.
struct ChildCell<'a> {
    value: &'a JsonValue,
    include: &'a IncludeColumn,
}

impl Serialize for ChildCell<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let columns = &self.include.columns;
        match (self.value, self.include.many) {
            (JsonValue::Null, _) => serializer.serialize_unit(),
            (JsonValue::Array(children), true) => {
                let mut seq = serializer.serialize_seq(Some(children.len()))?;
                for child in children {
                    seq.serialize_element(&ChildRow {
                        value: child,
                        include: self.include,
                        columns,
                    })?;
                }
                seq.end()
            }
            (JsonValue::Object(_), false) => ChildRow {
                value: self.value,
                include: self.include,
                columns,
            }
            .serialize(serializer),
            _ => Err(S::Error::custom(format!(
                "include column '{}' does not hold its children as expected",
                self.include.name
            ))),
        }
    }
}

/// A child object written as an array in the order of its include's columns.
struct ChildRow<'a> {
    value: &'a JsonValue,
    include: &'a IncludeColumn,
    columns: &'a [RowColumn],
}

impl Serialize for ChildRow<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let JsonValue::Object(fields) = self.value else {
            return Err(S::Error::custom(format!(
                "a child row of include column '{}' is not an object",
                self.include.name
            )));
        };
        // The object holds its fields in the include's column order, so each
        // cell is the next entry; a lookup only covers an object that differs.
        let mut entries = fields.iter();
        let mut seq = serializer.serialize_seq(Some(self.columns.len()))?;
        for column in self.columns {
            let name = column.name();
            let cell = match entries.next() {
                Some((key, value)) if key == name => value,
                _ => fields.get(name).ok_or_else(|| {
                    S::Error::custom(format!(
                        "a child row of include column '{}' has no '{name}'",
                        self.include.name
                    ))
                })?,
            };
            match column {
                RowColumn::Value(_) => seq.serialize_element(cell)?,
                RowColumn::Include(include) => seq.serialize_element(&ChildCell {
                    value: cell,
                    include,
                })?,
            }
        }
        seq.end()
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

/// Write `items` as a JSON array, each with `write`.
///
/// The buffer is sized from the first item, with an eighth to spare, so a
/// large result is not regrown on the way; the reservation is capped because
/// the first item need not be typical.
fn write_each<T>(
    out: &mut Vec<u8>,
    items: &[T],
    mut write: impl FnMut(&mut Vec<u8>, &T) -> Result<(), ProtocolError>,
) -> Result<(), ProtocolError> {
    out.push(b'[');
    let mut items = items.iter();
    if let Some(first) = items.next() {
        let start = out.len();
        write(out, first)?;
        let rest = (out.len() - start + 1).saturating_mul(items.len());
        out.reserve(rest.saturating_add(rest / 8).min(MAX_RESERVED_BYTES) + 2);
        for item in items {
            out.push(b',');
            write(out, item)?;
        }
    }
    out.push(b']');
    Ok(())
}

/// Write the members of a result object that carry `rows`: `"data"` for
/// keyed rows, `"columns"` and `"rows"` for a compact row set.
fn write_rows(out: &mut Vec<u8>, rows: &[Row], layout: RowLayout<'_>) -> Result<(), ProtocolError> {
    if layout.format == RowFormat::Keyed {
        out.extend_from_slice(b"\"data\":");
        return write_each(out, rows, |out, row| write_json(out, &RowRef(row)));
    }

    let Some(first) = rows.first() else {
        out.extend_from_slice(b"\"columns\":[],\"rows\":[]");
        return Ok(());
    };
    let includes: Vec<Option<&IncludeColumn>> = first
        .iter()
        .map(|(name, _)| layout.includes.iter().find(|include| include.name == name))
        .collect();
    if let Some(missing) = layout
        .includes
        .iter()
        .find(|include| !first.iter().any(|(name, _)| name == include.name))
    {
        return Err(ProtocolError::Internal(format!(
            "the rows carry no include column '{}'",
            missing.name
        )));
    }

    out.extend_from_slice(b"\"columns\":");
    write_json(
        out,
        &Columns {
            first,
            includes: &includes,
        },
    )?;
    out.extend_from_slice(b",\"rows\":");
    write_each(out, rows, |out, row| {
        write_json(
            out,
            &CompactRow {
                row,
                first,
                includes: &includes,
            },
        )
    })
}

/// Serialize a handler's result.
pub(crate) fn result_json<T: Serialize + ?Sized>(value: &T) -> Result<ResultJson, ProtocolError> {
    let mut out = Vec::with_capacity(128);
    write_json(&mut out, value)?;
    Ok(ResultJson::from_serialized(out))
}

/// The rows a read answers with: `{"data":[…]}` in version 1,
/// `{"columns":[…],"rows":[…]}` from version 2.
pub fn data_result(rows: &[Row], layout: RowLayout<'_>) -> Result<ResultJson, ProtocolError> {
    let mut out = Vec::with_capacity(256);
    out.push(b'{');
    write_rows(&mut out, rows, layout)?;
    out.push(b'}');
    Ok(ResultJson::from_serialized(out))
}

/// The rows a write returned, after how many: `{"count":N,"data":[…]}` in
/// version 1, `{"count":N,"columns":[…],"rows":[…]}` from version 2.
pub(crate) fn mutation_result(
    rows: &[Row],
    layout: RowLayout<'_>,
) -> Result<ResultJson, ProtocolError> {
    let mut out = Vec::with_capacity(256);
    out.extend_from_slice(b"{\"count\":");
    write_json(&mut out, &rows.len())?;
    out.push(b',');
    write_rows(&mut out, rows, layout)?;
    out.push(b'}');
    Ok(ResultJson::from_serialized(out))
}

/// `{"count":N}`: what a method that answers with a count alone returns.
pub(crate) fn count_result<T: Serialize>(count: T) -> Result<ResultJson, ProtocolError> {
    result_json(&CountResult { count })
}

#[cfg(test)]
mod tests {
    use nautilus_protocol::{MIN_PROTOCOL_VERSION, PROTOCOL_VERSION, RowSet};
    use serde_json::json;

    use super::*;

    const KEYED: u32 = MIN_PROTOCOL_VERSION;
    const COMPACT: u32 = PROTOCOL_VERSION;

    fn row(id: i64, name: &str) -> Row {
        Row::new(vec![
            ("users__id".to_string(), Value::I64(id)),
            ("users__name".to_string(), Value::String(name.to_string())),
        ])
    }

    fn text(result: ResultJson) -> String {
        String::from_utf8(result.as_bytes().to_vec()).unwrap()
    }

    /// The `data` a version 1 result carries and the rows of the version 2
    /// result for the same rows, keyed back.
    fn keyed_both_ways(rows: &[Row], includes: &[IncludeColumn]) -> (JsonValue, JsonValue) {
        let keyed: JsonValue = serde_json::from_slice(
            data_result(rows, RowLayout::with_includes(KEYED, includes))
                .unwrap()
                .as_bytes(),
        )
        .unwrap();
        let compact: RowSet = serde_json::from_slice(
            data_result(rows, RowLayout::with_includes(COMPACT, includes))
                .unwrap()
                .as_bytes(),
        )
        .unwrap();
        (keyed["data"].clone(), json!(compact.into_keyed().unwrap()))
    }

    fn include(name: &str, many: bool, columns: Vec<RowColumn>) -> IncludeColumn {
        IncludeColumn {
            name: name.to_string(),
            many,
            columns,
        }
    }

    fn plain(names: &[&str]) -> Vec<RowColumn> {
        names
            .iter()
            .map(|name| RowColumn::Value((*name).to_string()))
            .collect()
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

        let written = text(data_result(&rows, RowLayout::flat(KEYED)).unwrap());

        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&written).unwrap(),
            expected
        );
        assert_eq!(written, serde_json::to_string(&expected).unwrap());
        let (keyed, compact) = keyed_both_ways(&rows, &[]);
        assert_eq!(compact, keyed);
    }

    #[test]
    fn each_result_shape_is_one_json_object() {
        assert_eq!(
            text(data_result(&[], RowLayout::flat(KEYED)).unwrap()),
            r#"{"data":[]}"#
        );
        assert_eq!(
            text(mutation_result(&[row(7, "x")], RowLayout::flat(KEYED)).unwrap()),
            r#"{"count":1,"data":[{"users__id":7,"users__name":"x"}]}"#
        );
        assert_eq!(
            text(mutation_result(&[], RowLayout::flat(KEYED)).unwrap()),
            r#"{"count":0,"data":[]}"#
        );
        assert_eq!(text(count_result(42_i64).unwrap()), r#"{"count":42}"#);
        assert_eq!(
            text(result_json(&serde_json::json!({"valid": true})).unwrap()),
            r#"{"valid":true}"#
        );
    }

    #[test]
    fn a_compact_result_names_its_columns_once() {
        assert_eq!(
            text(data_result(&[row(1, "a"), row(2, "b")], RowLayout::flat(COMPACT)).unwrap()),
            r#"{"columns":["users__id","users__name"],"rows":[[1,"a"],[2,"b"]]}"#
        );
        assert_eq!(
            text(data_result(&[], RowLayout::flat(COMPACT)).unwrap()),
            r#"{"columns":[],"rows":[]}"#
        );
        assert_eq!(
            text(mutation_result(&[row(7, "x")], RowLayout::flat(COMPACT)).unwrap()),
            r#"{"count":1,"columns":["users__id","users__name"],"rows":[[7,"x"]]}"#
        );
        assert_eq!(
            text(mutation_result(&[], RowLayout::flat(COMPACT)).unwrap()),
            r#"{"count":0,"columns":[],"rows":[]}"#
        );
    }

    #[test]
    fn a_compact_result_writes_include_children_as_rows_of_their_own() {
        let author = |id: i64, name: Option<&str>, posts: JsonValue| {
            Value::Json(json!({ "id": id, "name": name, "posts_json": posts }))
        };
        let comment = |id: i64, author: Value| {
            Row::new(vec![
                ("comments__id".to_string(), Value::I64(id)),
                ("author_json".to_string(), author),
                (
                    "tags_json".to_string(),
                    Value::Json(json!([{ "label": "x" }, { "label": "y" }])),
                ),
            ])
        };
        let rows = vec![
            comment(
                1,
                author(
                    10,
                    Some("Alice"),
                    json!([{ "id": 5, "title": "One" }, { "id": 6, "title": "Two" }]),
                ),
            ),
            comment(2, Value::Null),
            comment(3, author(11, None, json!([]))),
        ];
        let includes = vec![
            include(
                "author_json",
                false,
                vec![
                    RowColumn::Value("id".to_string()),
                    RowColumn::Value("name".to_string()),
                    RowColumn::Include(include("posts_json", true, plain(&["id", "title"]))),
                ],
            ),
            include("tags_json", true, plain(&["label"])),
        ];

        assert_eq!(
            text(data_result(&rows, RowLayout::with_includes(COMPACT, &includes)).unwrap()),
            concat!(
                r#"{"columns":["comments__id","#,
                r#"{"name":"author_json","many":false,"columns":["id","name","#,
                r#"{"name":"posts_json","many":true,"columns":["id","title"]}]},"#,
                r#"{"name":"tags_json","many":true,"columns":["label"]}],"#,
                r#""rows":[[1,[10,"Alice",[[5,"One"],[6,"Two"]]],[["x"],["y"]]],"#,
                r#"[2,null,[["x"],["y"]]],"#,
                r#"[3,[11,null,[]],[["x"],["y"]]]]}"#,
            )
        );
        let (keyed, compact) = keyed_both_ways(&rows, &includes);
        assert_eq!(
            serde_json::to_string(&compact).unwrap(),
            serde_json::to_string(&keyed).unwrap()
        );
    }

    #[test]
    fn a_child_row_follows_its_columns_whatever_order_its_object_holds() {
        let mut parent = row(1, "a");
        parent.push_column(
            "posts_json",
            Value::Json(json!([
                { "id": 1, "title": "In order" },
                { "title": "Reversed", "id": 2 },
                { "extra": true, "id": 3, "title": "With an extra field" }
            ])),
        );
        let includes = vec![include("posts_json", true, plain(&["id", "title"]))];

        assert_eq!(
            text(data_result(&[parent], RowLayout::with_includes(COMPACT, &includes)).unwrap()),
            concat!(
                r#"{"columns":["users__id","users__name","#,
                r#"{"name":"posts_json","many":true,"columns":["id","title"]}],"#,
                r#""rows":[[1,"a",[[1,"In order"],[2,"Reversed"],[3,"With an extra field"]]]]}"#,
            )
        );
    }

    #[test]
    fn a_compact_result_refuses_rows_it_cannot_describe() {
        let mut longer = row(2, "b");
        longer.push_column("users__extra", Value::Bool(true));
        assert_eq!(
            data_result(&[row(1, "a"), longer], RowLayout::flat(COMPACT))
                .unwrap_err()
                .to_string(),
            "Internal engine error: Failed to serialize the result: \
             the rows of one result do not have the same columns"
        );

        let renamed = Row::new(vec![
            ("users__id".to_string(), Value::I64(2)),
            ("users__email".to_string(), Value::Null),
        ]);
        assert!(data_result(&[row(1, "a"), renamed], RowLayout::flat(COMPACT)).is_err());

        let includes = vec![include("posts_json", true, plain(&["id", "title"]))];
        let error = data_result(&[row(1, "a")], RowLayout::with_includes(COMPACT, &includes))
            .unwrap_err()
            .to_string();
        assert_eq!(
            error,
            "Internal engine error: the rows carry no include column 'posts_json'"
        );

        let mut short_child = row(1, "a");
        short_child.push_column("posts_json", Value::Json(json!([{ "id": 1 }])));
        let error = data_result(&[short_child], RowLayout::with_includes(COMPACT, &includes))
            .unwrap_err()
            .to_string();
        assert!(
            error.ends_with("a child row of include column 'posts_json' has no 'title'"),
            "{error}"
        );

        let mut scalar = row(1, "a");
        scalar.push_column("posts_json", Value::I64(3));
        assert!(data_result(&[scalar], RowLayout::with_includes(COMPACT, &includes)).is_err());
    }

    #[test]
    fn a_large_first_row_does_not_reserve_past_the_cap() {
        let rows: Vec<Row> = std::iter::once(row(0, &"x".repeat(1024 * 1024)))
            .chain((1..64).map(|id| row(id, "y")))
            .collect();
        let mut out = Vec::new();

        write_each(&mut out, &rows, |out, row| write_json(out, &RowRef(row))).unwrap();

        assert!(
            out.capacity() <= 2 * MAX_RESERVED_BYTES,
            "{}",
            out.capacity()
        );
        let parsed: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(parsed.as_array().unwrap().len(), 64);
    }
}
