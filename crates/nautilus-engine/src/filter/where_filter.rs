//! The `where` argument: the JSON filter object compiled into an [`Expr`],
//! including the relation predicates that become EXISTS subqueries.

use std::collections::HashMap;

use serde_json::Value as JsonValue;

use nautilus_core::{BinaryOp, Expr, Select, Value};
use nautilus_protocol::ProtocolError;
use nautilus_schema::ir::{ResolvedFieldType, ScalarType};

use super::context::{SchemaContext, relation_filter_context};
use super::types::{FieldTypeMap, FilterFieldType, RelationInfo, RelationMap};
use crate::conversion::{
    compares_list_elements, json_to_value, json_to_value_field, list_element_values,
};

pub(crate) fn parse_where_filter(
    where_value: &JsonValue,
    relations: &RelationMap,
    field_types: &FieldTypeMap,
    schema_context: SchemaContext<'_>,
) -> Result<Expr, ProtocolError> {
    let where_obj = where_value
        .as_object()
        .ok_or_else(|| ProtocolError::InvalidFilter("where must be an object".to_string()))?;

    parse_filter_object(where_obj, relations, field_types, schema_context)
}

pub(super) fn parse_filter_object(
    obj: &serde_json::Map<String, JsonValue>,
    relations: &RelationMap,
    field_types: &FieldTypeMap,
    schema_context: SchemaContext<'_>,
) -> Result<Expr, ProtocolError> {
    if obj.is_empty() {
        return Ok(constant_predicate(true));
    }
    let mut conditions = Vec::new();

    if let Some(and_value) = obj.get("AND") {
        conditions.push(parse_and_operator(
            and_value,
            relations,
            field_types,
            schema_context,
        )?);
    }
    if let Some(or_value) = obj.get("OR") {
        conditions.push(parse_or_operator(
            or_value,
            relations,
            field_types,
            schema_context,
        )?);
    }
    if let Some(not_value) = obj.get("NOT") {
        conditions.push(parse_not_operator(
            not_value,
            relations,
            field_types,
            schema_context,
        )?);
    }

    for (field, value) in obj {
        if matches!(field.as_str(), "AND" | "OR" | "NOT") {
            continue;
        }
        let condition = if let Some(rel_info) = relations.get(field) {
            parse_relation_filter(rel_info, value, schema_context)?
        } else if !field_types.is_empty() && !field_types.contains_key(field) {
            return Err(ProtocolError::InvalidFilter(format!(
                "Unknown field '{field}' in where"
            )));
        } else {
            parse_field_condition(field, value, field_types)?
        };
        conditions.push(condition);
    }

    combine_conditions(conditions, BinaryOp::And)
}

/// The prefix of the alias the child table of a self relation goes by in the
/// subquery of a relation filter; the nesting depth follows it.
const RELATED_TABLE_ALIAS: &str = "nautilus__related";

