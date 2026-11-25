//! Relation counts: the `_count` column of a read and the subquery an
//! `orderBy` on a relation count sorts by.
//!
//! Each count is a correlated `SELECT COUNT(*)` over the children of one
//! to-many relation, so a read stays one statement: the counts are computed
//! for the rows it returns and page, order and stream with them. The `_count`
//! column gathers them in one JSON object, keyed by relation name as the
//! schema spells it.

use std::collections::HashSet;

use nautilus_core::{Expr, RelationCounts, Select, SelectItem};
use nautilus_protocol::ProtocolError;
use nautilus_schema::ir::ModelIr;

use crate::conversion::ValueHint;
use crate::filter::{RELATION_COUNT_KEY, RelationInfo};
use crate::metadata::to_snake_case;
use crate::state::EngineState;

/// The name the counted table goes by inside its subquery when it is the
/// parent's table as well, as it is for a self relation.
const COUNTED_TABLE_ALIAS: &str = "nautilus__counted";

/// The to-many relation `name` of `model` and its name as the schema spells
/// it; `name` may be that or its snake_case form.
fn counted_relation<'s>(
    state: &'s EngineState,
    model: &'s ModelIr,
    name: &str,
) -> Result<(&'s RelationInfo, &'s str), ProtocolError> {
    let relations = state.relation_map_for_model(model)?;
    let field = model
        .relation_fields()
        .find(|field| field.logical_name == name || to_snake_case(&field.logical_name) == name);
    let (Some(field), Some(info)) = (field, relations.get(name)) else {
        return Err(ProtocolError::InvalidParams(format!(
            "_count names unknown relation '{}' of model '{}'",
            name, model.logical_name
        )));
    };
    if !info.is_array {
        return Err(ProtocolError::InvalidParams(format!(
            "_count counts to-many relations only, and '{}' holds at most one row",
            name
        )));
    }
    Ok((info, field.logical_name.as_str()))
}

/// The `_count` column of a read of `model`, and the hint that decodes it;
/// `None` when nothing is counted.
pub(super) fn relation_count_column(
    state: &EngineState,
    model: &ModelIr,
    counts: RelationCounts,
) -> Result<Option<(SelectItem, Option<ValueHint>)>, ProtocolError> {
    let counted: Vec<(&str, &RelationInfo, Option<Expr>)> = match counts {
        RelationCounts::None => return Ok(None),
        RelationCounts::All => {
            let relations = state.relation_map_for_model(model)?;
            model
                .relation_fields()
                .filter_map(|field| {
                    let info = relations.get(&field.logical_name)?;
                    info.is_array
                        .then_some((field.logical_name.as_str(), info, None))
                })
                .collect()
        }
        RelationCounts::Only(counts) => {
            let mut seen = HashSet::with_capacity(counts.len());
            let mut counted = Vec::with_capacity(counts.len());
            for count in counts {
                let (info, name) = counted_relation(state, model, &count.relation)?;
                if !seen.insert(name) {
                    return Err(ProtocolError::InvalidParams(format!(
                        "_count names relation '{}' twice",
                        name
                    )));
                }
                counted.push((name, info, count.where_));
            }
            counted
        }
    };

    let pairs = counted
        .into_iter()
        .map(|(name, info, filter)| Ok((name.to_string(), count_subquery(info, filter)?)))
        .collect::<Result<Vec<_>, ProtocolError>>()?;
    Ok(Some((
        SelectItem::computed(Expr::json_build_object(pairs), RELATION_COUNT_KEY),
        Some(ValueHint::Json),
    )))
}

/// The subquery an ordering by the count of `relation` sorts `model` by.
pub(super) fn relation_count_order(
    state: &EngineState,
    model: &ModelIr,
    relation: &str,
) -> Result<Expr, ProtocolError> {
    let (info, _) = counted_relation(state, model, relation)?;
    count_subquery(info, None)
}

/// `(SELECT COUNT(*) FROM child WHERE child.fk = parent.pk AND filter)`, the
/// children reached through the join table for an implicit many-to-many.
///
/// `filter` names the child's columns by the child table, as an include
/// filter does. When that is the parent's table too, the child table is
/// aliased and the filter qualified with the alias, or the parent key would
/// read the counted row's own.
fn count_subquery(rel: &RelationInfo, filter: Option<Expr>) -> Result<Expr, ProtocolError> {
    let self_relation = rel.target_table.name == rel.parent_table;
    let counted = if self_relation {
        COUNTED_TABLE_ALIAS
    } else {
        rel.target_table.name.as_str()
    };

    let mut builder = Select::from_table(rel.target_table.clone());
    if self_relation {
        builder = builder.table_alias(COUNTED_TABLE_ALIAS);
    }
    let parent_key = Expr::qualified_column(&rel.parent_table, &rel.pk_db);
    let correlation = match &rel.via {
        Some(via) => {
            builder = builder.inner_join(
                via.table.clone(),
                Expr::qualified_column(&via.table.name, &via.child_column)
                    .eq(Expr::qualified_column(counted, &rel.fk_db)),
                Vec::new(),
            );
            Expr::qualified_column(&via.table.name, &via.parent_column).eq(parent_key)
        }
        None => Expr::qualified_column(counted, &rel.fk_db).eq(parent_key),
    };
    let predicate = match filter {
        Some(filter) if self_relation => correlation.and(requalify(
            filter,
            &rel.target_table.name,
            COUNTED_TABLE_ALIAS,
        )),
        Some(filter) => correlation.and(filter),
        None => correlation,
    };

    let select = builder
        .computed(Expr::function_call("COUNT", vec![Expr::Star]), "count")
        .filter(predicate)
        .build()
        .map_err(|e| ProtocolError::QueryPlanning(format!("Failed to build a count: {}", e)))?;
    Ok(Expr::scalar_subquery(select))
}

