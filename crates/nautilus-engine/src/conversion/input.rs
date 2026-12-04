//! JSON request values converted into the internal [`Value`] type.
//!
//! Conversion is schema-aware where the declared field type changes how the
//! value must be bound (enums, integers, floats, decimals, datetimes, extension
//! types); the untyped entry point stays available for paths without a field
//! type.

use base64::{Engine, engine::general_purpose::STANDARD};
use uuid::Uuid;

use nautilus_core::{
    Interval, NullType, Value, parse_date, parse_datetime, parse_datetime_tz, parse_decimal,
    parse_time,
};
use nautilus_protocol::{ProtocolError, RawParamType};
use nautilus_schema::ir::{ResolvedFieldType, ScalarType};

use super::extension::{
    json_to_geography_value, json_to_geometry_value, json_to_hstore_value, json_to_vector_value,
};

/// Convert a JSON value to a [`Value`] for use in queries.
///
/// JSON strings stay text unless a field type or raw parameter hint says otherwise.
pub fn json_to_value(json: &serde_json::Value) -> Result<Value, ProtocolError> {
    match json {
        serde_json::Value::Null => Ok(Value::Null),
        serde_json::Value::Bool(b) => Ok(Value::Bool(*b)),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                if i >= i32::MIN as i64 && i <= i32::MAX as i64 {
                    Ok(Value::I32(i as i32))
                } else {
                    Ok(Value::I64(i))
                }
            } else if let Some(f) = n.as_f64() {
                Ok(Value::F64(f))
            } else {
                Err(ProtocolError::InvalidParams("Invalid number".to_string()))
            }
        }
        serde_json::Value::String(s) => Ok(Value::String(s.clone())),
        serde_json::Value::Array(arr) => {
            let values: Result<Vec<Value>, _> = arr.iter().map(json_to_value).collect();
            Ok(Value::Array(values?))
        }
        serde_json::Value::Object(_) => Ok(Value::Json(json.clone())),
    }
}

/// Convert a parameter of a raw statement: by the shape of its JSON value
/// when it has no type ([`json_to_value`]), as a value of `param_type`
/// otherwise, elementwise for an array.
///
/// Unlike a field value, a typed parameter that is not spelled as its type
/// is refused rather than bound as text: the statement names no column whose
/// type would explain the database's error.
pub(crate) fn raw_param_value(
    json: &serde_json::Value,
    param_type: Option<RawParamType>,
) -> Result<Value, ProtocolError> {
    let Some(param_type) = param_type else {
        return json_to_value(json);
    };
    match json {
        serde_json::Value::Null => Ok(Value::TypedNull(match param_type {
            RawParamType::BigInt => NullType::BigInt,
            RawParamType::Bytes => NullType::Bytes,
            RawParamType::Date => NullType::Date,
            RawParamType::DateTime => NullType::DateTime,
            RawParamType::DateTimeTz => NullType::DateTimeTz,
            RawParamType::Decimal => NullType::Decimal,
            RawParamType::Interval => NullType::Interval,
            RawParamType::Time => NullType::Time,
            RawParamType::Uuid => NullType::Uuid,
        })),
        serde_json::Value::Array(items) => items
            .iter()
            .map(|item| {
                if item.is_null() {
                    Ok(Value::Null)
                } else {
                    raw_param_value(item, Some(param_type))
                }
            })
            .collect::<Result<_, _>>()
            .map(Value::Array),
        _ => raw_param_scalar(json, param_type),
    }
}

