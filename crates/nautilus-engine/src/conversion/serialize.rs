//! The JSON every handler answers with.
//!
//! A result is serialized once, by `sonic-rs`, into the bytes the transport
//! writes: the [`ResultJson`] it becomes is never parsed or copied again on
//! the way out. Rows go out in the [`RowFormat`] of the request they answer:
//! objects keyed by column name for protocol version 1, a
//! [`RowSet`](nautilus_protocol::RowSet) from version 2. The children of a
//! relation include are written from their own rows, in the same format.

use std::sync::Arc;

use nautilus_connector::Row;
use nautilus_core::PlainValueRef;
use nautilus_protocol::{ProtocolError, ResultJson, RowFormat};
use serde::Serialize;
use serde::ser::{Error as _, SerializeMap, SerializeSeq, SerializeStruct};

use super::hydrated::{HydratedRows, IncludeChildren};

/// Most bytes [`write_each`] reserves ahead; a larger result grows as usual.
const MAX_RESERVED_BYTES: usize = 16 * 1024 * 1024;

/// The rows a result writes, with the children of their includes.
#[derive(Debug, Clone, Copy)]
pub struct ResultRows<'a> {
    rows: &'a [Row],
    /// Where `rows` start among the rows `includes` hold children for.
    offset: usize,
    includes: &'a [IncludeChildren],
}

impl<'a> ResultRows<'a> {
    /// These rows in results of at most `size` rows each, each with its own
    /// rows' children.
    pub(crate) fn chunks(self, size: usize) -> impl Iterator<Item = ResultRows<'a>> {
        self.rows
            .chunks(size)
            .enumerate()
            .map(move |(n, rows)| ResultRows {
                rows,
                offset: self.offset + n * size,
                includes: self.includes,
            })
    }
}

impl<'a> From<&'a [Row]> for ResultRows<'a> {
    fn from(rows: &'a [Row]) -> Self {
        Self {
            rows,
            offset: 0,
            includes: &[],
        }
    }
}

impl<'a, const N: usize> From<&'a [Row; N]> for ResultRows<'a> {
    fn from(rows: &'a [Row; N]) -> Self {
        Self::from(rows.as_slice())
    }
}

impl<'a> From<&'a Vec<Row>> for ResultRows<'a> {
    fn from(rows: &'a Vec<Row>) -> Self {
        Self::from(rows.as_slice())
    }
}

impl<'a> From<&'a HydratedRows> for ResultRows<'a> {
    fn from(rows: &'a HydratedRows) -> Self {
        Self {
            rows: rows.rows(),
            offset: 0,
            includes: rows.includes(),
        }
    }
}

/// A row as an object keyed by column name, its includes after its columns.
struct KeyedRow<'a> {
    row: &'a Row,
    index: usize,
    includes: &'a [IncludeChildren],
}

impl Serialize for KeyedRow<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.row.len() + self.includes.len()))?;
        for (name, value) in self.row.iter() {
            map.serialize_entry(name, &PlainValueRef(value))?;
        }
        for include in self.includes {
            map.serialize_entry(
                include.column(),
                &Children {
                    include,
                    parent: self.index,
                    format: RowFormat::Keyed,
                },
            )?;
        }
        map.end()
    }
}

/// The `columns` of a row set: those of its first row by name, then its
/// includes by their layout.
struct Columns<'a> {
    first: &'a Row,
    includes: &'a [IncludeChildren],
}

impl Serialize for Columns<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.first.len() + self.includes.len()))?;
        for (name, _) in self.first.iter() {
            seq.serialize_element(name)?;
        }
        for include in self.includes {
            seq.serialize_element(&IncludeLayout(include))?;
        }
        seq.end()
    }
}

/// An include column as a row set describes it: the
/// [`IncludeColumn`](nautilus_protocol::IncludeColumn) of its children.
struct IncludeLayout<'a>(&'a IncludeChildren);

impl Serialize for IncludeLayout<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut layout = serializer.serialize_struct("IncludeColumn", 3)?;
        layout.serialize_field("name", self.0.column())?;
        layout.serialize_field("many", &self.0.many())?;
        layout.serialize_field("columns", &ChildColumns(self.0))?;
        layout.end()
    }
}

