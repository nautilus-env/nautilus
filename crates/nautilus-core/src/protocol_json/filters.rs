//! The `where` argument: a filter [`Expr`] written as the object the engine
//! parses back into an expression.
//!
//! A binary operator becomes `{ field: { op: value } }`, equality collapses to
//! `{ field: value }`, and `AND` / `OR` become arrays that flatten the nested
//! pairs the builder produced, so an expression built left to right keeps its
//! order on the wire.

use serde_json::{Map as JsonMap, Value as JsonValue};

use super::expressions::{expr_value_to_json, like_operator_and_value, list_expr_to_json_array};
use crate::expr::{LIST_LENGTH_FUNCTION, RelationFilterOp};
use crate::{BinaryOp, Error, Expr, Result, Value};

/// Convert a single Rust filter expression into the engine wire-format `"where"` object.
pub fn where_expr_to_protocol_json(expr: &Expr) -> Result<JsonValue> {
    expr_to_filter_json(expr)
}

pub(super) fn expr_to_filter_json(expr: &Expr) -> Result<JsonValue> {
    if let Some((list, op, items)) = expr.list_element_parts() {
        return list_element_predicate_to_json(list, op, items);
    }
    match expr {
        Expr::Binary {
            left,
            op: BinaryOp::And,
            right,
        } => logical_expr_to_json("AND", left, right),
        Expr::Binary {
            left,
            op: BinaryOp::Or,
            right,
        } => logical_expr_to_json("OR", left, right),
        Expr::Not(inner) => {
            let mut result = JsonMap::new();
            result.insert("NOT".to_string(), expr_to_filter_json(inner)?);
            Ok(JsonValue::Object(result))
        }
        Expr::Relation { op, relation } => {
            relation_predicate_to_json(&relation.field, *op, relation.filter.as_ref())
        }
        Expr::Binary { left, op, right } => field_predicate_to_json(left, op, right),
        Expr::IsNull(inner) => null_predicate_to_json(inner, true),
        Expr::IsNotNull(inner) => null_predicate_to_json(inner, false),
        other => Err(Error::InvalidQuery(format!(
            "query cannot be serialized to engine JSON: unsupported expression {:?}",
            other
        ))),
    }
}

fn relation_predicate_to_json(
    field: &str,
    op: RelationFilterOp,
    filter: &Expr,
) -> Result<JsonValue> {
    let mut relation_spec = JsonMap::with_capacity(1);
    relation_spec.insert(
        match op {
            RelationFilterOp::Some => "some".to_string(),
            RelationFilterOp::None => "none".to_string(),
            RelationFilterOp::Every => "every".to_string(),
        },
        expr_to_filter_json(filter)?,
    );

    let mut result = JsonMap::with_capacity(1);
    result.insert(field.to_string(), JsonValue::Object(relation_spec));
    Ok(JsonValue::Object(result))
}

fn logical_expr_to_json(name: &str, left: &Expr, right: &Expr) -> Result<JsonValue> {
    let mut items =
        Vec::with_capacity(logical_operand_count(name, left) + logical_operand_count(name, right));
    collect_logical_operands(name, left, &mut items)?;
    collect_logical_operands(name, right, &mut items)?;

    let mut result = JsonMap::with_capacity(1);
    result.insert(name.to_string(), JsonValue::Array(items));
    Ok(JsonValue::Object(result))
}

/// Whether `expr` is one wire predicate although it is built as an `AND`, so
/// that flattening the surrounding `AND` keeps it whole.
fn is_list_element_predicate(expr: &Expr) -> bool {
    expr.list_element_parts().is_some()
}

fn logical_operand_count(name: &str, expr: &Expr) -> usize {
    if is_list_element_predicate(expr) {
        return 1;
    }
    match (name, expr) {
        (
            "AND",
            Expr::Binary {
                left,
                op: BinaryOp::And,
                right,
            },
        ) => logical_operand_count(name, left) + logical_operand_count(name, right),
        (
            "OR",
            Expr::Binary {
                left,
                op: BinaryOp::Or,
                right,
            },
        ) => logical_operand_count(name, left) + logical_operand_count(name, right),
        _ => 1,
    }
}

