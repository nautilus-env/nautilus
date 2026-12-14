//! The `orderBy` argument, for a plain read and for a grouped aggregate, plus
//! the small numeric parsers `take` and `skip` share with it.

use std::collections::HashMap;

use serde_json::Value as JsonValue;

use rust_decimal::prelude::ToPrimitive;

use nautilus_core::{BinaryOp, ColumnRef, Expr, OrderBy, OrderDir, Value};
use nautilus_migrate::DatabaseProvider;
use nautilus_protocol::ProtocolError;
use nautilus_schema::ir::{ModelIr, ResolvedFieldType, ScalarType};

use super::enum_order::EnumOrder;
use super::include::RELATION_COUNT_KEY;
use super::types::{FieldTypeMap, RelationMap};
use super::where_filter::{combine_conditions, folds_case, parse_field_operators, parse_operators};
use crate::conversion::json_to_value_field;

/// An `orderBy` entry whose value is an object: `{"_count": direction}` on a
/// to-many relation.
fn parse_relation_count_order(
    field: &str,
    spec: &serde_json::Map<String, JsonValue>,
    relations: Option<&RelationMap>,
) -> Result<OrderBy, ProtocolError> {
    let direction = match (spec.len(), spec.get(RELATION_COUNT_KEY)) {
        (1, Some(direction)) => direction,
        _ => {
            return Err(ProtocolError::InvalidFilter(format!(
                "orderBy.{field} must be a direction, or {{\"_count\": direction}} on a to-many relation"
            )));
        }
    };
    if let Some(relations) = relations.filter(|relations| !relations.is_empty()) {
        match relations.get(field) {
            None => {
                return Err(ProtocolError::InvalidFilter(format!(
                    "orderBy._count names unknown relation '{field}'"
                )));
            }
            Some(info) if !info.is_array => {
                return Err(ProtocolError::InvalidFilter(format!(
                    "orderBy._count counts to-many relations only, and '{field}' holds at most one row"
                )));
            }
            Some(_) => {}
        }
    }
    let dir = parse_order_dir(direction.as_str().ok_or_else(|| {
        ProtocolError::InvalidFilter("orderBy direction must be a string".to_string())
    })?)?;
    Ok(OrderBy::by_relation_count(field, dir))
}

pub(super) fn parse_order_by(
    order_value: &JsonValue,
    field_types: Option<&FieldTypeMap>,
    relations: Option<&RelationMap>,
) -> Result<Vec<OrderBy>, ProtocolError> {
    let order_array = order_value
        .as_array()
        .ok_or_else(|| ProtocolError::InvalidFilter("orderBy must be an array".to_string()))?;

    let mut result = Vec::new();

    for item in order_array {
        let obj = item.as_object().ok_or_else(|| {
            ProtocolError::InvalidFilter("orderBy items must be objects".to_string())
        })?;

        for (field, direction) in obj {
            if let JsonValue::Object(spec) = direction {
                result.push(parse_relation_count_order(field, spec, relations)?);
                continue;
            }
            if let Some(types) = field_types {
                super::validate::ensure_xml_comparable(field, types, "orderBy")?;
            }
            let dir_str = direction.as_str().ok_or_else(|| {
                ProtocolError::InvalidFilter("orderBy direction must be a string".to_string())
            })?;

            let dir = match dir_str.to_lowercase().as_str() {
                "asc" => OrderDir::Asc,
                "desc" => OrderDir::Desc,
                _ => {
                    return Err(ProtocolError::InvalidFilter(format!(
                        "Invalid order direction: {}",
                        dir_str
                    )));
                }
            };

            if let Some(types) = field_types.filter(|types| !types.is_empty()) {
                let root = field
                    .split_once('.')
                    .map_or(field.as_str(), |(parent, _)| parent);
                if !types.contains_key(root) {
                    return Err(ProtocolError::InvalidFilter(format!(
                        "Unknown orderBy field '{}'",
                        field
                    )));
                }
            }

            if field_types
                .and_then(|types| types.get(field))
                .is_some_and(|field_type| {
                    matches!(
                        field_type.field_type,
                        ResolvedFieldType::Scalar(
                            ScalarType::Vector { .. }
                                | ScalarType::Geometry
                                | ScalarType::Geography
                        )
                    )
                })
            {
                return Err(ProtocolError::InvalidFilter(format!(
                    "Field '{}' cannot be used with classic orderBy because it is not orderable",
                    field
                )));
            }

            result.push(OrderBy::new(ColumnRef::new(field), dir));
        }
    }

    Ok(result)
}