struct ChildColumns<'a>(&'a IncludeChildren);

impl Serialize for ChildColumns<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let fields = self.0.fields();
        let nested = self.0.children().includes();
        let mut seq = serializer.serialize_seq(Some(fields.len() + nested.len()))?;
        for field in fields {
            seq.serialize_element(field.name())?;
        }
        for include in nested {
            seq.serialize_element(&IncludeLayout(include))?;
        }
        seq.end()
    }
}

/// A row as an array of cells, in the order of the first row's columns.
struct CompactRow<'a> {
    row: &'a Row,
    index: usize,
    first: &'a Row,
    includes: &'a [IncludeChildren],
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

        let mut seq = serializer.serialize_seq(Some(columns.len() + self.includes.len()))?;
        for (_, value) in columns {
            seq.serialize_element(&PlainValueRef(value))?;
        }
        for include in self.includes {
            seq.serialize_element(&Children {
                include,
                parent: self.index,
                format: RowFormat::Compact,
            })?;
        }
        seq.end()
    }
}

/// The children one include holds for row `parent`: an array of child rows
/// for a to-many include, one child row or `null` for a to-one include.
struct Children<'a> {
    include: &'a IncludeChildren,
    parent: usize,
    format: RowFormat,
}

impl Serialize for Children<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let members = self.include.children_of(self.parent);
        let child = |index: usize| ChildRow {
            include: self.include,
            index,
            format: self.format,
        };
        if self.include.many() {
            let mut seq = serializer.serialize_seq(Some(members.len()))?;
            for &index in members {
                seq.serialize_element(&child(index))?;
            }
            seq.end()
        } else {
            match members.first() {
                Some(&index) => child(index).serialize(serializer),
                None => serializer.serialize_unit(),
            }
        }
    }
}

/// Child row `index` of an include: its fields, then its own includes. Keyed
/// by field name in version 1, an array in the include's column order from
/// version 2.
struct ChildRow<'a> {
    include: &'a IncludeChildren,
    index: usize,
    format: RowFormat,
}