fn raw_param_scalar(
    json: &serde_json::Value,
    param_type: RawParamType,
) -> Result<Value, ProtocolError> {
    let invalid = |expected: &str| {
        ProtocolError::InvalidParams(format!(
            "{json} is not a valid {param_type:?} parameter; expected {expected}"
        ))
    };
    match (param_type, json) {
        (RawParamType::BigInt, serde_json::Value::Number(number)) => {
            integer_field_value(number, &ScalarType::BigInt)
        }
        (RawParamType::BigInt, serde_json::Value::String(text)) => text
            .parse::<i64>()
            .map(Value::I64)
            .map_err(|_| invalid("a 64-bit integer")),
        (RawParamType::BigInt, _) => Err(invalid("a 64-bit integer")),
        (RawParamType::Decimal, serde_json::Value::Number(number)) => decimal_field_value(number),
        (RawParamType::Decimal, serde_json::Value::String(text)) => {
            parse_decimal(text).ok_or_else(|| invalid("a decimal number"))
        }
        (RawParamType::Decimal, _) => Err(invalid("a decimal number")),
        (RawParamType::Bytes, serde_json::Value::String(encoded)) => STANDARD
            .decode(encoded)
            .map(Value::Bytes)
            .map_err(|_| invalid("base64")),
        (RawParamType::Bytes, _) => Err(invalid("a base64 string")),
        (RawParamType::DateTime, serde_json::Value::String(text)) => parse_datetime(text)
            .map(Value::DateTime)
            .ok_or_else(|| invalid("a timestamp such as 2026-01-02T03:04:05")),
        (RawParamType::DateTime, _) => Err(invalid("a timestamp such as 2026-01-02T03:04:05")),
        (RawParamType::Uuid, serde_json::Value::String(text)) => Uuid::parse_str(text)
            .map(Value::Uuid)
            .map_err(|_| invalid("a UUID")),
        (RawParamType::Uuid, _) => Err(invalid("a UUID")),
        (RawParamType::DateTimeTz, _) => temporal_or_network_scalar(json, ScalarType::DateTimeTz),
        (RawParamType::Date, _) => temporal_or_network_scalar(json, ScalarType::Date),
        (RawParamType::Time, _) => temporal_or_network_scalar(json, ScalarType::Time),
        (RawParamType::Interval, _) => temporal_or_network_scalar(json, ScalarType::Interval),
    }
}

/// Convert a JSON value to a [`Value`], using schema field-type context to
/// produce [`Value::Enum`] for enum-typed fields and [`Value::DateTime`] for
/// datetime-typed fields.
///
/// For PostgreSQL, enum columns require an explicit `::type_name` cast in
/// parameterised queries.  Wrapping the value in `Value::Enum` lets the
/// dialect layer inject that cast automatically; all other backends treat it
/// identically to `Value::String`.
pub fn json_to_value_field(
    json: &serde_json::Value,
    field_type: &ResolvedFieldType,
) -> Result<Value, ProtocolError> {
    if let (serde_json::Value::Array(items), ResolvedFieldType::Scalar(scalar)) = (json, field_type)
        && checks_json_list_elements(scalar)
    {
        check_json_list_elements(items, scalar, field_type)?;
        return json_to_value(json);
    }
    if matches!(field_type, ResolvedFieldType::Scalar(ScalarType::Bytes)) {
        return match json {
            serde_json::Value::Null => Ok(Value::Null),
            serde_json::Value::String(encoded) => {
                STANDARD.decode(encoded).map(Value::Bytes).map_err(|_| {
                    ProtocolError::InvalidParams("Bytes value must be valid base64".to_string())
                })
            }
            _ => Err(ProtocolError::InvalidParams(
                "Bytes value must be a base64 string or null".to_string(),
            )),
        };
    }
    if let ResolvedFieldType::Enum {
        enum_name,
        db_name,
        variants,
        variant_mappings,
    } = field_type
    {
        match json {
            serde_json::Value::Null => return Ok(Value::Null),
            serde_json::Value::String(s) => {
                if !variants.iter().any(|variant| variant == s) {
                    return Err(ProtocolError::InvalidParams(format!(
                        "'{}' is not a variant of enum {}; expected one of: {}",
                        s,
                        enum_name,
                        variants.join(", ")
                    )));
                }
                return Ok(Value::Enum {
                    value: field_type.enum_db_label(s).to_owned(),
                    type_name: db_name.clone(),
                });
            }
            serde_json::Value::Array(_) if variant_mappings.is_empty() => {}
            _ => {
                return Err(ProtocolError::InvalidParams(format!(
                    "{json} is not a valid {enum_name} value; expected a variant name or null"
                )));
            }
        }
    }

    if let ResolvedFieldType::Scalar(scalar) = field_type
        && let Some(value) = number_boolean_or_uuid_value(json, scalar)
    {
        return value;
    }
    if let ResolvedFieldType::Scalar(scalar) = field_type
        && let Some(value) = text_value(json, scalar)
    {
        return value;
    }

    // A DateTime the parser cannot read is refused rather than bound as text:
    // SQLite would store the text, and the write fail only when its row is
    // decoded back. A list stored as JSON reaches this point whole and is
    // left to the list conversion.
    if let ResolvedFieldType::Scalar(ScalarType::DateTime) = field_type {
        const EXPECTED: &str = "an ISO 8601 date and time such as 2026-01-02T03:04:05Z";
        match json {
            serde_json::Value::String(s) => {
                return parse_datetime(s).map(Value::DateTime).ok_or_else(|| {
                    ProtocolError::InvalidParams(format!(
                        "'{s}' is not a valid DateTime value; expected {EXPECTED}"
                    ))
                });
            }
            serde_json::Value::Bool(_)
            | serde_json::Value::Number(_)
            | serde_json::Value::Object(_) => {
                return Err(ProtocolError::InvalidParams(format!(
                    "{json} is not a valid DateTime value; expected {EXPECTED}"
                )));
            }
            serde_json::Value::Null | serde_json::Value::Array(_) => {}
        }
    }

    if let ResolvedFieldType::Scalar(scalar) = field_type
        && let Some(value) = temporal_or_network_value(json, *scalar)
    {
        return value;
    }
    if let ResolvedFieldType::Scalar(ScalarType::Hstore) = field_type {
        return json_to_hstore_value(json);
    }
    if let ResolvedFieldType::Scalar(ScalarType::Vector { dimension }) = field_type {
        return json_to_vector_value(json, *dimension);
    }
    if let ResolvedFieldType::Scalar(ScalarType::Geometry) = field_type {
        return json_to_geometry_value(json);
    }
    if let ResolvedFieldType::Scalar(ScalarType::Geography) = field_type {
        return json_to_geography_value(json);
    }

    if let ResolvedFieldType::Scalar(ScalarType::Xml) = field_type {
        return match json {
            serde_json::Value::Null => Ok(Value::Null),
            serde_json::Value::String(value) => Ok(Value::Extension {
                value: value.clone(),
                type_name: "xml".to_string(),
            }),
            _ => Err(ProtocolError::InvalidParams(
                "Xml value must be a string or null".to_string(),
            )),
        };
    }

    json_to_value(json)
}

