//! Core query AST and type system for Nautilus ORM.

#![warn(missing_docs)]
#![forbid(unsafe_code)]
#![warn(unreachable_pub)]

/// Structured argument objects for the query API.
pub mod args;
/// Typed column references, markers, and selection traits.
pub mod column;
/// Cursor predicate builder for stable pagination.
pub mod cursor;
/// DELETE query AST and builder.
pub mod delete;
/// Error types and result alias.
pub mod error;
/// Expression AST for filters and WHERE clauses.
pub mod expr;
/// A function a SELECT reads its rows from in place of its table.
pub mod function_source;
/// Quoting rule for SQL identifiers.
pub mod ident;
/// INSERT query AST and builder.
pub mod insert;
/// Helpers for converting typed Rust query args into engine wire JSON.
pub mod protocol_json;
/// SELECT query AST and builder.
pub mod select;
/// Table names, optionally schema-qualified.
pub mod table;
/// UPDATE query AST and builder.
pub mod update;
/// Database value representation.
pub mod value;

pub use args::{
    FindManyArgs, FindUniqueArgs, IncludeRelation, RelationCount, RelationCounts, VectorMetric,
    VectorNearest,
};
pub use column::{
    Column, ColumnMarker, ColumnRef, ExtensionScalar, FromValue, OrderField, RowAccess,
    SelectColumns,
};
pub use cursor::{apply_ordered_cursor, build_cursor_predicate};
pub use delete::{Delete, DeleteBuilder, DeleteCapacity};
pub use error::{Error, Result};
pub use expr::{BinaryOp, Expr, JsonPathCast, LiteralSql, RelationFilterOp, RelationJoinTable};
pub use function_source::{FunctionParam, FunctionSource};
pub use ident::{
    push_qualified_ident, push_quoted_ident, push_quoted_ident_segments, push_table_name,
    quote_ident, quote_table_name,
};
pub use insert::{Insert, InsertBuilder, InsertCapacity, InsertValue, OnConflict};
pub use protocol_json::{
    find_many_args_to_protocol_json, find_many_args_to_protocol_object,
    function_source_to_protocol_json, where_expr_to_protocol_json,
};
pub use select::{
    JoinClause, JoinType, OrderBy, OrderByItem, OrderDir, PartitionWindow, Select, SelectBuilder,
    SelectCapacity, SelectItem,
};
pub use table::TableName;
pub use update::{Assignment, Update, UpdateBuilder, UpdateCapacity};
pub use value::{
    Cidr, Geography, Geometry, Inet, Interval, IsoDate, IsoDateTime, IsoTime, MappedEnumValue,
    NullType, ParseIntervalError, PlainValueRef, Value, parse_date, parse_datetime,
    parse_datetime_tz, parse_decimal, parse_time, utc_wall_time,
};