impl Serialize for ChildRow<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let children = self.include.children();
        let row = &children.rows()[self.index];
        let fields = self.include.fields();
        let nested = children.includes();
        let len = Some(fields.len() + nested.len());
        let children_of = |include| Children {
            include,
            parent: self.index,
            format: self.format,
        };

        if self.format == RowFormat::Keyed {
            let mut map = serializer.serialize_map(len)?;
            for field in fields {
                if let Some(value) = field.value_in(row) {
                    map.serialize_entry(field.name(), &PlainValueRef(value))?;
                }
            }
            for include in nested {
                map.serialize_entry(include.column(), &children_of(include))?;
            }
            return map.end();
        }

        let mut seq = serializer.serialize_seq(len)?;
        for field in fields {
            let value = field.value_in(row).ok_or_else(|| {
                S::Error::custom(format!(
                    "a child row of include column '{}' has no '{}'",
                    self.include.column(),
                    field.name()
                ))
            })?;
            seq.serialize_element(&PlainValueRef(value))?;
        }
        for include in nested {
            seq.serialize_element(&children_of(include))?;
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

/// Write `items` as a JSON array, each with `write`, which gets the item's
/// position in `items` too.
///
/// The buffer is sized from the first item, with an eighth to spare, so a
/// large result is not regrown on the way; the reservation is capped because
/// the first item need not be typical.
fn write_each<T>(
    out: &mut Vec<u8>,
    items: &[T],
    mut write: impl FnMut(&mut Vec<u8>, usize, &T) -> Result<(), ProtocolError>,
) -> Result<(), ProtocolError> {
    out.push(b'[');
    let mut items = items.iter().enumerate();
    if let Some((index, first)) = items.next() {
        let start = out.len();
        write(out, index, first)?;
        let rest = (out.len() - start + 1).saturating_mul(items.len());
        out.reserve(rest.saturating_add(rest / 8).min(MAX_RESERVED_BYTES) + 2);
        for (index, item) in items {
            out.push(b',');
            write(out, index, item)?;
        }
    }
    out.push(b']');
    Ok(())
}

/// Write the members of a result object that carry `rows`: `"data"` for
/// keyed rows, `"columns"` and `"rows"` for a compact row set.
fn write_rows(
    out: &mut Vec<u8>,
    rows: ResultRows<'_>,
    format: RowFormat,
) -> Result<(), ProtocolError> {
    let ResultRows {
        rows,
        offset,
        includes,
    } = rows;
    if format == RowFormat::Keyed {
        out.extend_from_slice(b"\"data\":");
        return write_each(out, rows, |out, index, row| {
            write_json(
                out,
                &KeyedRow {
                    row,
                    index: offset + index,
                    includes,
                },
            )
        });
    }

    let Some(first) = rows.first() else {
        out.extend_from_slice(b"\"columns\":[],\"rows\":[]");
        return Ok(());
    };
    out.extend_from_slice(b"\"columns\":");
    write_json(out, &Columns { first, includes })?;
    out.extend_from_slice(b",\"rows\":");
    write_each(out, rows, |out, index, row| {
        write_json(
            out,
            &CompactRow {
                row,
                index: offset + index,
                first,
                includes,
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
pub fn data_result<'a>(
    rows: impl Into<ResultRows<'a>>,
    format: RowFormat,
) -> Result<ResultJson, ProtocolError> {
    let mut out = Vec::with_capacity(256);
    out.push(b'{');
    write_rows(&mut out, rows.into(), format)?;
    out.push(b'}');
    Ok(ResultJson::from_serialized(out))
}

/// The rows a write returned, after how many: `{"count":N,"data":[…]}` in
/// version 1, `{"count":N,"columns":[…],"rows":[…]}` from version 2.
pub(crate) fn mutation_result<'a>(
    rows: impl Into<ResultRows<'a>>,
    format: RowFormat,
) -> Result<ResultJson, ProtocolError> {
    let rows = rows.into();
    let mut out = Vec::with_capacity(256);
    out.extend_from_slice(b"{\"count\":");
    write_json(&mut out, &rows.rows.len())?;
    out.push(b',');
    write_rows(&mut out, rows, format)?;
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
    use nautilus_protocol::RowSet;
    use serde_json::{Value as JsonValue, json};

    use super::*;
    use crate::conversion::hydrated::{ChildField, GroupKey};

    const KEYED: RowFormat = RowFormat::Keyed;
    const COMPACT: RowFormat = RowFormat::Compact;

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
    fn keyed_both_ways<'a>(rows: impl Into<ResultRows<'a>>) -> (JsonValue, JsonValue) {
        let rows = rows.into();
        let keyed: JsonValue =
            serde_json::from_slice(data_result(rows, KEYED).unwrap().as_bytes()).unwrap();
        let compact: RowSet =
            serde_json::from_slice(data_result(rows, COMPACT).unwrap().as_bytes()).unwrap();
        (keyed["data"].clone(), json!(compact.into_keyed().unwrap()))
    }

    fn keyed_rows(rows: Vec<(&str, Value)>) -> Row {
        Row::new(
            rows.into_iter()
                .map(|(name, value)| (name.to_string(), value))
                .collect(),
        )
    }

    /// Comments with their author (to-one, with the author's posts) and the
    /// tags all three share.
    fn comments_with_author_and_tags() -> HydratedRows {
        let posts = HydratedRows::flat(vec![
            keyed_rows(vec![
                ("posts__id", Value::I64(5)),
                ("posts__title", Value::String("One".to_string())),
                ("posts__author_id", Value::I64(10)),
            ]),
            keyed_rows(vec![
                ("posts__id", Value::I64(6)),
                ("posts__title", Value::String("Two".to_string())),
                ("posts__author_id", Value::I64(10)),
            ]),
        ]);
        let authors = HydratedRows::new(
            vec![
                keyed_rows(vec![
                    ("authors__id", Value::I64(10)),
                    ("authors__name", Value::String("Alice".to_string())),
                ]),
                keyed_rows(vec![
                    ("authors__id", Value::I64(11)),
                    ("authors__name", Value::Null),
                ]),
            ],
            vec![IncludeChildren::grouped(
                "posts_json",
                true,
                vec![
                    ChildField::new("posts__id", "id"),
                    ChildField::new("posts__title", "title"),
                ],
                posts,
                "posts__author_id",
                &[Some(GroupKey::Int(10)), Some(GroupKey::Int(11))],
            )],
        );
        let tags = HydratedRows::flat(vec![
            keyed_rows(vec![
                ("tags__label", Value::String("x".to_string())),
                ("tags__set_id", Value::I64(7)),
            ]),
            keyed_rows(vec![
                ("tags__label", Value::String("y".to_string())),
                ("tags__set_id", Value::I64(7)),
            ]),
        ]);
        let comment = |id: i64| keyed_rows(vec![("comments__id", Value::I64(id))]);

        HydratedRows::new(
            vec![comment(1), comment(2), comment(3)],
            vec![
                IncludeChildren::grouped(
                    "author_json",
                    false,
                    vec![
                        ChildField::new("authors__id", "id"),
                        ChildField::new("authors__name", "name"),
                    ],
                    authors,
                    "authors__id",
                    &[Some(GroupKey::Int(10)), None, Some(GroupKey::Int(11))],
                ),
                IncludeChildren::grouped(
                    "tags_json",
                    true,
                    vec![ChildField::new("tags__label", "label")],
                    tags,
                    "tags__set_id",
                    &vec![Some(GroupKey::Int(7)); 3],
                ),
            ],
        )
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

        let written = text(data_result(&rows, KEYED).unwrap());

        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&written).unwrap(),
            expected
        );
        assert_eq!(written, serde_json::to_string(&expected).unwrap());
        let (keyed, compact) = keyed_both_ways(&rows);
        assert_eq!(compact, keyed);
    }

    #[test]
    fn each_result_shape_is_one_json_object() {
        assert_eq!(text(data_result(&[], KEYED).unwrap()), r#"{"data":[]}"#);
        assert_eq!(
            text(mutation_result(&[row(7, "x")], KEYED).unwrap()),
            r#"{"count":1,"data":[{"users__id":7,"users__name":"x"}]}"#
        );
        assert_eq!(
            text(mutation_result(&[], KEYED).unwrap()),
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
            text(data_result(&[row(1, "a"), row(2, "b")], COMPACT).unwrap()),
            r#"{"columns":["users__id","users__name"],"rows":[[1,"a"],[2,"b"]]}"#
        );
        assert_eq!(
            text(data_result(&[], COMPACT).unwrap()),
            r#"{"columns":[],"rows":[]}"#
        );
        assert_eq!(
            text(mutation_result(&[row(7, "x")], COMPACT).unwrap()),
            r#"{"count":1,"columns":["users__id","users__name"],"rows":[[7,"x"]]}"#
        );
        assert_eq!(
            text(mutation_result(&[], COMPACT).unwrap()),
            r#"{"count":0,"columns":[],"rows":[]}"#
        );
    }

    #[test]
    fn include_children_are_written_from_their_rows_in_both_formats() {
        let rows = comments_with_author_and_tags();

        assert_eq!(
            text(data_result(&rows, KEYED).unwrap()),
            concat!(
                r#"{"data":[{"comments__id":1,"#,
                r#""author_json":{"id":10,"name":"Alice","#,
                r#""posts_json":[{"id":5,"title":"One"},{"id":6,"title":"Two"}]},"#,
                r#""tags_json":[{"label":"x"},{"label":"y"}]},"#,
                r#"{"comments__id":2,"author_json":null,"#,
                r#""tags_json":[{"label":"x"},{"label":"y"}]},"#,
                r#"{"comments__id":3,"author_json":{"id":11,"name":null,"posts_json":[]},"#,
                r#""tags_json":[{"label":"x"},{"label":"y"}]}]}"#,
            )
        );
        assert_eq!(
            text(data_result(&rows, COMPACT).unwrap()),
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
        let (keyed, compact) = keyed_both_ways(&rows);
        assert_eq!(
            serde_json::to_string(&compact).unwrap(),
            serde_json::to_string(&keyed).unwrap()
        );
    }

    #[test]
    fn keyed_children_are_the_json_an_embedded_caller_reads() {
        let direct = text(data_result(&comments_with_author_and_tags(), KEYED).unwrap());
        let embedded = comments_with_author_and_tags().into_rows();

        assert_eq!(direct, text(data_result(&embedded, KEYED).unwrap()));
    }

    #[test]
    fn each_chunk_writes_the_children_of_its_own_rows() {
        let rows = comments_with_author_and_tags();
        let chunks: Vec<String> = ResultRows::from(&rows)
            .chunks(2)
            .map(|chunk| text(data_result(chunk, COMPACT).unwrap()))
            .collect();

        assert_eq!(chunks.len(), 2);
        assert!(
            chunks[0].contains(r#""rows":[[1,[10,"Alice","#),
            "{}",
            chunks[0]
        );
        assert!(
            chunks[1].ends_with(r#""rows":[[3,[11,null,[]],[["x"],["y"]]]]}"#),
            "{}",
            chunks[1]
        );
    }

    #[test]
    fn an_include_without_children_still_describes_its_columns() {
        let nested = IncludeChildren::new(
            "comments_json",
            true,
            vec![ChildField::new("comments__id", "id")],
            HydratedRows::default(),
        );
        let mut posts = IncludeChildren::new(
            "posts_json",
            true,
            vec![ChildField::new("posts__id", "id")],
            HydratedRows::new(Vec::new(), vec![nested]),
        );
        posts.push_row(None);
        let rows = HydratedRows::new(vec![row(1, "a")], vec![posts]);

        assert_eq!(
            text(data_result(&rows, COMPACT).unwrap()),
            concat!(
                r#"{"columns":["users__id","users__name","#,
                r#"{"name":"posts_json","many":true,"columns":["id","#,
                r#"{"name":"comments_json","many":true,"columns":["id"]}]}],"#,
                r#""rows":[[1,"a",[]]]}"#,
            )
        );
        assert_eq!(
            text(data_result(&rows, KEYED).unwrap()),
            r#"{"data":[{"users__id":1,"users__name":"a","posts_json":[]}]}"#
        );
    }

    #[test]
    fn a_compact_result_refuses_rows_it_cannot_describe() {
        let mut longer = row(2, "b");
        longer.push_column("users__extra", Value::Bool(true));
        assert_eq!(
            data_result(&[row(1, "a"), longer], COMPACT)
                .unwrap_err()
                .to_string(),
            "Internal engine error: Failed to serialize the result: \
             the rows of one result do not have the same columns"
        );

        let renamed = Row::new(vec![
            ("users__id".to_string(), Value::I64(2)),
            ("users__email".to_string(), Value::Null),
        ]);
        assert!(data_result(&[row(1, "a"), renamed], COMPACT).is_err());

        let short_child = HydratedRows::flat(vec![keyed_rows(vec![
            ("posts__id", Value::I64(1)),
            ("posts__author_id", Value::I64(1)),
        ])]);
        let rows = HydratedRows::new(
            vec![row(1, "a")],
            vec![IncludeChildren::grouped(
                "posts_json",
                true,
                vec![
                    ChildField::new("posts__id", "id"),
                    ChildField::new("posts__title", "title"),
                ],
                short_child,
                "posts__author_id",
                &[Some(GroupKey::Int(1))],
            )],
        );
        let error = data_result(&rows, COMPACT).unwrap_err().to_string();
        assert!(
            error.ends_with("a child row of include column 'posts_json' has no 'title'"),
            "{error}"
        );
        assert_eq!(
            text(data_result(&rows, KEYED).unwrap()),
            r#"{"data":[{"users__id":1,"users__name":"a","posts_json":[{"id":1}]}]}"#
        );
    }

    #[test]
    fn a_large_first_row_does_not_reserve_past_the_cap() {
        let rows: Vec<Row> = std::iter::once(row(0, &"x".repeat(1024 * 1024)))
            .chain((1..64).map(|id| row(id, "y")))
            .collect();
        let mut out = Vec::new();

        write_each(&mut out, &rows, |out, index, row| {
            write_json(
                out,
                &KeyedRow {
                    row,
                    index,
                    includes: &[],
                },
            )
        })
        .unwrap();

        assert!(
            out.capacity() <= 2 * MAX_RESERVED_BYTES,
            "{}",
            out.capacity()
        );
        let parsed: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(parsed.as_array().unwrap().len(), 64);
    }
}