/// Convert a value written to a `String`, `Char`, `VarChar`, `Citext` or
/// `Ltree` field, or `None` for any other field type and for a list, which
/// the list conversion handles.
///
/// A number or boolean is refused rather than bound as one: SQLite and MySQL
/// compared the column with it numerically, so `0` matched the text `"0"` and
/// `{gt: 0}` every text that does not start with a digit.
fn text_value(
    json: &serde_json::Value,
    scalar: &ScalarType,
) -> Option<Result<Value, ProtocolError>> {
    let type_name = match scalar {
        ScalarType::Citext => Some("citext"),
        ScalarType::Ltree => Some("ltree"),
        ScalarType::Char { .. } => Some("bpchar"),
        ScalarType::String | ScalarType::VarChar { .. } => None,
        _ => return None,
    };
    Some(match json {
        serde_json::Value::Null => Ok(Value::Null),
        serde_json::Value::Array(_) => return None,
        serde_json::Value::String(text) => Ok(match type_name {
            Some(type_name) => Value::Extension {
                value: text.clone(),
                type_name: type_name.to_string(),
            },
            None => Value::String(text.clone()),
        }),
        other => Err(ProtocolError::InvalidParams(format!(
            "{other} is not a valid {} value; expected a string",
            scalar_name(scalar)
        ))),
    })
}

/// The scalars whose lists stored as JSON reach [`json_to_value_field`] whole
/// and are checked element by element there. A single value of these types is
/// never an array, since [`ensure_scalar_input`] refuses one first. The newer
/// temporal and network types convert their lists themselves.
fn checks_json_list_elements(scalar: &ScalarType) -> bool {
    matches!(
        scalar,
        ScalarType::String
            | ScalarType::Char { .. }
            | ScalarType::VarChar { .. }
            | ScalarType::Citext
            | ScalarType::Boolean
            | ScalarType::Int
            | ScalarType::BigInt
            | ScalarType::SmallInt
            | ScalarType::Float
            | ScalarType::Decimal { .. }
            | ScalarType::DateTime
            | ScalarType::Uuid
    )
}