pub(crate) enum GroupByOrderItem {
    Column(OrderBy),
    Expr(Expr, OrderDir),
}

/// The call computing `agg_fn` over `column`, a column of `model`'s field
/// `field`.
///
/// PostgreSQL orders `uuid` and `boolean` values but has no `min` or `max` for
/// either, so on those fields `MIN` and `MAX` become markers that each dialect
/// renders for its database. On an enum they take the extreme by declaration
/// order, see [`EnumOrder::extreme`].
pub(crate) fn aggregate_call(
    agg_fn: &'static str,
    model: &ModelIr,
    field: &str,
    column: Expr,
    enum_order: EnumOrder,
) -> Expr {
    use nautilus_core::expr::{
        BOOLEAN_MAX_FUNCTION, BOOLEAN_MIN_FUNCTION, UUID_MAX_FUNCTION, UUID_MIN_FUNCTION,
    };

    let found = crate::metadata::resolve_scalar_field(model, field).filter(|found| !found.is_array);
    if matches!(agg_fn, "MIN" | "MAX")
        && let Some(found) = found
        && let Some(extreme) = enum_order.extreme(agg_fn, &found.field_type, &column)
    {
        return extreme;
    }
    let scalar = found.and_then(|found| match &found.field_type {
        ResolvedFieldType::Scalar(scalar) => Some(scalar),
        _ => None,
    });
    let name = match (agg_fn, scalar) {
        ("MIN", Some(ScalarType::Uuid)) => UUID_MIN_FUNCTION,
        ("MAX", Some(ScalarType::Uuid)) => UUID_MAX_FUNCTION,
        ("MIN", Some(ScalarType::Boolean)) => BOOLEAN_MIN_FUNCTION,
        ("MAX", Some(ScalarType::Boolean)) => BOOLEAN_MAX_FUNCTION,
        _ => agg_fn,
    };
    Expr::function_call(name, vec![column])
}

/// The term a groupBy `orderBy` on an aggregate sorts by: [`aggregate_call`],
/// except that the `MIN` or `MAX` of an enum the query ranks sorts by its rank,
/// not by the label it stands for.
fn aggregate_order(
    agg_fn: &'static str,
    model: &ModelIr,
    field: &str,
    column: Expr,
    enum_order: EnumOrder,
) -> Expr {
    if matches!(agg_fn, "MIN" | "MAX")
        && let Some(found) = crate::metadata::resolve_scalar_field(model, field)
        && !found.is_array
        && enum_order.ranks(&found.field_type)
    {
        return Expr::function_call(agg_fn, vec![enum_order.sort_key(&found.field_type, column)]);
    }
    aggregate_call(agg_fn, model, field, column, enum_order)
}

