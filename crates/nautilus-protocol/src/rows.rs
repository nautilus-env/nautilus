//! How a result carries its rows.
//!
//! Protocol version 1 writes each row as an object keyed by column name, so
//! every key is repeated on every row. From version 2 a result names its
//! columns once and writes each row as an array in that order:
//!
//! ```json
//! {
//!   "columns": [
//!     "User__id",
//!     "User__email",
//!     { "name": "posts_json", "many": true, "columns": ["id", "title"] }
//!   ],
//!   "rows": [[1, "alice@example.com", [[1, "First"], [2, "Second"]]]]
//! }
//! ```
//!
//! A column is its name, or an object for a relation include. The cell of a
//! to-many include (`"many": true`) is an array of child rows; the cell of a
//! to-one include is one child row or `null`. A child row follows the
//! include's own `columns`, which may hold includes in turn.
//!
//! A mutation that returns rows puts `"count"` in front of `"columns"`. A
//! result with no rows has no columns either, and each `partial` chunk of a
//! streamed `findMany` is a row set of its own. [`RowSet::into_keyed`] turns a
//! row set back into exactly the objects version 1 writes.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::{ProtocolError, Result};

/// The first protocol version whose results carry a [`RowSet`].
const COMPACT_ROWS_VERSION: u32 = 2;

/// How a result writes its rows, set by the `protocolVersion` of the request
/// it answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowFormat {
    /// Version 1: `"data"`, an array with one object per row, keyed by column
    /// name.
    Keyed,
    /// Version 2 on: a [`RowSet`].
    Compact,
}

impl RowFormat {
    /// The format of the rows that answer a request of `protocol_version`.
    pub const fn for_version(protocol_version: u32) -> Self {
        if protocol_version >= COMPACT_ROWS_VERSION {
            Self::Compact
        } else {
            Self::Keyed
        }
    }
}

/// One column of a [`RowSet`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RowColumn {
    /// A column whose cells hold values.
    Value(String),
    /// A relation include, whose cells hold child rows.
    Include(IncludeColumn),
}

impl RowColumn {
    /// The column's name: the key version 1 gives its value.
    pub fn name(&self) -> &str {
        match self {
            Self::Value(name) => name,
            Self::Include(include) => &include.name,
        }
    }
}

/// The column of a relation include and the layout of its child rows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IncludeColumn {
    /// The include key followed by `_json`, as version 1 names it.
    pub name: String,
    /// Whether the relation is to-many: the cell is then an array of child
    /// rows instead of one child row or `null`.
    pub many: bool,
    /// The columns of each child row.
    pub columns: Vec<RowColumn>,
}

/// The rows of a version 2 result: the columns once, then one array of cells
/// per row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RowSet {
    pub columns: Vec<RowColumn>,
    pub rows: Vec<Vec<Value>>,
}

impl RowSet {
    /// The rows as version 1 writes them: one object per row, keyed by column
    /// name, with each include's children as objects too.
    pub fn into_keyed(self) -> Result<Vec<Value>> {
        self.rows
            .into_iter()
            .map(|cells| keyed_row(&self.columns, cells))
            .collect()
    }
}

fn keyed_row(columns: &[RowColumn], cells: Vec<Value>) -> Result<Value> {
    if cells.len() != columns.len() {
        return Err(ProtocolError::Serialization(format!(
            "a row has {} cells for {} columns",
            cells.len(),
            columns.len()
        )));
    }
    let mut object = Map::with_capacity(columns.len());
    for (column, cell) in columns.iter().zip(cells) {
        let value = match column {
            RowColumn::Value(_) => cell,
            RowColumn::Include(include) => keyed_include(include, cell)?,
        };
        object.insert(column.name().to_owned(), value);
    }
    Ok(Value::Object(object))
}

fn keyed_include(include: &IncludeColumn, cell: Value) -> Result<Value> {
    match cell {
        Value::Null => Ok(Value::Null),
        Value::Array(cells) if !include.many => keyed_row(&include.columns, cells),
        Value::Array(rows) => rows
            .into_iter()
            .map(|row| match row {
                Value::Array(cells) => keyed_row(&include.columns, cells),
                other => Err(not_a_child_row(include, &other)),
            })
            .collect::<Result<Vec<_>>>()
            .map(Value::Array),
        other => Err(not_a_child_row(include, &other)),
    }
}

fn not_a_child_row(include: &IncludeColumn, value: &Value) -> ProtocolError {
    ProtocolError::Serialization(format!(
        "include column '{}' holds {value} instead of child rows",
        include.name
    ))
}