/// Check each element of a list stored as JSON as a value of the field.
///
/// The list keeps the spelling it was written with, `3.0` or a timestamp's
/// offset included: the rows already stored hold that spelling, and the list
/// filters compare elements as JSON text.
fn check_json_list_elements(
    items: &[serde_json::Value],
    scalar: &ScalarType,
    field_type: &ResolvedFieldType,
) -> Result<(), ProtocolError> {
    for item in items {
        let spelled_as_its_type = match (scalar, item) {
            (_, serde_json::Value::Null) => continue,
            (
                ScalarType::Int | ScalarType::BigInt | ScalarType::SmallInt | ScalarType::Float,
                serde_json::Value::Number(_),
            )
            | (ScalarType::Boolean, serde_json::Value::Bool(_))
            | (
                ScalarType::Decimal { .. },
                serde_json::Value::Number(_) | serde_json::Value::String(_),
            ) => true,
            (ScalarType::Uuid, serde_json::Value::String(text)) => Uuid::parse_str(text).is_ok(),
            (
                ScalarType::String
                | ScalarType::Char { .. }
                | ScalarType::VarChar { .. }
                | ScalarType::Citext
                | ScalarType::DateTime,
                serde_json::Value::String(_),
            ) => true,
            _ => false,
        };
        if !spelled_as_its_type {
            return Err(ProtocolError::InvalidParams(format!(
                "{item} is not a valid element of a list of {}",
                scalar_name(scalar)
            )));
        }
        json_to_value_field(item, field_type)?;
    }
    Ok(())
}

fn scalar_name(scalar: &ScalarType) -> &'static str {
    match scalar {
        ScalarType::String => "String",
        ScalarType::Char { .. } => "Char",
        ScalarType::VarChar { .. } => "VarChar",
        ScalarType::Citext => "Citext",
        ScalarType::Ltree => "Ltree",
        ScalarType::Boolean => "Boolean",
        ScalarType::Int => "Int",
        ScalarType::BigInt => "BigInt",
        ScalarType::SmallInt => "SmallInt",
        ScalarType::Float => "Float",
        ScalarType::Decimal { .. } => "Decimal",
        ScalarType::DateTime => "DateTime",
        ScalarType::Uuid => "Uuid",
        _ => "values",
    }
}

/// Convert a value written to an integer, `Float`, `Decimal`, `Boolean` or
/// `Uuid` field, or `None` for any other field type.
///
/// A value spelled as another JSON type is refused rather than bound as text:
/// a PostgreSQL statement prepared for a number reads the bytes of a text
/// parameter as that number, and SQLite stores the text and fails on every
/// later read of the row. A list stored as JSON never reaches this point.
fn number_boolean_or_uuid_value(
    json: &serde_json::Value,
    scalar: &ScalarType,
) -> Option<Result<Value, ProtocolError>> {
    use serde_json::Value as Json;

    let expected = match scalar {
        ScalarType::Int | ScalarType::BigInt | ScalarType::SmallInt => "an integer",
        ScalarType::Float => "a number",
        ScalarType::Decimal { .. } => "a number or a decimal string such as \"12.50\"",
        ScalarType::Boolean => "true or false",
        ScalarType::Uuid => "a UUID string such as \"123e4567-e89b-12d3-a456-426614174000\"",
        _ => return None,
    };
    let refused = |shown: String| {
        ProtocolError::InvalidParams(format!(
            "{shown} is not a valid {} value; expected {expected}",
            scalar_name(scalar)
        ))
    };
    Some(match (scalar, json) {
        (_, Json::Null) => Ok(Value::Null),
        (ScalarType::Int | ScalarType::BigInt | ScalarType::SmallInt, Json::Number(number)) => {
            integer_field_value(number, scalar)
        }
        (ScalarType::Float, Json::Number(number)) => float_field_value(number),
        (ScalarType::Decimal { .. }, Json::Number(number)) => decimal_field_value(number),
        (ScalarType::Decimal { .. }, Json::String(text)) => {
            parse_decimal(text).ok_or_else(|| refused(format!("'{text}'")))
        }
        (ScalarType::Boolean, Json::Bool(flag)) => Ok(Value::Bool(*flag)),
        (ScalarType::Uuid, Json::String(text)) => Uuid::parse_str(text)
            .map(Value::Uuid)
            .map_err(|_| refused(format!("'{text}'"))),
        (_, other) => Err(refused(other.to_string())),
    })
}