pub(crate) fn parse_group_by_order_by(
    order_value: &JsonValue,
    model: &ModelIr,
    logical_to_db: &HashMap<String, String>,
    by_fields: &[String],
    enum_order: EnumOrder,
) -> Result<Vec<GroupByOrderItem>, ProtocolError> {
    let table = model.db_name.as_str();
    let field_types = crate::metadata::build_field_type_map(model);
    let order_array = order_value
        .as_array()
        .ok_or_else(|| ProtocolError::InvalidFilter("orderBy must be an array".to_string()))?;

    let mut orders = Vec::new();

    for item in order_array {
        let obj = item.as_object().ok_or_else(|| {
            ProtocolError::InvalidFilter("orderBy items must be objects".to_string())
        })?;

        for (key, value) in obj {
            match key.as_str() {
                "_count" | "_avg" | "_sum" | "_min" | "_max" => {
                    let agg_fn = match key.as_str() {
                        "_count" => "COUNT",
                        "_avg" => "AVG",
                        "_sum" => "SUM",
                        "_min" => "MIN",
                        _ => "MAX",
                    };
                    let inner = value.as_object().ok_or_else(|| {
                        ProtocolError::InvalidFilter(format!(
                            "{} orderBy value must be an object",
                            key
                        ))
                    })?;
                    for (field, dir_val) in inner {
                        validate_aggregate_field(model, &field_types, field, agg_fn, key)?;
                        let dir_str = dir_val.as_str().ok_or_else(|| {
                            ProtocolError::InvalidFilter(
                                "orderBy direction must be a string".to_string(),
                            )
                        })?;
                        let dir = parse_order_dir(dir_str)?;
                        let agg_arg = if field == "_all" {
                            Expr::Star
                        } else {
                            let db_col = logical_to_db
                                .get(field.as_str())
                                .cloned()
                                .unwrap_or_else(|| field.clone());
                            Expr::qualified_column(table, db_col)
                        };
                        let agg_expr = aggregate_order(agg_fn, model, field, agg_arg, enum_order);
                        orders.push(GroupByOrderItem::Expr(agg_expr, dir));
                    }
                }
                _ => {
                    let db_col = logical_to_db.get(key).unwrap_or(key);
                    if !by_fields
                        .iter()
                        .any(|field| logical_to_db.get(field).unwrap_or(field) == db_col)
                    {
                        return Err(ProtocolError::InvalidParams(format!(
                            "groupBy orderBy field '{key}' must appear in by"
                        )));
                    }
                    super::validate::ensure_xml_comparable(key, &field_types, "groupBy orderBy")?;
                    let dir_str = value.as_str().ok_or_else(|| {
                        ProtocolError::InvalidFilter(
                            "orderBy direction must be a string".to_string(),
                        )
                    })?;
                    let dir = parse_order_dir(dir_str)?;
                    match field_types
                        .get(key)
                        .filter(|field| !field.is_array && enum_order.ranks(&field.field_type))
                    {
                        Some(field) => orders.push(GroupByOrderItem::Expr(
                            enum_order.sort_key(
                                &field.field_type,
                                Expr::qualified_column(table, db_col.clone()),
                            ),
                            dir,
                        )),
                        None => orders.push(GroupByOrderItem::Column(OrderBy::new(
                            ColumnRef::qualified(table, db_col),
                            dir,
                        ))),
                    }
                }
            }
        }
    }

    Ok(orders)
}

pub(super) fn parse_order_dir(s: &str) -> Result<OrderDir, ProtocolError> {
    match s.to_lowercase().as_str() {
        "asc" => Ok(OrderDir::Asc),
        "desc" => Ok(OrderDir::Desc),
        _ => Err(ProtocolError::InvalidFilter(format!(
            "Invalid order direction: {}",
            s
        ))),
    }
}

fn having_aggregate_fn(key: &str) -> Option<&'static str> {
    match key {
        "_count" => Some("COUNT"),
        "_avg" => Some("AVG"),
        "_sum" => Some("SUM"),
        "_min" => Some("MIN"),
        "_max" => Some("MAX"),
        _ => None,
    }
}

fn validate_aggregate_field(
    model: &ModelIr,
    field_types: &FieldTypeMap,
    field: &str,
    function: &str,
    context: &str,
) -> Result<(), ProtocolError> {
    if function == "COUNT" && field == "_all" {
        return Ok(());
    }
    let column = crate::metadata::resolve_scalar_field(model, field).ok_or_else(|| {
        ProtocolError::InvalidFilter(format!(
            "{context}: model '{}' has no field '{field}'",
            model.logical_name
        ))
    })?;
    if function != "COUNT" {
        super::validate::ensure_xml_comparable(field, field_types, context)?;
    }
    let invalid = match function {
        "SUM" | "AVG" => {
            column.is_array
                || !matches!(column.field_type, ResolvedFieldType::Scalar(kind) if kind.is_numeric())
        }
        "MIN" | "MAX" => !column.has_min_and_max(),
        _ => false,
    };
    if invalid {
        return Err(ProtocolError::InvalidFilter(format!(
            "{context}: {function} does not accept field '{field}'"
        )));
    }
    Ok(())
}

