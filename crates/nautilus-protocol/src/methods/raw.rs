//! Raw SQL methods: a statement the client writes itself, run with its
//! parameters bound.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Method name for running raw SQL that returns rows.
pub const QUERY_RAW: &str = "query.queryRaw";
/// Method name for running raw SQL and returning how many rows it changed.
pub const EXECUTE_RAW: &str = "query.executeRaw";

/// The text of a raw statement.
///
/// Whole, the text carries the database's own placeholders (`$1`, `$2`, … on
/// PostgreSQL, `?` on MySQL and SQLite), bound in the order of
/// [`RawSqlParams::params`]. In pieces, it is the text around each parameter,
/// one piece more than there are parameters, and the engine joins them with
/// the placeholders of its database: the form a template literal produces,
/// which runs unchanged on every provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    untagged,
    expecting = "`sql` must be a string, or an array of the strings around each parameter"
)]
pub enum RawSql {
    /// The whole statement, with the database's placeholders in it.
    Text(String),
    /// The text before the first parameter, between each two, and after the
    /// last one.
    Pieces(Vec<String>),
}

/// The type a raw parameter is bound as.
///
/// A parameter without one is bound by the shape of its JSON value: a number
/// as an integer or a float, a string as text (as a UUID when it is spelled
/// like one), an array as an array of such values and an object as JSON. The
/// types here are those JSON has no value of, each spelled on the wire as a
/// field of that type is. On an array parameter the type is that of its
/// elements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RawParamType {
    /// A 64-bit integer, as a number or as its decimal digits.
    BigInt,
    /// Binary data, written in base64.
    Bytes,
    /// A calendar date, `YYYY-MM-DD`.
    Date,
    /// A date and time without a time zone.
    DateTime,
    /// An instant, written in RFC 3339 with its offset.
    DateTimeTz,
    /// A fixed-precision number, as a number or as its digits.
    Decimal,
    /// An ISO 8601 duration such as `P1DT2H`.
    Interval,
    /// A time of day, `HH:MM:SS`.
    Time,
    /// A UUID.
    Uuid,
}

/// Parameters of [`QUERY_RAW`] and [`EXECUTE_RAW`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RawSqlParams {
    /// Protocol version (required in all requests).
    pub protocol_version: u32,
    /// The statement, whole or in pieces.
    pub sql: RawSql,
    /// The values to bind, in order.
    #[serde(default)]
    pub params: Vec<Value>,
    /// The type of each parameter, `null` for one bound by its JSON shape.
    /// Empty when no parameter has one; otherwise as long as `params`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub param_types: Vec<Option<RawParamType>>,
    /// Optional transaction ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transaction_id: Option<String>,
}