/// Convert a JSON number written to an `Int` or `BigInt` field into a value of
/// the column's width, rejecting what the column cannot hold instead of
/// leaving the database to fail on the parameter.
///
/// A float with no fractional part is accepted as the integer it denotes, as
/// a JavaScript or Java caller may send `3.0`, up to 2^53. Past it a float no
/// longer holds every integer, and an integer outside the 64-bit range arrives
/// already rounded to one: `-9223372036854775809` reads as `i64::MIN`.
fn integer_field_value(
    number: &serde_json::Number,
    scalar: &ScalarType,
) -> Result<Value, ProtocolError> {
    const LARGEST_EXACT_FLOAT_INTEGER: f64 = 9_007_199_254_740_992.0;
    let integer = number.as_i64().or_else(|| {
        number
            .as_f64()
            .filter(|f| f.fract() == 0.0 && f.abs() <= LARGEST_EXACT_FLOAT_INTEGER)
            .map(|f| f as i64)
    });
    let converted = match scalar {
        ScalarType::Int => integer.and_then(|i| i32::try_from(i).ok()).map(Value::I32),
        ScalarType::SmallInt => integer
            .and_then(|i| i16::try_from(i).ok())
            .map(|i| Value::I32(i32::from(i))),
        _ => integer.map(Value::I64),
    };
    converted.ok_or_else(|| {
        let kind = match scalar {
            ScalarType::Int => "Int (32-bit integer)",
            ScalarType::SmallInt => "SmallInt (16-bit integer)",
            _ => "BigInt (64-bit integer)",
        };
        ProtocolError::InvalidParams(format!("{} is not a valid {} value", number, kind))
    })
}

/// Convert a value written to one of the date, time, interval or network
/// scalars, or `None` for any other field type.
///
/// Each has one text spelling on the wire, so anything else is rejected here
/// with that spelling named, rather than bound as text for the database to
/// refuse with a message about a parameter.
fn temporal_or_network_value(
    json: &serde_json::Value,
    scalar: ScalarType,
) -> Option<Result<Value, ProtocolError>> {
    if !matches!(
        scalar,
        ScalarType::Float4
            | ScalarType::DateTimeTz
            | ScalarType::Date
            | ScalarType::Time
            | ScalarType::Interval
            | ScalarType::Inet
            | ScalarType::Cidr
    ) {
        return None;
    }
    // A list stored as JSON reaches this point whole: each of its elements is
    // a value of the field.
    if let serde_json::Value::Array(items) = json {
        return Some(
            items
                .iter()
                .map(|item| temporal_or_network_scalar(item, scalar))
                .collect::<Result<_, _>>()
                .map(Value::Array),
        );
    }
    Some(temporal_or_network_scalar(json, scalar))
}