/// `expr` with the columns it qualifies with `table` qualified with `alias`.
///
/// A subquery of `expr` is followed when it reads another table, where
/// `table` names the counted row; one over `table` itself keeps its columns,
/// which are its own.
fn requalify(expr: Expr, table: &str, alias: &str) -> Expr {
    let again = |expr: Box<Expr>| Box::new(requalify(*expr, table, alias));
    let subquery = |mut select: Box<Select>| {
        if select.table.name != table {
            select.filter = select.filter.map(|filter| requalify(filter, table, alias));
            for join in &mut select.joins {
                join.on = requalify(std::mem::replace(&mut join.on, Expr::Star), table, alias);
            }
        }
        select
    };
    match expr {
        Expr::Column(column) if column.table() == Some(table) => {
            Expr::qualified_column(alias, column.name().to_string())
        }
        Expr::CompositeField {
            table: column_table,
            column,
            field,
            json_key,
            json_cast,
        } => Expr::CompositeField {
            table: if column_table == table {
                alias.to_string()
            } else {
                column_table
            },
            column,
            field,
            json_key,
            json_cast,
        },
        Expr::Binary { left, op, right } => Expr::Binary {
            left: again(left),
            op,
            right: again(right),
        },
        Expr::Not(inner) => Expr::Not(again(inner)),
        Expr::IsNull(inner) => Expr::IsNull(again(inner)),
        Expr::IsNotNull(inner) => Expr::IsNotNull(again(inner)),
        Expr::FunctionCall { name, args } => Expr::FunctionCall {
            name,
            args: args
                .into_iter()
                .map(|arg| requalify(arg, table, alias))
                .collect(),
        },
        Expr::Filter { expr, predicate } => Expr::Filter {
            expr: again(expr),
            predicate: again(predicate),
        },
        Expr::List(items) => Expr::List(
            items
                .into_iter()
                .map(|item| requalify(item, table, alias))
                .collect(),
        ),
        Expr::CaseWhen { condition, then } => Expr::CaseWhen {
            condition: again(condition),
            then: again(then),
        },
        Expr::Exists(select) => Expr::Exists(subquery(select)),
        Expr::NotExists(select) => Expr::NotExists(subquery(select)),
        Expr::ScalarSubquery(select) => Expr::ScalarSubquery(subquery(select)),
        Expr::Relation { op, mut relation } => {
            if relation.parent_table == table {
                relation.parent_table = alias.to_string();
            }
            Expr::Relation { op, relation }
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use nautilus_core::ColumnRef;

    use super::*;

    #[test]
    fn requalify_moves_the_counted_table_and_leaves_others() {
        let filter = Expr::qualified_column("Node", "label")
            .eq(Expr::param("a"))
            .and(Expr::qualified_column("Other", "id").eq(Expr::column("x")))
            .and(Expr::exists(
                Select::from_table("Comment")
                    .filter(
                        Expr::qualified_column("Comment", "node_id")
                            .eq(Expr::qualified_column("Node", "id")),
                    )
                    .build()
                    .unwrap(),
            ));

        let Expr::Binary { left, right, .. } = requalify(filter, "Node", "alias") else {
            panic!("expected AND");
        };
        let Expr::Binary {
            left: label,
            right: other,
            ..
        } = *left
        else {
            panic!("expected AND");
        };
        let column = |expr: &Expr| match expr {
            Expr::Binary { left, right, .. } => match (left.as_ref(), right.as_ref()) {
                (Expr::Column(left), right) => (left.clone(), right.clone()),
                other => panic!("unexpected {other:?}"),
            },
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(column(&label).0, ColumnRef::qualified("alias", "label"));
        assert_eq!(column(&other).0, ColumnRef::qualified("Other", "id"));
        let Expr::Exists(select) = *right else {
            panic!("expected EXISTS");
        };
        let (child, parent) = column(select.filter.as_ref().unwrap());
        assert_eq!(child, ColumnRef::qualified("Comment", "node_id"));
        assert!(
            matches!(parent, Expr::Column(column) if column == ColumnRef::qualified("alias", "id"))
        );
    }
}