fn collect_logical_operands(name: &str, expr: &Expr, out: &mut Vec<JsonValue>) -> Result<()> {
    if is_list_element_predicate(expr) {
        out.push(expr_to_filter_json(expr)?);
        return Ok(());
    }
    match (name, expr) {
        (
            "AND",
            Expr::Binary {
                left,
                op: BinaryOp::And,
                right,
            },
        ) => {
            collect_logical_operands(name, left, out)?;
            collect_logical_operands(name, right, out)?;
            Ok(())
        }
        (
            "OR",
            Expr::Binary {
                left,
                op: BinaryOp::Or,
                right,
            },
        ) => {
            collect_logical_operands(name, left, out)?;
            collect_logical_operands(name, right, out)?;
            Ok(())
        }
        _ => {
            out.push(expr_to_filter_json(expr)?);
            Ok(())
        }
    }
}

/// A field and one operator of its operator object: `{ field: { op: value } }`.
fn field_operator_json(field: &str, operator: &str, value: JsonValue) -> JsonValue {
    let mut operators = JsonMap::with_capacity(1);
    operators.insert(operator.to_string(), value);
    let mut result = JsonMap::with_capacity(1);
    result.insert(field.to_string(), JsonValue::Object(operators));
    JsonValue::Object(result)
}

fn list_field_name(list: &Expr) -> Result<&str> {
    match list {
        Expr::Column(column) => Ok(column.name()),
        other => Err(Error::InvalidQuery(format!(
            "query cannot be serialized to engine JSON: unsupported list operand {:?}",
            other
        ))),
    }
}

/// `hasEvery` / `hasSome`, from [`Expr::list_has_every`] or
/// [`Expr::list_has_some`], or from the bare array operator.
fn list_element_predicate_to_json(
    list: &Expr,
    op: &BinaryOp,
    items: &[Value],
) -> Result<JsonValue> {
    let operator = match op {
        BinaryOp::ArrayContains => "hasEvery",
        _ => "hasSome",
    };
    Ok(field_operator_json(
        list_field_name(list)?,
        operator,
        JsonValue::Array(items.iter().map(list_element_json).collect()),
    ))
}

/// An element as the wire carries it. The elements of a `SmallInt` list
/// named `int2` for PostgreSQL (`Column::with_array_element_type`) hold the
/// text of a number, and travel as the number.
fn list_element_json(element: &Value) -> JsonValue {
    match element {
        Value::Extension { value, type_name } if type_name == "int2" => value
            .parse::<i64>()
            .map(JsonValue::from)
            .unwrap_or_else(|_| JsonValue::String(value.clone())),
        other => other.to_json_plain(),
    }
}

/// A comparison of [`Expr::list_length`] with zero: `isEmpty`, or the
/// predicate [`Expr::list_has_every`] and [`Expr::list_has_some`] build for no
/// elements.
fn list_length_predicate_to_json(list: &Expr, op: &BinaryOp, right: &Expr) -> Result<JsonValue> {
    let field = list_field_name(list)?;
    if !matches!(right, Expr::Param(Value::I32(0) | Value::I64(0))) {
        return Err(Error::InvalidQuery(format!(
            "query cannot be serialized to engine JSON: a list length compares only with 0, got {:?}",
            right
        )));
    }
    let (operator, value) = match op {
        BinaryOp::Eq => ("isEmpty", JsonValue::Bool(true)),
        BinaryOp::Gt => ("isEmpty", JsonValue::Bool(false)),
        BinaryOp::Ge => ("hasEvery", JsonValue::Array(Vec::new())),
        BinaryOp::Lt => ("hasSome", JsonValue::Array(Vec::new())),
        other => {
            return Err(Error::InvalidQuery(format!(
                "query cannot be serialized to engine JSON: unsupported list length comparison {:?}",
                other
            )));
        }
    };
    Ok(field_operator_json(field, operator, value))
}

fn list_length_operand(expr: &Expr) -> Option<&Expr> {
    match expr {
        Expr::FunctionCall { name, args } if name == LIST_LENGTH_FUNCTION => {
            match args.as_slice() {
                [list] => Some(list),
                _ => None,
            }
        }
        _ => None,
    }
}