/// A case-insensitive `having` aggregate needs one whose result is text: the
/// `_min` or `_max` of a String field.
fn ensure_aggregate_mode(
    agg_fn: &str,
    aggregate: &str,
    field: &str,
    field_types: &FieldTypeMap,
    operators: &serde_json::Map<String, JsonValue>,
) -> Result<(), ProtocolError> {
    let insensitive = operators
        .get("mode")
        .is_some_and(|mode| mode.as_str() == Some("insensitive"));
    let text_result = matches!(agg_fn, "MIN" | "MAX")
        && field_types
            .get(field)
            .is_some_and(|field| folds_case(&field.field_type));
    if insensitive && !text_result {
        return Err(ProtocolError::InvalidFilter(format!(
            "mode \"insensitive\" is only supported on the _min and _max of String fields, not on {aggregate}.{field}"
        )));
    }
    Ok(())
}

/// The conditions on one aggregate in `having`, each operand converted as a
/// value of the aggregate's result: an integer for `_count` and the `_sum` of
/// integers, a float for the other sums and averages, the field's own type for
/// `_min` and `_max`. Converted by its JSON shape, `"x"` was compared with a
/// number, which SQLite sorts after every number.
///
/// Keep decimal operands exact on servers. SQLite aggregates have no column
/// affinity, so a fractional decimal bound as text would compare as text.
/// Bind whole operands as integers there, including values above 2^53.
fn parse_aggregate_operators(
    agg_fn: &str,
    field: &str,
    aggregate: Expr,
    operators: &serde_json::Map<String, JsonValue>,
    field_types: &FieldTypeMap,
    provider: DatabaseProvider,
) -> Result<Expr, ProtocolError> {
    use ScalarType::{BigInt, Decimal, Float, Float4, Int, SmallInt};

    let field_type = field_types
        .get(field)
        .filter(|field| !field.is_array)
        .map(|field| &field.field_type);
    let result_type = match (agg_fn, field_type) {
        ("COUNT", _) => Some(ResolvedFieldType::Scalar(BigInt)),
        (_, Some(decimal @ ResolvedFieldType::Scalar(Decimal { .. })))
            if provider == DatabaseProvider::Sqlite =>
        {
            return parse_operators(aggregate, operators, Some(decimal), &|value| {
                match json_to_value_field(value, decimal)? {
                    Value::Decimal(number) if number.is_integer() && number.to_i64().is_some() => {
                        Ok(Value::Decimal(number))
                    }
                    Value::Decimal(number) => number.to_f64().map(Value::F64).ok_or_else(|| {
                        ProtocolError::InvalidFilter(format!(
                            "{number} cannot be compared with an aggregate of {field}"
                        ))
                    }),
                    Value::WideDecimal(number) => number.parse().map(Value::F64).map_err(|_| {
                        ProtocolError::InvalidFilter(format!(
                            "{number} cannot be compared with an aggregate of {field}"
                        ))
                    }),
                    other => Ok(other),
                }
            });
        }
        (_, Some(decimal @ ResolvedFieldType::Scalar(Decimal { .. }))) => Some(decimal.clone()),
        ("MIN" | "MAX", Some(field_type)) => Some(field_type.clone()),
        ("SUM", Some(ResolvedFieldType::Scalar(Int | SmallInt | BigInt))) => {
            Some(ResolvedFieldType::Scalar(BigInt))
        }
        (_, Some(ResolvedFieldType::Scalar(Int | SmallInt | BigInt | Float | Float4))) => {
            Some(ResolvedFieldType::Scalar(Float))
        }
        _ => None,
    };
    parse_field_operators(aggregate, operators, result_type.as_ref())
}

fn having_column(table: &str, logical_to_db: &HashMap<String, String>, field: &str) -> Expr {
    if field == "_all" {
        return Expr::Star;
    }
    let db_col = logical_to_db
        .get(field)
        .cloned()
        .unwrap_or_else(|| field.to_string());
    Expr::qualified_column(table, db_col)
}

fn having_operators<'a>(
    value: &'a JsonValue,
    path: &str,
) -> Result<&'a serde_json::Map<String, JsonValue>, ProtocolError> {
    value.as_object().ok_or_else(|| {
        ProtocolError::InvalidFilter(format!("having.{} must be an operator object", path))
    })
}

