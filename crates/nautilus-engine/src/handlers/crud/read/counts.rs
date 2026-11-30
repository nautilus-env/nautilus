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
        Some(mut filter) => {
            if self_relation {
                filter.requalify_table(&rel.target_table.name, COUNTED_TABLE_ALIAS);
            }
            correlation.and(filter)
        }
        None => correlation,
    };

    let select = builder
        .computed(Expr::function_call("COUNT", vec![Expr::Star]), "count")
        .filter(predicate)
        .build()
        .map_err(|e| ProtocolError::QueryPlanning(format!("Failed to build a count: {}", e)))?;
    Ok(Expr::scalar_subquery(select))
}
