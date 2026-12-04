//! Internal database values, with distinct tagged serde and plain JSON representations.

mod conversions;
mod datetime;
mod decimal;
mod interval;
mod plain;
mod scalar_text;
mod tagged;
mod wrappers;

#[cfg(test)]
mod test_values;

use std::collections::BTreeMap;

pub use datetime::{
    IsoDate, IsoDateTime, IsoTime, parse_date, parse_datetime, parse_datetime_tz, parse_time,
    utc_wall_time,
};
pub use decimal::parse_decimal;
pub use interval::{Interval, ParseIntervalError};
pub use plain::PlainValueRef;
pub(crate) use plain::json_to_value_ref;
pub use wrappers::{Cidr, Geography, Geometry, Inet};

/// Database value with a tagged serde representation that preserves its variant.
///
/// [`Value::to_json_plain`] and [`PlainValueRef`] expose the untagged wire shape.
/// Both formats encode decimals as strings to avoid precision loss, datetimes
/// as RFC3339 strings, UUIDs as lowercase hyphenated strings, and bytes as base64.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// NULL value.
    Null,
    /// NULL bound as the named parameter type.
    TypedNull(NullType),
    /// Boolean.
    Bool(bool),
    /// 32-bit integer.
    I32(i32),
    /// 64-bit integer.
    I64(i64),
    /// 64-bit float.
    F64(f64),
    /// 32-bit float, kept at its own width so that a PostgreSQL `real` or a
    /// MySQL `FLOAT` compares equal to the value that was written to it.
    F32(f32),
    /// Fixed-precision decimal number.
    Decimal(rust_decimal::Decimal),
    /// A decimal number [`Value::Decimal`] cannot hold exactly, with more
    /// than 28 fractional digits or a magnitude of 2^96 or more, as its plain
    /// decimal text, such as `"123456789012345678901234567890.5"`.
    ///
    /// PostgreSQL `NUMERIC` and MySQL `DECIMAL` columns hold such values.
    /// [`parse_decimal`] builds one only for a value `Decimal` cannot hold,
    /// and both serialize as the same decimal string. A PostgreSQL `NUMERIC`
    /// also reads `NaN`, `Infinity` and `-Infinity` as one.
    WideDecimal(String),
    /// Date and time (without timezone).
    ///
    /// PostgreSQL's `infinity` and `-infinity` read as
    /// [`time::PrimitiveDateTime::MAX`] and [`time::PrimitiveDateTime::MIN`],
    /// which no column holds as a finite value, and travel on the wire as
    /// `"infinity"` and `"-infinity"`.
    DateTime(time::PrimitiveDateTime),
    /// An instant with a time zone (PostgreSQL `timestamptz`). Its infinities
    /// are those of [`Value::DateTime`], at UTC.
    DateTimeTz(time::OffsetDateTime),
    /// Calendar date. PostgreSQL's `infinity` and `-infinity` read as
    /// [`time::Date::MAX`] and [`time::Date::MIN`], as for [`Value::DateTime`].
    Date(time::Date),
    /// Time of day without a time zone.
    Time(time::Time),
    /// PostgreSQL interval.
    Interval(Interval),
    /// UUID.
    Uuid(uuid::Uuid),
    /// JSON value.
    Json(serde_json::Value),
    /// PostgreSQL hstore key/value map.
    Hstore(BTreeMap<String, Option<String>>),
    /// PostgreSQL PostGIS geometry value.
    Geometry(String),
    /// PostgreSQL PostGIS geography value.
    Geography(String),
    /// PostgreSQL pgvector dense embedding vector.
    Vector(Vec<f32>),
    /// String.
    String(String),
    /// Byte array.
    Bytes(Vec<u8>),
    /// Array of values (PostgreSQL native arrays).
    Array(Vec<Value>),
    /// 2D array of values (PostgreSQL multi-dimensional arrays).
    Array2D(Vec<Vec<Value>>),
    /// A text-backed PostgreSQL extension scalar with its type name.
    ///
    /// Carries the textual value together with the lowercase type name
    /// (e.g. `"citext"`, `"ltree"`) for the same reason as [`Value::Enum`]:
    /// without an explicit `$1::citext`, PostgreSQL resolves a comparison
    /// against a `citext` column as `text = text` and compares case
    /// sensitively, silently defeating the point of the type.
    /// All other backends treat this identically to `Value::String`.
    Extension {
        /// The textual value sent to / received from the DB.
        value: String,
        /// Lowercase PostgreSQL type name (e.g. `"citext"`).
        type_name: String,
    },
    /// A database enum value with its PostgreSQL type name.
    ///
    /// Carries the variant string (e.g. `"ADMIN"`) together with the
    /// lowercase PG type name (e.g. `"role"`) so that the PostgreSQL
    /// dialect can emit the required explicit cast (`$1::role`).
    /// All other backends treat this identically to `Value::String`.
    Enum {
        /// The enum variant string sent to / received from the DB.
        value: String,
        /// Lowercase PostgreSQL type name (e.g. `"role"`, `"poststatus"`).
        type_name: String,
    },
    /// An enum with separate labels for SQL binding and modeled results.
    MappedEnum(Box<MappedEnumValue>),
    /// A PostgreSQL native composite type value.
    ///
    /// Carries the lowercase PG type name (e.g. `"championstats"`) together
    /// with the field values in their declared order. The PostgreSQL dialect
    /// emits the required explicit cast (`$1::championstats`) and the connector
    /// encodes the fields as a record literal (`("0","0",…)`). Backends that
    /// store composites as JSON never receive this variant.
    Composite {
        /// Lowercase PostgreSQL type name (e.g. `"championstats"`).
        type_name: String,
        /// Field values in the composite type's declared order.
        fields: Vec<Value>,
    },
}

/// Types a raw SQL caller can specify for a NULL parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum NullType {
    /// 64-bit integer.
    BigInt,
    /// Binary bytes.
    Bytes,
    /// Calendar date.
    Date,
    /// Timestamp without a time zone.
    DateTime,
    /// Timestamp with a time zone.
    DateTimeTz,
    /// Exact numeric value.
    Decimal,
    /// Time interval.
    Interval,
    /// Time of day.
    Time,
    /// UUID.
    Uuid,
}

/// A modeled enum value with its logical variant and physical SQL label.
#[derive(Debug, Clone, PartialEq)]
pub struct MappedEnumValue {
    /// Variant name in the schema.
    pub logical_name: String,
    /// Label bound to SQL.
    pub db_label: String,
    /// PostgreSQL type name used for casts.
    pub type_name: String,
}

impl Value {
    /// Build an enum value that serializes under its logical name.
    pub fn mapped_enum(logical_name: &str, db_label: &str, type_name: &str) -> Self {
        Self::MappedEnum(Box::new(MappedEnumValue {
            logical_name: logical_name.to_owned(),
            db_label: db_label.to_owned(),
            type_name: type_name.to_owned(),
        }))
    }

    /// The label and type used to bind an enum parameter to SQL.
    pub fn enum_binding(&self) -> Option<(&str, &str)> {
        match self {
            Self::Enum { value, type_name } => Some((value, type_name)),
            Self::MappedEnum(value) => Some((&value.db_label, &value.type_name)),
            _ => None,
        }
    }
}