/// Parse a `having` payload in either accepted shape.
///
/// Aggregate first (`{"_sum": {"views": {"gt": 10}}}`) is Nautilus's own shape;
/// field first (`{"views": {"_sum": {"gt": 10}}}`) is the other spelling in
/// common use. A grouped column may also be filtered directly
/// (`{"role": {"eq": "ADMIN"}}`), which neither aggregate shape can express.
pub(crate) fn parse_having(
    having_value: &JsonValue,
    model: &ModelIr,
    logical_to_db: &HashMap<String, String>,
    by_fields: &[String],
    enum_order: EnumOrder,
    provider: DatabaseProvider,
) -> Result<Expr, ProtocolError> {
    let table = model.db_name.as_str();
    let field_types = crate::metadata::build_field_type_map(model);
    let obj = having_value
        .as_object()
        .ok_or_else(|| ProtocolError::InvalidFilter("having must be an object".to_string()))?;

    let mut conditions = Vec::new();

    for (key, value) in obj {
        if let Some(agg_fn) = having_aggregate_fn(key) {
            let fields_obj = value.as_object().ok_or_else(|| {
                ProtocolError::InvalidFilter(format!("having.{} must be an object", key))
            })?;
            for (field, filter_val) in fields_obj {
                validate_aggregate_field(model, &field_types, field, agg_fn, "having aggregate")?;
                let agg_expr = aggregate_call(
                    agg_fn,
                    model,
                    field,
                    having_column(table, logical_to_db, field),
                    enum_order,
                );
                let operators = having_operators(filter_val, &format!("{}.{}", key, field))?;
                ensure_aggregate_mode(agg_fn, key, field, &field_types, operators)?;
                conditions.push(parse_aggregate_operators(
                    agg_fn,
                    field,
                    agg_expr,
                    operators,
                    &field_types,
                    provider,
                )?);
            }
            continue;
        }

        let inner = value.as_object().ok_or_else(|| {
            ProtocolError::InvalidFilter(format!("having.{} must be an object", key))
        })?;

        let column = having_column(table, logical_to_db, key);
        let mut nested = Vec::new();
        for (inner_key, filter_val) in inner {
            match having_aggregate_fn(inner_key) {
                Some(agg_fn) => {
                    validate_aggregate_field(model, &field_types, key, agg_fn, "having aggregate")?;
                    let agg_expr = aggregate_call(agg_fn, model, key, column.clone(), enum_order);
                    let operators =
                        having_operators(filter_val, &format!("{}.{}", key, inner_key))?;
                    ensure_aggregate_mode(agg_fn, inner_key, key, &field_types, operators)?;
                    nested.push(parse_aggregate_operators(
                        agg_fn,
                        key,
                        agg_expr,
                        operators,
                        &field_types,
                        provider,
                    )?);
                }
                None => {
                    let condition = parse_field_operators(
                        column.clone(),
                        inner,
                        field_types.get(key).map(|field| &field.field_type),
                    )?;
                    let db_col = logical_to_db.get(key).unwrap_or(key);
                    if !by_fields
                        .iter()
                        .any(|field| logical_to_db.get(field).unwrap_or(field) == db_col)
                    {
                        return Err(ProtocolError::InvalidParams(format!(
                            "groupBy having field '{key}' must appear in by"
                        )));
                    }
                    nested.push(condition);
                    break;
                }
            }
        }
        conditions.extend(nested);
    }

    combine_conditions(conditions, BinaryOp::And)
}

pub(crate) fn parse_int(value: &JsonValue, field_name: &str) -> Result<u32, ProtocolError> {
    value
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| {
            ProtocolError::InvalidParams(format!("{} must be a non-negative integer", field_name))
        })
}

pub(super) fn parse_take(value: &JsonValue, field_name: &str) -> Result<i32, ProtocolError> {
    let value = value
        .as_i64()
        .ok_or_else(|| ProtocolError::InvalidParams(format!("{field_name} must be an integer")))?;
    i32::try_from(value)
        .ok()
        .filter(|&value| value != i32::MIN)
        .ok_or_else(|| {
            ProtocolError::InvalidParams(format!(
                "{field_name} must fit in a 32-bit integer, got {value}"
            ))
        })
}