pub(super) fn parse_relation_filter(
    rel: &RelationInfo,
    value: &JsonValue,
    schema_context: SchemaContext<'_>,
) -> Result<Expr, ProtocolError> {
    let spec = value.as_object().ok_or_else(|| {
        ProtocolError::InvalidFilter(
            "Relation filter must be an object with some/none/every".to_string(),
        )
    })?;
    if let Some(operator) = spec
        .keys()
        .find(|key| !matches!(key.as_str(), "some" | "none" | "every"))
    {
        return Err(ProtocolError::InvalidFilter(format!(
            "Unknown relation filter operator '{operator}'; expected some, none or every"
        )));
    }

    let mut conditions = Vec::new();
    let empty_map = RelationMap::new();
    let empty_field_types = FieldTypeMap::new();
    let child_ctx = relation_filter_context(rel, schema_context)?;
    let child_context = schema_context.within_relation();

    // On a self relation the parent's table is the child's too, so the child
    // table is aliased or the parent key would read the child row's own. The
    // alias carries the depth: a nested self relation, built first, refers to
    // these rows by it and must not shadow it with its own.
    let alias = (rel.target_table.name == rel.parent_table)
        .then(|| format!("{RELATED_TABLE_ALIAS}{}", child_context.relation_depth()));
    let child_table = alias.as_deref().unwrap_or(rel.target_table.as_str());

    // An implicit many-to-many keeps its links in a table of its own, joined
    // in to reach the parent key; every other relation reads the parent key
    // straight off the child row.
    let join_cond = || rel.correlate_child(child_table);

    let subquery_over = |predicate: Expr| -> Result<Select, ProtocolError> {
        let mut builder = Select::from_table(&rel.target_table);
        if let Some(alias) = &alias {
            builder = builder.table_alias(alias.clone());
        }
        if let Some(via) = &rel.via {
            builder = builder.inner_join(
                via.table.clone(),
                Expr::qualified_column(&via.table.name, &via.child_column)
                    .eq(Expr::qualified_column(child_table, &rel.fk_db)),
                Vec::new(),
            );
        }
        builder
            .filter(predicate)
            .build()
            .map_err(|e| ProtocolError::QueryPlanning(e.to_string()))
    };

    let parse_child_filter = |child_value: &JsonValue| -> Result<Expr, ProtocolError> {
        if let Some(child_ctx) = child_ctx.as_ref() {
            let parsed = parse_where_filter(
                child_value,
                child_ctx.relations.as_ref(),
                child_ctx.field_types.as_ref(),
                child_context,
            )?;
            let mut qualified = qualify_filter_columns(
                parsed,
                rel.target_table.as_str(),
                child_ctx.logical_to_db.as_ref(),
            );
            if let Some(alias) = &alias {
                qualified.requalify_table(rel.target_table.as_str(), alias);
            }
            Ok(qualified)
        } else {
            parse_where_filter(
                child_value,
                &empty_map,
                &empty_field_types,
                SchemaContext::none(),
            )
        }
    };

    if let Some(some_val) = spec.get("some") {
        let child_filter = parse_child_filter(some_val)?;
        conditions.push(Expr::exists(subquery_over(join_cond().and(child_filter))?));
    }

    if let Some(none_val) = spec.get("none") {
        let child_filter = parse_child_filter(none_val)?;
        conditions.push(Expr::not_exists(subquery_over(
            join_cond().and(child_filter),
        )?));
    }

    if let Some(every_val) = spec.get("every") {
        let child_filter = parse_child_filter(every_val)?;
        let matches = Expr::coalesce(vec![child_filter, Expr::param(false)]);
        conditions.push(Expr::not_exists(subquery_over(join_cond().and(!matches))?));
    }

    if conditions.is_empty() {
        return Err(ProtocolError::InvalidFilter(
            "Relation filter must have at least one of: some, none, every".to_string(),
        ));
    }

    combine_conditions(conditions, BinaryOp::And)
}

pub(super) fn parse_field_condition(
    field: &str,
    value: &JsonValue,
    field_types: &FieldTypeMap,
) -> Result<Expr, ProtocolError> {
    let field_expr = Expr::column(field);
    let metadata = field_types.get(field);
    if let Some(list) = metadata.filter(|field| field.is_array) {
        return parse_list_condition(field, field_expr, value, list);
    }
    let field_type = metadata.map(|field| &field.field_type);

    if let Some(operator_obj) = value.as_object() {
        parse_field_operators(field_expr, operator_obj, field_type)
    } else if value.is_null() {
        Ok(field_expr.is_null())
    } else if is_json_field(field_type) {
        Ok(json_equals(field_expr, value))
    } else {
        if matches!(field_type, Some(ResolvedFieldType::Scalar(ScalarType::Xml))) {
            return Err(ProtocolError::InvalidFilter(format!(
                "Xml field '{}' only supports null checks",
                field
            )));
        }
        let converted = match field_type {
            Some(ft) => json_to_value_field(value, ft)?,
            None => json_to_value(value)?,
        };
        let value_expr = Expr::Param(converted);
        Ok(field_expr.eq(value_expr))
    }
}

const LIST_OPERATORS: &str = "has, hasEvery, hasSome, isEmpty";