fn field_predicate_to_json(left: &Expr, op: &BinaryOp, right: &Expr) -> Result<JsonValue> {
    if let Some(list) = list_length_operand(left) {
        return list_length_predicate_to_json(list, op, right);
    }
    if let (BinaryOp::ArrayContains | BinaryOp::ArrayOverlaps, Expr::Param(Value::Array(items))) =
        (op, right)
    {
        return list_element_predicate_to_json(left, op, items);
    }
    let (column, insensitive) = match left.lowered_operand() {
        Some(operand) => (operand, true),
        None => (left, false),
    };
    let field = match column {
        Expr::Column(column) => column.name().to_string(),
        other => {
            return Err(Error::InvalidQuery(format!(
                "query cannot be serialized to engine JSON: unsupported field operand {:?}",
                other
            )));
        }
    };
    let unfolded;
    let right = if insensitive {
        unfolded = unfolded_operand(right)?;
        &unfolded
    } else {
        right
    };

    let (operator, value) = match op {
        BinaryOp::Eq if insensitive => (Some("eq"), expr_value_to_json(right)?),
        BinaryOp::Eq => (None, expr_value_to_json(right)?),
        BinaryOp::Ne => (Some("ne"), expr_value_to_json(right)?),
        BinaryOp::Lt => (Some("lt"), expr_value_to_json(right)?),
        BinaryOp::Le => (Some("lte"), expr_value_to_json(right)?),
        BinaryOp::Gt => (Some("gt"), expr_value_to_json(right)?),
        BinaryOp::Ge => (Some("gte"), expr_value_to_json(right)?),
        BinaryOp::Like => like_operator_and_value(right, false)?,
        BinaryOp::LikeEscape => like_operator_and_value(right, true)?,
        BinaryOp::In => (Some("in"), list_expr_to_json_array(right)?),
        BinaryOp::NotIn => (Some("notIn"), list_expr_to_json_array(right)?),
        other => {
            return Err(Error::InvalidQuery(format!(
                "query cannot be serialized to engine JSON: unsupported binary op {:?}",
                other
            )));
        }
    };

    let mut result = JsonMap::with_capacity(1);
    match operator {
        None => {
            result.insert(field, value);
        }
        Some(op_name) => {
            let mut operators = JsonMap::with_capacity(2);
            operators.insert(op_name.to_string(), value);
            if insensitive {
                operators.insert(
                    "mode".to_string(),
                    JsonValue::String("insensitive".to_string()),
                );
            }
            result.insert(field, JsonValue::Object(operators));
        }
    }

    Ok(JsonValue::Object(result))
}

/// The operand of a case-insensitive comparison without its `LOWER`: the
/// value, or each value of an `IN` list.
///
/// Both sides have to be folded: a folded column compared with the value as
/// written is not a filter the wire format can express.
fn unfolded_operand(expr: &Expr) -> Result<Expr> {
    let unfold = |item: &Expr| {
        item.lowered_operand().cloned().ok_or_else(|| {
            Error::InvalidQuery(format!(
                "query cannot be serialized to engine JSON: a case-insensitive comparison \
                 needs LOWER on both operands, got {:?}",
                item
            ))
        })
    };
    match expr {
        Expr::List(items) => items
            .iter()
            .map(unfold)
            .collect::<Result<Vec<_>>>()
            .map(Expr::List),
        other => unfold(other),
    }
}

