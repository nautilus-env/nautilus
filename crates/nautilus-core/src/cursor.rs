//! Cursor predicate builder for stable pagination.

use std::collections::HashMap;

use crate::error::{Error, Result};
use crate::{ColumnRef, Expr, OrderBy, OrderByItem, OrderDir, Select, Value};

/// Build an inclusive cursor predicate for stable forward or backward pagination.
///
/// `pk_fields` is an ordered slice of `(cursor_map_key, column)` pairs
/// matching the primary-key field order of the model:
///
/// - `cursor_map_key` is the key the caller uses in the cursor `HashMap`
///   (typically the snake_case logical field name, e.g. `"id"`, `"user_id"`).
/// - `column` is the primary-key column the predicate compares.
///
/// # Semantics
///
/// | `backward` | predicate style |
/// |---|---|
/// | `false` (forward) | `pk >= cursor_val` (single) / row-value expansion with `>=` on last field |
/// | `true` (backward) | `pk <= cursor_val` (single) / row-value expansion with `<=` on last field |
///
/// The cursor record is always included in the result set.
///
/// ## Composite PK expansion
///
/// For a 2-field PK `(a, b)` in forward direction, the generated predicate is:
/// ```text
/// (a > v1) OR (a = v1 AND b >= v2)
/// ```
/// This avoids tuple syntax `(a, b) >= (v1, v2)`, which is not universally
/// supported.
///
/// # Errors
///
/// Returns [`Error::InvalidQuery`] unless `cursor` contains exactly the
/// primary-key fields, each with a non-null value.
pub fn build_cursor_predicate(
    pk_fields: &[(&str, ColumnRef)],
    cursor: &HashMap<String, Value>,
    backward: bool,
) -> Result<Expr> {
    if pk_fields.is_empty() {
        return Err(Error::InvalidQuery(
            "build_cursor_predicate: pk_fields must not be empty".to_string(),
        ));
    }
    validate_cursor(pk_fields, cursor)?;
    Ok(build_cursor_recursive(pk_fields, cursor, backward, 0))
}

fn validate_cursor(pk_fields: &[(&str, ColumnRef)], cursor: &HashMap<String, Value>) -> Result<()> {
    for (name, _) in pk_fields {
        match cursor.get(*name) {
            None => {
                return Err(Error::InvalidQuery(format!(
                    "cursor missing required primary-key field '{name}'"
                )));
            }
            Some(Value::Null | Value::TypedNull(_)) => {
                return Err(Error::InvalidQuery(format!(
                    "cursor field '{name}' cannot be null"
                )));
            }
            Some(_) => {}
        }
    }
    if cursor.len() != pk_fields.len() {
        return Err(Error::InvalidQuery(
            "cursor must contain only primary-key fields".into(),
        ));
    }
    Ok(())
}

fn build_cursor_recursive(
    pk_fields: &[(&str, ColumnRef)],
    cursor: &HashMap<String, Value>,
    backward: bool,
    index: usize,
) -> Expr {
    let (map_key, col_ref) = &pk_fields[index];

    let val = cursor[*map_key].clone();

    let col = Expr::Column(col_ref.clone());
    let param = Expr::param(val);

    if index == pk_fields.len() - 1 {
        if backward {
            col.le(param)
        } else {
            col.ge(param)
        }
    } else {
        let strict = if backward {
            col.clone().lt(param.clone())
        } else {
            col.clone().gt(param.clone())
        };
        let eq_and_rest = col.eq(param).and(build_cursor_recursive(
            pk_fields,
            cursor,
            backward,
            index + 1,
        ));
        strict.or(eq_and_rest)
    }
}