fn temporal_or_network_scalar(
    json: &serde_json::Value,
    scalar: ScalarType,
) -> Result<Value, ProtocolError> {
    let (type_name, expected) = match scalar {
        ScalarType::Float4 => return float4_field_value(json),
        ScalarType::DateTimeTz => (
            "DateTimeTz",
            "an RFC 3339 timestamp such as 2026-01-02T03:04:05Z",
        ),
        ScalarType::Date => ("Date", "a date written YYYY-MM-DD"),
        ScalarType::Time => ("Time", "a time of day written HH:MM:SS"),
        ScalarType::Interval => ("Interval", "an ISO 8601 duration such as P1DT2H"),
        ScalarType::Inet => ("Inet", "an IP address such as 192.168.0.1/24"),
        ScalarType::Cidr => ("Cidr", "an IP network such as 10.0.0.0/8"),
        other => unreachable!("{other:?} is not a temporal or network scalar"),
    };
    let text = match json {
        serde_json::Value::Null => return Ok(Value::Null),
        serde_json::Value::String(text) => text,
        other => {
            return Err(ProtocolError::InvalidParams(format!(
                "{} is not a valid {} value; expected {}",
                other, type_name, expected
            )));
        }
    };
    let value = match scalar {
        ScalarType::DateTimeTz => parse_datetime_tz(text).map(Value::DateTimeTz),
        ScalarType::Date => parse_date(text).map(Value::Date),
        ScalarType::Time => parse_time(text).map(Value::Time),
        ScalarType::Interval => text.parse::<Interval>().ok().map(Value::Interval),
        ScalarType::Inet | ScalarType::Cidr => Some(Value::Extension {
            value: text.clone(),
            type_name: type_name.to_lowercase(),
        }),
        _ => None,
    };
    value.ok_or_else(|| {
        ProtocolError::InvalidParams(format!(
            "'{}' is not a valid {} value; expected {}",
            text, type_name, expected
        ))
    })
}

/// Convert a value written to a `Float4` field into a 32-bit float, so the
/// parameter compares equal to what a `real` column stores.
fn float4_field_value(json: &serde_json::Value) -> Result<Value, ProtocolError> {
    match json {
        serde_json::Value::Null => Ok(Value::Null),
        serde_json::Value::Number(number) => number
            .as_f64()
            .map(|value| value as f32)
            .filter(|value| value.is_finite())
            .map(Value::F32)
            .ok_or_else(|| {
                ProtocolError::InvalidParams(format!(
                    "{} is not a valid Float4 (32-bit float) value",
                    number
                ))
            }),
        other => Err(ProtocolError::InvalidParams(format!(
            "{} is not a valid Float4 (32-bit float) value",
            other
        ))),
    }
}

/// Convert a JSON number written to a `Float` field into a float.
///
/// JSON does not tell `1` from `1.0`. Converted untyped, `1` became an integer
/// and `2.5` a float, so a list holding both changed type halfway, which a
/// PostgreSQL array parameter cannot do.
fn float_field_value(number: &serde_json::Number) -> Result<Value, ProtocolError> {
    number
        .as_f64()
        .map(Value::F64)
        .ok_or_else(|| ProtocolError::InvalidParams(format!("{} is not a valid Float", number)))
}

/// Convert a JSON number written to a `Decimal` field into a decimal, as a
/// client that sends decimals as numbers rather than strings does. Untyped, a
/// list mixing integers and fractions changed type halfway, as for `Float`.
///
/// The number is read from its JSON text, which may use an exponent.
fn decimal_field_value(number: &serde_json::Number) -> Result<Value, ProtocolError> {
    parse_decimal(&number.to_string())
        .ok_or_else(|| ProtocolError::InvalidParams(format!("{} is not a valid Decimal", number)))
}

/// Whether the elements of a list of `field_type` can be compared by the list
/// filters (`has`, `hasEvery`, `hasSome`) and appended by `push`: enums, and
/// the scalars of [`ScalarType::compares_list_elements`].
pub(crate) fn compares_list_elements(field_type: &ResolvedFieldType) -> bool {
    match field_type {
        ResolvedFieldType::Scalar(scalar) => scalar.compares_list_elements(),
        ResolvedFieldType::Enum { .. } => true,
        ResolvedFieldType::Relation(_) | ResolvedFieldType::CompositeType { .. } => false,
    }
}