fn json_equals(column: Expr, value: &JsonValue) -> Expr {
    Expr::function_call(
        nautilus_core::expr::JSON_EQUAL_FUNCTION,
        vec![column, Expr::Param(Value::Json(value.clone()))],
    )
}

fn is_json_field(field_type: Option<&ResolvedFieldType>) -> bool {
    matches!(
        field_type,
        Some(ResolvedFieldType::Scalar(
            ScalarType::Json | ScalarType::Jsonb
        ))
    )
}

/// The filter of a list field: an object of the list operators `has`,
/// `hasEvery`, `hasSome` and `isEmpty`, all of which have to hold.
///
/// A list never written is NULL in the database and every client reads it
/// back as an empty list, so the operators treat it as one: it is empty, it
/// has no element, and the negation of `has` holds for it.
fn parse_list_condition(
    field: &str,
    field_expr: Expr,
    value: &JsonValue,
    list: &FilterFieldType,
) -> Result<Expr, ProtocolError> {
    let operators = value.as_object().ok_or_else(|| {
        ProtocolError::InvalidFilter(format!(
            "List field '{field}' takes an object of the list operators {LIST_OPERATORS}"
        ))
    })?;
    let elements = |operator: &str, operand: &[JsonValue]| {
        if !compares_list_elements(&list.field_type) {
            return Err(ProtocolError::InvalidFilter(format!(
                "'{operator}' cannot compare the elements of list field '{field}'; it takes only isEmpty"
            )));
        }
        list_element_values(
            operand,
            &list.field_type,
            list.stored_as_json,
            operator,
            field,
        )
    };

    let mut conditions = Vec::with_capacity(operators.len());
    for (operator, operand) in operators {
        let condition = match operator.as_str() {
            "has" => Expr::list_has_every(
                field_expr.clone(),
                elements(operator, std::slice::from_ref(operand))?,
            ),
            "hasEvery" | "hasSome" => {
                let items = operand.as_array().ok_or_else(|| {
                    ProtocolError::InvalidFilter(format!("{operator} value must be an array"))
                })?;
                let items = elements(operator, items)?;
                if operator == "hasEvery" {
                    Expr::list_has_every(field_expr.clone(), items)
                } else {
                    Expr::list_has_some(field_expr.clone(), items)
                }
            }
            "isEmpty" => {
                let is_empty = operand.as_bool().ok_or_else(|| {
                    ProtocolError::InvalidFilter("isEmpty value must be a boolean".to_string())
                })?;
                let length = Expr::list_length(field_expr.clone());
                if is_empty {
                    length.eq(Expr::param(0))
                } else {
                    length.gt(Expr::param(0))
                }
            }
            other => {
                return Err(ProtocolError::InvalidFilter(format!(
                    "Unknown operator '{other}' for list field '{field}'; lists take {LIST_OPERATORS}"
                )));
            }
        };
        conditions.push(condition);
    }

    if conditions.is_empty() {
        return Err(ProtocolError::InvalidFilter(
            "No valid operators found".to_string(),
        ));
    }
    combine_conditions(conditions, BinaryOp::And)
}

/// A predicate with a constant truth value, used where a filter degenerates to
/// "matches nothing" (an empty `in` list) or "matches everything" (an empty
/// `notIn` list).
///
/// Rendered through bound parameters rather than a SQL literal so every dialect
/// sees a typed comparison it can plan.
fn constant_predicate(truth: bool) -> Expr {
    Expr::Param(Value::I32(1)).eq(Expr::Param(Value::I32(i32::from(truth))))
}