fn null_predicate_to_json(inner: &Expr, is_null: bool) -> Result<JsonValue> {
    let field = match inner {
        Expr::Column(column) => column.name().to_string(),
        other => {
            return Err(Error::InvalidQuery(format!(
                "query cannot be serialized to engine JSON: unsupported null predicate {:?}",
                other
            )));
        }
    };

    let mut operators = JsonMap::with_capacity(1);
    operators.insert("isNull".to_string(), JsonValue::Bool(is_null));

    let mut result = JsonMap::with_capacity(1);
    result.insert(field, JsonValue::Object(operators));
    Ok(JsonValue::Object(result))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::{Column, Select};

    fn filter_json(expr: Expr) -> JsonValue {
        where_expr_to_protocol_json(&expr).expect("filter should serialize")
    }

    #[test]
    fn comparison_membership_and_null_operators_map_to_their_wire_names() {
        let views = || Expr::qualified_column("Entry", "views");

        assert_eq!(
            filter_json(views().eq(Expr::param(1))),
            json!({ "views": 1 })
        );
        assert_eq!(
            filter_json(views().ne(Expr::param(1))),
            json!({ "views": { "ne": 1 } })
        );
        assert_eq!(
            filter_json(views().lt(Expr::param(1))),
            json!({ "views": { "lt": 1 } })
        );
        assert_eq!(
            filter_json(views().le(Expr::param(1))),
            json!({ "views": { "lte": 1 } })
        );
        assert_eq!(
            filter_json(views().gt(Expr::param(1))),
            json!({ "views": { "gt": 1 } })
        );
        assert_eq!(
            filter_json(views().ge(Expr::param(1))),
            json!({ "views": { "gte": 1 } })
        );
        assert_eq!(
            filter_json(views().in_list(vec![Expr::param(1), Expr::param(2)])),
            json!({ "views": { "in": [1, 2] } })
        );
        assert_eq!(
            filter_json(views().not_in_list(vec![Expr::param(1)])),
            json!({ "views": { "notIn": [1] } })
        );
        assert_eq!(
            filter_json(views().is_null()),
            json!({ "views": { "isNull": true } })
        );
        assert_eq!(
            filter_json(views().is_not_null()),
            json!({ "views": { "isNull": false } })
        );
        assert_eq!(
            filter_json(!views().is_null()),
            json!({ "NOT": { "views": { "isNull": true } } })
        );
    }

    #[test]
    fn folded_comparisons_carry_the_insensitive_mode() {
        let email = || Column::<String>::new("User", "email");
        let folded = || Expr::lower(Expr::qualified_column("User", "email"));
        let lowered = |value: &str| Expr::lower(Expr::param(value));

        assert_eq!(
            filter_json(email().eq_ignore_case("A@x.io")),
            json!({ "email": { "eq": "A@x.io", "mode": "insensitive" } })
        );
        assert_eq!(
            filter_json(email().contains_ignore_case("50%")),
            json!({ "email": { "contains": "50%", "mode": "insensitive" } })
        );
        assert_eq!(
            filter_json(email().starts_with_ignore_case("ad")),
            json!({ "email": { "startsWith": "ad", "mode": "insensitive" } })
        );
        assert_eq!(
            filter_json(email().ends_with_ignore_case(".io")),
            json!({ "email": { "endsWith": ".io", "mode": "insensitive" } })
        );
        assert_eq!(
            filter_json(folded().ne(lowered("a"))),
            json!({ "email": { "ne": "a", "mode": "insensitive" } })
        );
        assert_eq!(
            filter_json(folded().ge(lowered("m"))),
            json!({ "email": { "gte": "m", "mode": "insensitive" } })
        );
        assert_eq!(
            filter_json(folded().in_list(vec![lowered("a"), lowered("B")])),
            json!({ "email": { "in": ["a", "B"], "mode": "insensitive" } })
        );
        assert_eq!(
            filter_json(folded().not_in_list(vec![lowered("a")])),
            json!({ "email": { "notIn": ["a"], "mode": "insensitive" } })
        );
        assert_eq!(
            filter_json(email().contains("Rust")),
            json!({ "email": { "contains": "Rust" } })
        );
    }

    #[test]
    fn a_comparison_folded_on_one_side_only_is_rejected() {
        let folded = || Expr::lower(Expr::qualified_column("User", "email"));

        for expr in [
            folded().eq(Expr::param("a")),
            folded().in_list(vec![Expr::lower(Expr::param("a")), Expr::param("b")]),
            Expr::qualified_column("User", "email").eq(Expr::lower(Expr::param("a"))),
        ] {
            assert!(matches!(
                where_expr_to_protocol_json(&expr).expect_err("one folded side is not a mode"),
                Error::InvalidQuery(_)
            ));
        }
    }

    #[test]
    fn list_filters_map_to_their_wire_names() {
        let tags = || Column::<Vec<String>>::new("Post", "tags");
        let words = |items: &[&str]| items.iter().map(|item| item.to_string()).collect();

        assert_eq!(
            filter_json(tags().has("rust".to_string())),
            json!({ "tags": { "hasEvery": ["rust"] } })
        );
        assert_eq!(
            filter_json(tags().has_every(words(&["rust", "go"]))),
            json!({ "tags": { "hasEvery": ["rust", "go"] } })
        );
        assert_eq!(
            filter_json(tags().has_some(words(&["rust", "go"]))),
            json!({ "tags": { "hasSome": ["rust", "go"] } })
        );
        assert_eq!(
            filter_json(tags().has_every(Vec::new())),
            json!({ "tags": { "hasEvery": [] } })
        );
        assert_eq!(
            filter_json(tags().has_some(Vec::new())),
            json!({ "tags": { "hasSome": [] } })
        );
        assert_eq!(
            filter_json(tags().is_empty()),
            json!({ "tags": { "isEmpty": true } })
        );
        assert_eq!(
            filter_json(tags().is_not_empty()),
            json!({ "tags": { "isEmpty": false } })
        );
        assert_eq!(
            filter_json(!tags().has("rust".to_string())),
            json!({ "NOT": { "tags": { "hasEvery": ["rust"] } } })
        );
    }

    #[test]
    fn elements_named_with_their_postgres_type_keep_their_json_type() {
        let ranks = || Column::<Vec<i16>>::new("Player", "ranks").with_array_element_type("int2");
        let codes =
            Column::<Vec<String>>::new("Player", "codes").with_array_element_type("varchar");

        assert!(matches!(
            ranks().has(2).list_element_parts(),
            Some((_, _, [Value::Extension { type_name, .. }])) if type_name == "int2"
        ));
        assert_eq!(
            filter_json(ranks().has_some(vec![2, 3])),
            json!({ "ranks": { "hasSome": [2, 3] } })
        );
        assert_eq!(
            filter_json(codes.has("ab".to_string())),
            json!({ "codes": { "hasEvery": ["ab"] } })
        );
    }

    #[test]
    fn a_list_filter_stays_one_operand_of_the_and_around_it() {
        let tags = || Column::<Vec<String>>::new("Post", "tags");
        let views = Expr::qualified_column("Post", "views").gt(Expr::param(10));

        assert_eq!(
            filter_json(
                views
                    .and(tags().has("rust".to_string()))
                    .and(tags().has_some(vec!["go".to_string()]))
            ),
            json!({
                "AND": [
                    { "views": { "gt": 10 } },
                    { "tags": { "hasEvery": ["rust"] } },
                    { "tags": { "hasSome": ["go"] } }
                ]
            })
        );
    }

    #[test]
    fn list_filters_without_a_wire_form_are_rejected() {
        let tags = Column::<Vec<String>>::new("Post", "tags");
        let length = || Expr::list_length(Expr::qualified_column("Post", "tags"));

        for expr in [
            tags.contained_by(vec!["rust".to_string()]),
            length().eq(Expr::param(2)),
            length().ne(Expr::param(0)),
        ] {
            assert!(matches!(
                where_expr_to_protocol_json(&expr).expect_err("no wire form"),
                Error::InvalidQuery(_)
            ));
        }
    }

    #[test]
    fn nested_or_flattens_into_one_array_in_operand_order() {
        let published = Expr::qualified_column("Entry", "published").eq(Expr::param(true));
        let views = Expr::qualified_column("Entry", "views").gt(Expr::param(10));
        let slug = Expr::qualified_column("Entry", "slug").eq(Expr::param("rust"));

        assert_eq!(
            filter_json(published.or(views).or(slug)),
            json!({
                "OR": [
                    { "published": true },
                    { "views": { "gt": 10 } },
                    { "slug": "rust" }
                ]
            })
        );
    }

    #[test]
    fn unsupported_expression_returns_invalid_query() {
        let expr = Expr::exists(
            Select::from_table("Post")
                .filter(
                    Expr::qualified_column("Post", "user_id")
                        .eq(Expr::qualified_column("User", "id")),
                )
                .build()
                .expect("valid select"),
        );

        let err = where_expr_to_protocol_json(&expr).expect_err("exists is not serializable");
        assert!(matches!(err, Error::InvalidQuery(_)));
    }

    #[test]
    fn relation_predicates_serialize_to_relation_where_objects() {
        let expr = Expr::relation_some(
            "posts",
            "User",
            "Post",
            "user_id",
            "id",
            Column::<String>::new("Post", "title")
                .contains("rust")
                .and(Expr::relation_none(
                    "comments",
                    "Post",
                    "Comment",
                    "post_id",
                    "id",
                    Column::<bool>::new("Comment", "flagged").eq(false),
                )),
        )
        .and(Expr::relation_every(
            "posts",
            "User",
            "Post",
            "user_id",
            "id",
            Column::<bool>::new("Post", "published").eq(true),
        ));

        assert_eq!(
            filter_json(expr),
            json!({
                "AND": [
                    {
                        "posts": {
                            "some": {
                                "AND": [
                                    { "title": { "contains": "rust" } },
                                    { "comments": { "none": { "flagged": false } } }
                                ]
                            }
                        }
                    },
                    {
                        "posts": {
                            "every": {
                                "published": true
                            }
                        }
                    }
                ]
            })
        );
    }
}