/// Bound a select at an inclusive cursor in its actual sort order and append
/// any missing primary-key columns after the caller's sort terms.
///
/// The sort directions in `select` are already reversed for a backward page.
/// A non-key sort looks up the cursor row within the same SQL statement, among
/// the rows of the select's function when it reads from one.
pub fn apply_ordered_cursor(
    select: &mut Select,
    pk_fields: &[(&str, ColumnRef)],
    cursor: &HashMap<String, Value>,
    backward: bool,
    nulls_first_ascending: bool,
) -> Result<()> {
    if pk_fields.is_empty() {
        return Err(Error::InvalidQuery("cursor requires a primary key".into()));
    }

    validate_cursor(pk_fields, cursor)?;
    let keys = pk_fields
        .iter()
        .map(|(key, column)| (column, &cursor[*key]))
        .collect::<Vec<_>>();

    if select.order_by_items.is_empty() {
        select
            .order_by_items
            .extend(select.order_by.iter().cloned().map(OrderByItem::Column));
        select.order_by_items.extend(
            select
                .order_by_exprs
                .iter()
                .cloned()
                .map(|(expr, direction)| OrderByItem::Expr(expr, direction)),
        );
    }

    let default_direction = if backward {
        OrderDir::Desc
    } else {
        OrderDir::Asc
    };
    for (column, _) in &keys {
        if !select
            .order_by
            .iter()
            .any(|order| order.column.name() == column.name())
        {
            let order = OrderBy::new((*column).clone(), default_direction);
            select.order_by.push(order.clone());
            select.order_by_items.push(OrderByItem::Column(order));
        }
    }

    let table = select.table_alias.as_deref().unwrap_or(&select.table.name);
    let anchor = if table == "nautilus__cursor" {
        "nautilus__cursor_row"
    } else {
        "nautilus__cursor"
    };
    let mut needs_anchor = false;
    let mut boundary = None;
    for item in select.order_by_items.iter().rev() {
        let (row, anchor_value, direction, nullable) = match item {
            OrderByItem::Column(order) => {
                let column = order.column.name();
                let row = Expr::qualified_column(order.column.table().unwrap_or(table), column);
                let value = keys.iter().find(|(key, _)| key.name() == column);
                if let Some((_, value)) = value {
                    (row, Expr::param((*value).clone()), order.direction, false)
                } else {
                    (
                        row,
                        Expr::qualified_column(anchor, column),
                        order.direction,
                        true,
                    )
                }
            }
            OrderByItem::Expr(expr, direction) => {
                let mut anchor_expr = expr.clone();
                anchor_expr.requalify_table(table, anchor);
                (expr.clone(), anchor_expr, *direction, true)
            }
        };
        needs_anchor |= nullable;
        if boundary.is_none() && !nullable {
            boundary = Some(if direction == OrderDir::Asc {
                row.ge(anchor_value)
            } else {
                row.le(anchor_value)
            });
            continue;
        }
        let after = if direction == OrderDir::Asc {
            row.clone().gt(anchor_value.clone())
        } else {
            row.clone().lt(anchor_value.clone())
        };
        let equals = row.clone().eq(anchor_value.clone());
        let (after, equals) = if nullable {
            let nulls_first = (direction == OrderDir::Asc) == nulls_first_ascending;
            let after_null = if nulls_first {
                row.clone()
                    .is_not_null()
                    .and(anchor_value.clone().is_null())
            } else {
                row.clone()
                    .is_null()
                    .and(anchor_value.clone().is_not_null())
            };
            (
                after.or(after_null),
                equals.or(row.is_null().and(anchor_value.is_null())),
            )
        } else {
            (after, equals)
        };
        boundary = Some(after.or(match boundary {
            Some(rest) => equals.and(rest),
            None => equals,
        }));
    }

    let boundary = boundary.expect("the ordering contains the primary key");
    let predicate = if needs_anchor {
        let anchor_key = keys
            .into_iter()
            .map(|(column, value)| {
                Expr::qualified_column(anchor, column.name()).eq(Expr::param(value.clone()))
            })
            .reduce(Expr::and)
            .expect("the cursor has a primary key");
        let mut anchor_select = Select::from_table(&select.table)
            .table_alias(anchor)
            .filter(anchor_key.and(boundary));
        if let Some(source) = &select.source {
            anchor_select = anchor_select.from_function(source.clone());
        }
        Expr::exists(anchor_select.build()?)
    } else {
        boundary
    };
    select.filter = Some(match select.filter.take() {
        Some(filter) => filter.and(predicate),
        None => predicate,
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Value;

    fn map(pairs: &[(&str, Value)]) -> HashMap<String, Value> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    }

    #[test]
    fn single_field_forward() {
        let cursor = map(&[("id", Value::I32(5))]);
        let pred = build_cursor_predicate(
            &[("id", ColumnRef::from_static("users", "id"))],
            &cursor,
            false,
        )
        .unwrap();
        assert!(matches!(
            pred,
            crate::Expr::Binary {
                op: crate::BinaryOp::Ge,
                ..
            }
        ));
    }

    #[test]
    fn single_field_backward() {
        let cursor = map(&[("id", Value::I32(5))]);
        let pred = build_cursor_predicate(
            &[("id", ColumnRef::from_static("users", "id"))],
            &cursor,
            true,
        )
        .unwrap();
        assert!(matches!(
            pred,
            crate::Expr::Binary {
                op: crate::BinaryOp::Le,
                ..
            }
        ));
    }

    #[test]
    fn composite_forward() {
        let cursor = map(&[("user_id", Value::I32(2)), ("post_id", Value::I32(10))]);
        let pred = build_cursor_predicate(
            &[
                ("user_id", ColumnRef::from_static("posts", "user_id")),
                ("post_id", ColumnRef::from_static("posts", "post_id")),
            ],
            &cursor,
            false,
        )
        .unwrap();
        assert!(matches!(
            pred,
            crate::Expr::Binary {
                op: crate::BinaryOp::Or,
                ..
            }
        ));
    }

    #[test]
    fn missing_key_returns_error() {
        let cursor = map(&[("id", Value::I32(5))]);
        let result = build_cursor_predicate(
            &[("missing_field", ColumnRef::from_static("t", "c"))],
            &cursor,
            false,
        );
        assert!(result.is_err());
    }

    #[test]
    fn empty_pk_fields_returns_error() {
        let cursor = map(&[("id", Value::I32(5))]);
        let result = build_cursor_predicate(&[], &cursor, false);
        assert!(result.is_err());
    }
}