/// Escape the LIKE metacharacters in a literal substring search term.
///
/// `contains` / `startsWith` / `endsWith` take literal text, so a `%` or `_` a
/// user typed must match itself instead of acting as a wildcard. The escape
/// character is `\`, made explicit by [`Expr::like_escape`].
fn escape_like_term(term: &str) -> String {
    let mut out = String::with_capacity(term.len());
    for c in term.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Whether the operators of a field compare text without regard to case, from
/// its `mode`: `"default"` (or no `mode`) leaves the comparison to the
/// database, `"insensitive"` folds both sides with `LOWER`.
///
/// An unknown field type (no schema to check against) accepts either mode.
fn case_insensitive_mode(
    operators: &serde_json::Map<String, JsonValue>,
    field_type: Option<&ResolvedFieldType>,
) -> Result<bool, ProtocolError> {
    let insensitive = match operators.get("mode") {
        None => return Ok(false),
        Some(JsonValue::String(mode)) if mode == "default" => false,
        Some(JsonValue::String(mode)) if mode == "insensitive" => true,
        Some(other) => {
            return Err(ProtocolError::InvalidFilter(format!(
                "mode must be \"default\" or \"insensitive\", got {other}"
            )));
        }
    };
    if insensitive && field_type.is_some_and(|field_type| !folds_case(field_type)) {
        return Err(ProtocolError::InvalidFilter(
            "mode \"insensitive\" is only supported on String fields".to_string(),
        ));
    }
    Ok(insensitive)
}

/// The field types a case-insensitive filter applies to; see
/// [`ScalarType::folds_case`].
pub(super) fn folds_case(field_type: &ResolvedFieldType) -> bool {
    matches!(field_type, ResolvedFieldType::Scalar(scalar) if scalar.folds_case())
}

pub(super) fn parse_field_operators(
    field_expr: Expr,
    operators: &serde_json::Map<String, JsonValue>,
    field_type: Option<&ResolvedFieldType>,
) -> Result<Expr, ProtocolError> {
    parse_operators(
        field_expr,
        operators,
        field_type,
        &|value| match field_type {
            Some(field_type) => json_to_value_field(value, field_type),
            None => json_to_value(value),
        },
    )
}

/// [`parse_field_operators`] with the operands converted by `convert`, for a
/// comparison whose operands bind otherwise than values of `field_type`.
pub(super) fn parse_operators(
    field_expr: Expr,
    operators: &serde_json::Map<String, JsonValue>,
    field_type: Option<&ResolvedFieldType>,
    convert: &dyn Fn(&JsonValue) -> Result<Value, ProtocolError>,
) -> Result<Expr, ProtocolError> {
    let mut conditions = Vec::new();
    let insensitive = case_insensitive_mode(operators, field_type)?;

    let fold = |expr: Expr| {
        if insensitive { Expr::lower(expr) } else { expr }
    };
    let compared = fold(field_expr.clone());
    let pattern_column = || match field_type {
        Some(ResolvedFieldType::Scalar(ScalarType::Ltree)) => {
            Expr::function_call("ltree2text", vec![compared.clone()])
        }
        Some(ResolvedFieldType::Scalar(ScalarType::Char { .. })) => {
            Expr::function_call("RTRIM", vec![compared.clone()])
        }
        _ => compared.clone(),
    };
    let operand = |v: &JsonValue| convert(v).map(|value| fold(Expr::Param(value)));
    let pattern = |pattern: String| fold(Expr::Param(Value::String(pattern)));

    for (op, value) in operators {
        let op = if op == "equals" { "eq" } else { op.as_str() };
        if op == "mode" {
            continue;
        }
        if matches!(field_type, Some(ResolvedFieldType::Scalar(ScalarType::Xml)))
            && !matches!(op, "isNull" | "isNotNull")
            && !(value.is_null() && matches!(op, "eq" | "ne" | "not"))
        {
            return Err(ProtocolError::InvalidFilter(format!(
                "Operator '{}' is not supported for Xml fields; use null checks",
                op
            )));
        }
        if is_opaque_postgres_scalar_field(field_type)
            && !matches!(op, "eq" | "ne" | "not" | "isNull" | "isNotNull")
        {
            let message = if is_vector_field(field_type) {
                format!(
                    "Operator '{}' is not supported for Vector fields; use equality/null filters or vector similarity search",
                    op
                )
            } else {
                format!(
                    "Operator '{}' is not supported for this field type; use equality/null filters",
                    op
                )
            };
            return Err(ProtocolError::InvalidFilter(message.to_string()));
        }
        if matches!(op, "contains" | "startsWith" | "endsWith" | "like")
            && field_type.is_some_and(|field_type| !matches_patterns(field_type))
        {
            return Err(ProtocolError::InvalidFilter(format!(
                "Operator '{op}' is only supported on String fields"
            )));
        }
        if let Some(variants) = field_type
            .zip(value.as_str())
            .and_then(|(field_type, bound)| {
                super::enum_order::variants_in_range(field_type, op, bound)
            })
        {
            conditions.push(enum_range(&field_expr, &compared, variants, &operand)?);
            continue;
        }

        let condition = match op {
            // SQL equality against NULL is never true, so the null operand of
            // `eq` / `ne` / `not` has to become an IS [NOT] NULL test instead.
            "eq" if value.is_null() => field_expr.clone().is_null(),
            "ne" | "not" if value.is_null() => field_expr.clone().is_not_null(),
            "eq" if is_json_field(field_type) => json_equals(field_expr.clone(), value),
            "ne" | "not" if is_json_field(field_type) => !json_equals(field_expr.clone(), value),
            "eq" => compared.clone().eq(operand(value)?),
            "ne" | "not" => compared.clone().ne(operand(value)?),
            "gt" => compared.clone().gt(operand(value)?),
            "gte" => compared.clone().ge(operand(value)?),
            "lt" => compared.clone().lt(operand(value)?),
            "lte" => compared.clone().le(operand(value)?),
            "contains" => {
                let s = value.as_str().ok_or_else(|| {
                    ProtocolError::InvalidFilter("contains value must be a string".to_string())
                })?;
                pattern_column().like_escape(pattern(format!("%{}%", escape_like_term(s))))
            }
            "startsWith" => {
                let s = value.as_str().ok_or_else(|| {
                    ProtocolError::InvalidFilter("startsWith value must be a string".to_string())
                })?;
                pattern_column().like_escape(pattern(format!("{}%", escape_like_term(s))))
            }
            "endsWith" => {
                let s = value.as_str().ok_or_else(|| {
                    ProtocolError::InvalidFilter("endsWith value must be a string".to_string())
                })?;
                pattern_column().like_escape(pattern(format!("%{}", escape_like_term(s))))
            }
            "like" => {
                let s = value.as_str().ok_or_else(|| {
                    ProtocolError::InvalidFilter("like value must be a string".to_string())
                })?;
                pattern_column().like_escape(pattern(s.to_string()))
            }
            "isNull" => {
                let is_null = value.as_bool().ok_or_else(|| {
                    ProtocolError::InvalidFilter("isNull value must be a boolean".to_string())
                })?;
                if is_null {
                    field_expr.clone().is_null()
                } else {
                    field_expr.clone().is_not_null()
                }
            }
            "isNotNull" => {
                let is_not_null = value.as_bool().ok_or_else(|| {
                    ProtocolError::InvalidFilter("isNotNull value must be a boolean".to_string())
                })?;
                if is_not_null {
                    field_expr.clone().is_not_null()
                } else {
                    field_expr.clone().is_null()
                }
            }
            "in" | "notIn" => {
                let arr = value.as_array().ok_or_else(|| {
                    ProtocolError::InvalidFilter(format!("{op} value must be an array"))
                })?;
                let mut has_null = false;
                let mut values = Vec::with_capacity(arr.len());
                for item in arr {
                    if item.is_null() {
                        has_null = true;
                    } else {
                        values.push(operand(item)?);
                    }
                }
                let negated = op == "notIn";
                if values.is_empty() {
                    if !has_null {
                        constant_predicate(negated)
                    } else if negated {
                        field_expr.clone().is_not_null()
                    } else {
                        field_expr.clone().is_null()
                    }
                } else if negated {
                    let not_in = compared.clone().not_in_list(values);
                    if has_null {
                        not_in.and(field_expr.clone().is_not_null())
                    } else {
                        not_in
                    }
                } else {
                    let in_list = compared.clone().in_list(values);
                    if has_null {
                        in_list.or(field_expr.clone().is_null())
                    } else {
                        in_list
                    }
                }
            }
            _ => {
                return Err(ProtocolError::InvalidFilter(format!(
                    "Unknown operator: {}",
                    op
                )));
            }
        };

        conditions.push(condition);
    }

    if conditions.is_empty() {
        return Err(ProtocolError::InvalidFilter(
            "No valid operators found".to_string(),
        ));
    }

    combine_conditions(conditions, BinaryOp::And)
}

/// A range operator on an enum, as the list of the variants it keeps: a
/// comparison would follow the text of the labels on SQLite and MySQL rather
/// than their declaration. The value of a NULL column stays unknown, as it is
/// for a comparison, also when no variant is in range.
fn enum_range(
    field_expr: &Expr,
    compared: &Expr,
    variants: &[String],
    operand: &dyn Fn(&JsonValue) -> Result<Expr, ProtocolError>,
) -> Result<Expr, ProtocolError> {
    if variants.is_empty() {
        return Ok(Expr::case_when(
            field_expr.clone().is_not_null(),
            constant_predicate(false),
        ));
    }
    let values = variants
        .iter()
        .map(|variant| operand(&JsonValue::String(variant.clone())))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(compared.clone().in_list(values))
}

/// The field types the pattern operators (`contains`, `startsWith`,
/// `endsWith`, `like`) apply to: the text scalars and `Ltree`, matched as
/// text. On any other column SQLite and MySQL matched the text the database
/// spells the value with, such as an enum's `@map` label, and PostgreSQL
/// failed.
fn matches_patterns(field_type: &ResolvedFieldType) -> bool {
    folds_case(field_type) || matches!(field_type, ResolvedFieldType::Scalar(ScalarType::Ltree))
}

fn is_opaque_postgres_scalar_field(field_type: Option<&ResolvedFieldType>) -> bool {
    matches!(field_type, Some(ResolvedFieldType::Scalar(s)) if s.is_vector() || s.is_postgis())
}

fn is_vector_field(field_type: Option<&ResolvedFieldType>) -> bool {
    matches!(field_type, Some(ResolvedFieldType::Scalar(s)) if s.is_vector())
}

pub(super) fn parse_and_operator(
    value: &JsonValue,
    relations: &RelationMap,
    field_types: &FieldTypeMap,
    schema_context: SchemaContext<'_>,
) -> Result<Expr, ProtocolError> {
    parse_boolean_operator(
        "AND",
        BinaryOp::And,
        value,
        relations,
        field_types,
        schema_context,
    )
}

pub(super) fn parse_or_operator(
    value: &JsonValue,
    relations: &RelationMap,
    field_types: &FieldTypeMap,
    schema_context: SchemaContext<'_>,
) -> Result<Expr, ProtocolError> {
    parse_boolean_operator(
        "OR",
        BinaryOp::Or,
        value,
        relations,
        field_types,
        schema_context,
    )
}

fn parse_boolean_operator(
    name: &str,
    operator: BinaryOp,
    value: &JsonValue,
    relations: &RelationMap,
    field_types: &FieldTypeMap,
    schema_context: SchemaContext<'_>,
) -> Result<Expr, ProtocolError> {
    if let Some(obj) = value.as_object() {
        return parse_filter_object(obj, relations, field_types, schema_context);
    }
    let arr = value.as_array().ok_or_else(|| {
        ProtocolError::InvalidFilter(format!("{name} must be an object or array"))
    })?;

    if arr.is_empty() {
        return Err(ProtocolError::InvalidFilter(format!(
            "{name} array cannot be empty"
        )));
    }

    let mut conditions = Vec::with_capacity(arr.len());
    for item in arr {
        let obj = item.as_object().ok_or_else(|| {
            ProtocolError::InvalidFilter(format!("{name} array items must be objects"))
        })?;
        conditions.push(parse_filter_object(
            obj,
            relations,
            field_types,
            schema_context,
        )?);
    }

    combine_conditions(conditions, operator)
}

pub(super) fn parse_not_operator(
    value: &JsonValue,
    relations: &RelationMap,
    field_types: &FieldTypeMap,
    schema_context: SchemaContext<'_>,
) -> Result<Expr, ProtocolError> {
    if let Some(obj) = value.as_object() {
        let inner = parse_filter_object(obj, relations, field_types, schema_context)?;
        Ok(!inner)
    } else if let Some(arr) = value.as_array() {
        if arr.is_empty() {
            return Err(ProtocolError::InvalidFilter(
                "NOT array cannot be empty".to_string(),
            ));
        }

        let mut conditions = Vec::new();
        for item in arr {
            let obj = item.as_object().ok_or_else(|| {
                ProtocolError::InvalidFilter("NOT array items must be objects".to_string())
            })?;
            conditions.push(parse_filter_object(
                obj,
                relations,
                field_types,
                schema_context,
            )?);
        }

        let combined = combine_conditions(conditions, BinaryOp::And)?;
        Ok(!combined)
    } else {
        Err(ProtocolError::InvalidFilter(
            "NOT must be an object or array".to_string(),
        ))
    }
}

pub(super) fn combine_conditions(
    conditions: Vec<Expr>,
    op: BinaryOp,
) -> Result<Expr, ProtocolError> {
    let combine = match op {
        BinaryOp::And => Expr::and,
        BinaryOp::Or => Expr::or,
        _ => unreachable!("combine_conditions only supports And/Or"),
    };
    balanced_conditions(conditions.into_iter(), combine)
        .ok_or_else(|| ProtocolError::InvalidFilter("Cannot combine empty conditions".to_string()))
}

/// Combine an ordered list of AND or OR terms with logarithmic expression depth.
pub(crate) fn balanced_conditions(
    mut terms: impl ExactSizeIterator<Item = Expr>,
    combine: fn(Expr, Expr) -> Expr,
) -> Option<Expr> {
    fn join(
        terms: &mut impl Iterator<Item = Expr>,
        count: usize,
        combine: fn(Expr, Expr) -> Expr,
    ) -> Expr {
        if count == 1 {
            return terms.next().expect("exact-size iterator has another term");
        }
        let midpoint = count.div_ceil(2);
        let left = join(terms, midpoint, combine);
        let right = join(terms, count - midpoint, combine);
        combine(left, right)
    }

    let count = terms.len();
    (count != 0).then(|| join(&mut terms, count, combine))
}

pub(crate) fn qualify_filter_columns(
    expr: Expr,
    table: &str,
    logical_to_db: &HashMap<String, String>,
) -> Expr {
    match expr {
        Expr::Column(column) if column.table().is_none() => {
            let db_col = logical_to_db
                .get(column.name())
                .map_or(column.name(), String::as_str);
            Expr::qualified_column(table, db_col)
        }
        Expr::CompositeField { .. } => expr,
        Expr::Binary { left, op, right } => Expr::Binary {
            left: Box::new(qualify_filter_columns(*left, table, logical_to_db)),
            op,
            right: Box::new(qualify_filter_columns(*right, table, logical_to_db)),
        },
        Expr::Not(inner) => Expr::Not(Box::new(qualify_filter_columns(
            *inner,
            table,
            logical_to_db,
        ))),
        Expr::IsNull(inner) => Expr::IsNull(Box::new(qualify_filter_columns(
            *inner,
            table,
            logical_to_db,
        ))),
        Expr::IsNotNull(inner) => Expr::IsNotNull(Box::new(qualify_filter_columns(
            *inner,
            table,
            logical_to_db,
        ))),
        Expr::Filter { expr, predicate } => Expr::Filter {
            expr: Box::new(qualify_filter_columns(*expr, table, logical_to_db)),
            predicate: Box::new(qualify_filter_columns(*predicate, table, logical_to_db)),
        },
        Expr::FunctionCall { name, args } => Expr::FunctionCall {
            name,
            args: args
                .into_iter()
                .map(|a| qualify_filter_columns(a, table, logical_to_db))
                .collect(),
        },
        other => other,
    }
}