/// Convert the elements a list operator names (`has`, `hasEvery`, `hasSome`,
/// `push`) as a write of the whole list converts them, so they compare equal
/// to what the database holds.
///
/// A list stored as JSON is converted whole, as a write converts it: its
/// elements keep the JSON spelling the client sent. A native PostgreSQL array,
/// and an enum list on any storage, takes each element as a value of the
/// field, so an enum label is checked against the variants. A `SmallInt`, `Char` or
/// `VarChar` element becomes text named with the column's element type, so
/// the array binds cast to `int2[]`, `bpchar[]` or `varchar[]`: bound as
/// `integer[]` or `text[]`, PostgreSQL has no `@>` or `&&` for the column.
///
/// `operator` and `field_name` only name the input in an error.
pub(crate) fn list_element_values(
    elements: &[serde_json::Value],
    field_type: &ResolvedFieldType,
    stored_as_json: bool,
    operator: &str,
    field_name: &str,
) -> Result<Vec<Value>, ProtocolError> {
    if let Some(element) = elements.iter().find(|element| {
        (element.is_null() && operator != "push") || element.is_array() || element.is_object()
    }) {
        return Err(ProtocolError::InvalidParams(format!(
            "'{operator}' on list field '{field_name}' takes elements of the list, got {element}"
        )));
    }
    if stored_as_json && !matches!(field_type, ResolvedFieldType::Enum { .. }) {
        return match json_to_value_field(&serde_json::Value::Array(elements.to_vec()), field_type)?
        {
            Value::Array(values) => Ok(values),
            other => Ok(vec![other]),
        };
    }
    elements
        .iter()
        .map(|element| {
            json_to_value_field(element, field_type)
                .map(|value| native_array_element(value, field_type))
        })
        .collect()
}

/// An element of a native PostgreSQL array, named with the column's element
/// type where the bound value's own type differs from it. See
/// [`list_element_values`].
fn native_array_element(value: Value, field_type: &ResolvedFieldType) -> Value {
    let type_name = match field_type {
        ResolvedFieldType::Scalar(ScalarType::SmallInt) => "int2",
        ResolvedFieldType::Scalar(ScalarType::Char { .. }) => "bpchar",
        ResolvedFieldType::Scalar(ScalarType::VarChar { .. }) => "varchar",
        _ => return value,
    };
    let text = match value {
        Value::I32(number) => number.to_string(),
        Value::String(text) => text,
        other => return other,
    };
    Value::Extension {
        value: text,
        type_name: type_name.to_string(),
    }
}

/// Whether a field's declared type makes a JSON object or array a legitimate
/// value rather than a wrapper the engine should interpret.
pub fn holds_structured_json(field_type: &ResolvedFieldType, is_array: bool) -> bool {
    if is_array {
        return true;
    }
    match field_type {
        ResolvedFieldType::Scalar(scalar) => matches!(
            scalar,
            ScalarType::Json
                | ScalarType::Jsonb
                | ScalarType::Bytes
                | ScalarType::Hstore
                | ScalarType::Vector { .. }
                | ScalarType::Geometry
                | ScalarType::Geography
        ),
        ResolvedFieldType::CompositeType { .. } | ResolvedFieldType::Relation(_) => true,
        ResolvedFieldType::Enum { .. } => false,
    }
}

/// Reject a JSON object or array written to a field that holds a single scalar.
///
/// Without this, the structured value is bound verbatim: SQLite's dynamic
/// typing then stores the JSON text in, say, an `INTEGER` column and every
/// later read of the table fails to decode. The update operators reach this
/// point only where they cannot be applied — an operator object survives the
/// mutation handlers only when the field or the operation refuses it — so they
/// keep a message that names the operator instead of the shape.
pub fn ensure_scalar_input(
    json: &serde_json::Value,
    field_type: &ResolvedFieldType,
    is_array: bool,
    field_name: &str,
) -> Result<(), ProtocolError> {
    if !matches!(
        json,
        serde_json::Value::Object(_) | serde_json::Value::Array(_)
    ) || holds_structured_json(field_type, is_array)
    {
        return Ok(());
    }

    if let serde_json::Value::Object(object) = json
        && let Some(op) = object.keys().find(|key| {
            matches!(
                key.as_str(),
                "set" | "increment" | "decrement" | "multiply" | "divide"
            )
        })
    {
        return Err(ProtocolError::InvalidParams(format!(
            "Field '{}' does not support the update operator '{}'",
            field_name, op
        )));
    }

    let shape = if json.is_array() {
        "an array"
    } else {
        "an object"
    };
    Err(ProtocolError::InvalidParams(format!(
        "Field '{}' holds a single scalar value but received {}",
        field_name, shape
    )))
}
