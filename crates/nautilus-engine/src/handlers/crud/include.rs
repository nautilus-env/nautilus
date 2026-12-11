//! Include hydration: load relation children for a set of parent rows and keep
//! them with those rows as a [`HydratedRows`], written as a `<field>_json`
//! column, `<field>` being the include key exactly as the request spelled it.
//!
//! Two execution strategies coexist:
//!
//! - **Batched**: a single `WHERE child_fk IN (parent_pks...)` query (one
//!   `= ANY($1)` array on PostgreSQL from ten keys up) loads children for every
//!   parent at once, then groups them in memory. This eliminates the N+1 query
//!   pattern on includes; keys bound one parameter each are split into
//!   chunks that fit the backend's bind limit. Per-parent `take`/`skip` stays
//!   on this path by way of a `ROW_NUMBER() OVER (PARTITION BY child_fk)` window.
//! - **Per-parent fallback**: a child query per parent for compound joins
//!   and for the pagination the batched path cannot express.
//!
//! Nested includes recurse through `execute_find_many_rows`, so each nesting
//! level is itself batched whenever it qualifies.
use std::collections::{HashMap, HashSet};

use futures::stream::{self, StreamExt, TryStreamExt};
use nautilus_connector::Row;
use nautilus_core::{ColumnMarker, Expr, JoinClause, JoinType, PartitionWindow, SelectItem, Value};
use nautilus_protocol::ProtocolError;
use nautilus_schema::ir::{ModelIr, ResolvedFieldType, ScalarType};

use super::read::execute_find_many_rows;
use crate::conversion::hydrated::{
    ChildField, GroupKey, HydratedRows, IncludeChildren, column_position, column_value, group_key,
};
use crate::filter::{
    IncludeNode, OmitMap, QueryArgs, RELATION_COUNT_KEY, RelationInfo, RelationJoin,
};
use crate::state::EngineState;

/// Concurrency cap for the per-parent fallback path (include with
/// `take`/`skip`). Bounds how many of the pool's connections one hydration
/// can occupy at a time; sibling relations on top of this are few in
/// practice, and the pool itself backstops the total.
const PER_PARENT_CONCURRENCY: usize = 8;

fn include_alias(field_name: &str) -> String {
    format!("{}_json", field_name)
}

fn parent_join_column(rel_info: &RelationInfo, parent_column: &str) -> String {
    format!("{}__{parent_column}", rel_info.parent_table)
}

/// The column of a loaded child row that carries the key of the parent it
/// belongs to.
///
/// For an ordinary relation that is the child's own foreign key; for an
/// implicit many-to-many it is the parent-side column of the join table, which
/// the query projects alongside the child's columns.
fn child_join_column(rel_info: &RelationInfo) -> ColumnMarker {
    match &rel_info.via {
        Some(via) => ColumnMarker::new(&via.table.name, &via.parent_column),
        None => ColumnMarker::new(&rel_info.target_table.name, &rel_info.fk_db),
    }
}

/// Resolve the child-side type, including the column of an implicit join table.
fn key_scalar_type<'a>(
    state: &'a EngineState,
    target_model: &'a ModelIr,
    rel_info: &RelationInfo,
    child_column: &str,
) -> Option<&'a ScalarType> {
    let (model, column) = if let Some(via) = &rel_info.via {
        let join = state.models().values().find(|model| {
            model.is_join_table && crate::metadata::model_table(model) == via.table
        })?;
        (join, via.parent_column.as_str())
    } else {
        (target_model, child_column)
    };
    match &model
        .scalar_fields()
        .find(|field| field.db_name == column)?
        .field_type
    {
        ResolvedFieldType::Scalar(scalar) => Some(scalar),
        _ => None,
    }
}

/// Match the parameter type of a filter on the child column. PostgreSQL
/// decodes all integers as I64, and CHAR arrays need their own element type.
fn bound_key(key: &Value, scalar: Option<&ScalarType>) -> Value {
    match (key, scalar) {
        (Value::I64(key), Some(ScalarType::Int | ScalarType::SmallInt)) => {
            i32::try_from(*key).map_or(Value::I64(*key), Value::I32)
        }
        (Value::String(value), Some(ScalarType::Char { .. })) => Value::Extension {
            value: value.clone(),
            type_name: "bpchar".to_string(),
        },
        (key, _) => key.clone(),
    }
}

/// The join that reaches the children of an implicit many-to-many, projecting
/// the parent key each child is linked by.
///
/// `None` for every other relation, where the child row already carries the
/// foreign key and no second table is involved.
fn relation_join(
    state: &EngineState,
    rel_info: &RelationInfo,
) -> Result<Option<RelationJoin>, ProtocolError> {
    let Some(via) = &rel_info.via else {
        return Ok(None);
    };

    let join_model = state.models().get(via.table.as_str()).ok_or_else(|| {
        ProtocolError::QueryPlanning(format!("Join table '{}' not found", via.table))
    })?;
    let metadata = state.model_metadata(join_model);
    let parent_key = metadata
        .scalar_fields()
        .iter()
        .find(|field| field.db_name() == via.parent_column)
        .ok_or_else(|| {
            ProtocolError::QueryPlanning(format!(
                "Join table '{}' has no column '{}'",
                via.table, via.parent_column
            ))
        })?;

    let on = Expr::qualified_column(&via.table.name, &via.child_column).eq(Expr::qualified_column(
        &rel_info.target_table.name,
        &rel_info.fk_db,
    ));

    Ok(Some(RelationJoin {
        clause: JoinClause::new(
            JoinType::Inner,
            via.table.clone(),
            on,
            vec![SelectItem::from(parent_key.marker().clone())],
        ),
        hints: vec![parent_key.hint()],
    }))
}

/// The model a relation's children belong to.
fn relation_target<'s>(
    state: &'s EngineState,
    rel_info: &RelationInfo,
) -> Result<&'s ModelIr, ProtocolError> {
    state
        .models()
        .get(&rel_info.target_logical_name)
        .ok_or_else(|| {
            ProtocolError::QueryPlanning(format!(
                "Model '{}' not found",
                rel_info.target_logical_name
            ))
        })
}

/// The includes of `includes` that name a relation of `model`, in field-name
/// order: the order their columns follow the row's own.
fn sorted_includes<'s, 'i>(
    state: &'s EngineState,
    model: &ModelIr,
    includes: &'i HashMap<String, IncludeNode>,
) -> Result<Vec<(&'i String, &'i IncludeNode, &'s RelationInfo)>, ProtocolError> {
    let relation_map = state.relation_map_for_model(model)?;
    let mut entries: Vec<_> = includes
        .iter()
        .filter_map(|(field_name, include_node)| {
            let rel_info = relation_map.get(field_name)?;
            Some((field_name, include_node, rel_info))
        })
        .collect();
    entries.sort_unstable_by_key(|(field_name, _, _)| *field_name);
    Ok(entries)
}

/// No rows of `model`, carrying the includes `includes` asks for: the layout
/// a result describes even when nothing was found.
fn empty_rows(
    state: &EngineState,
    model: &ModelIr,
    includes: &HashMap<String, IncludeNode>,
) -> Result<HydratedRows, ProtocolError> {
    if includes.is_empty() {
        return Ok(HydratedRows::default());
    }
    let built = sorted_includes(state, model, includes)?
        .into_iter()
        .map(|(field_name, include_node, rel_info)| {
            empty_include(state, field_name, rel_info, include_node)
        })
        .collect::<Result<_, _>>()?;
    Ok(HydratedRows::new(Vec::new(), built))
}

/// The fields a child row of `include_node` is written with: the target's
/// scalar fields but those its `omit` leaves out, then `_count` when the
/// include counts relations.
fn child_fields(
    state: &EngineState,
    target: &ModelIr,
    include_node: &IncludeNode,
) -> Vec<ChildField> {
    let metadata = state.model_metadata(target);
    let mut fields = if metadata.omits_any(&include_node.omit) {
        metadata
            .scalar_fields()
            .iter()
            .filter(|field| !field.is_left_out(&include_node.omit))
            .map(|field| ChildField::new(field.marker().alias(), field.logical_name()))
            .collect()
    } else {
        ChildField::for_model(target)
    };
    if !include_node.counts.is_none() {
        fields.push(ChildField::new(RELATION_COUNT_KEY, RELATION_COUNT_KEY));
    }
    fields
}

/// The `omit` the child query of `include_node` runs with: the include's
/// own, except that the column the children are grouped by is always read,
/// whether or not they are written with it.
fn child_query_omit(
    state: &EngineState,
    target: &ModelIr,
    rel_info: &RelationInfo,
    include_node: &IncludeNode,
) -> OmitMap {
    let mut omit = include_node.omit.clone();
    if rel_info.via.is_none()
        && let Some(key) = state
            .model_metadata(target)
            .scalar_fields()
            .iter()
            .find(|field| field.db_name() == rel_info.fk_db)
        && key.is_left_out(&omit)
    {
        omit.insert(key.logical_name().to_string(), false);
    }
    omit
}

/// The include `field_name` for no rows yet.
fn empty_include(
    state: &EngineState,
    field_name: &str,
    rel_info: &RelationInfo,
    include_node: &IncludeNode,
) -> Result<IncludeChildren, ProtocolError> {
    let target = relation_target(state, rel_info)?;
    Ok(IncludeChildren::new(
        include_alias(field_name),
        rel_info.is_array,
        child_fields(state, target, include_node),
        empty_rows(state, target, &include_node.nested)?,
    ))
}

/// Signals that an include node cannot be served by the batched path.
struct Unwindowable;

/// Resolve the per-parent pagination of an include into a partition window over
/// the child foreign key, so `take`/`skip` apply once per parent inside the
/// single batched query.
///
/// Two shapes stay on the per-parent fallback: to-one relations, whose implicit
/// `take` of 1 is applied while grouping rather than in SQL, and a negative
/// `take`, which the batched grouping has no ordering to interpret.
fn partition_window_for(
    rel_info: &RelationInfo,
    include_node: &IncludeNode,
) -> Result<Option<PartitionWindow>, Unwindowable> {
    if include_node.take.is_none() && include_node.skip.is_none() {
        return Ok(None);
    }
    if !rel_info.is_array || include_node.take.is_some_and(|take| take < 0) {
        return Err(Unwindowable);
    }

    let mut window = PartitionWindow::new(vec![child_join_column(rel_info).into()])
        .skip(include_node.skip.unwrap_or(0));
    if let Some(take) = include_node.take {
        window = window.take(take.unsigned_abs());
    }
    Ok(Some(window))
}

/// Single-parent fallback path. Used when the batched path cannot run safely
/// (e.g. a to-one relation carrying per-parent `take`/`skip`). `None` for a
/// parent without a key, which no child can reference.
async fn load_relation_include_value(
    state: &EngineState,
    parent_row: &Row,
    rel_info: &RelationInfo,
    include_node: &IncludeNode,
    tx_id: Option<&str>,
) -> Result<Option<HydratedRows>, ProtocolError> {
    let target_model = relation_target(state, rel_info)?;
    let mut keys = Vec::new();
    for (parent_column, child_column) in rel_info.key_columns() {
        let parent_join = parent_join_column(rel_info, parent_column);
        let parent_value = match parent_row.get(&parent_join) {
            Some(Value::Null) | None => return Ok(None),
            Some(value) => bound_key(
                value,
                key_scalar_type(state, target_model, rel_info, child_column),
            ),
        };
        let child_key = if rel_info.via.is_some() {
            Expr::Column(child_join_column(rel_info).into())
        } else {
            Expr::qualified_column(&rel_info.target_table.name, child_column)
        };
        keys.push(child_key.eq(Expr::param(parent_value)));
    }
    let join_filter = keys
        .into_iter()
        .reduce(Expr::and)
        .expect("a relation has at least one key column");
    let filter = Some(if let Some(child_filter) = include_node.filter.clone() {
        join_filter.and(child_filter)
    } else {
        join_filter
    });
    let take = include_node.take.or((!rel_info.is_array).then_some(1));
    let magnitude = take
        .map(|limit| {
            limit
                .checked_abs()
                .ok_or_else(|| ProtocolError::InvalidParams("include take is out of range".into()))
        })
        .transpose()?;

    let query_args = QueryArgs {
        filter,
        order_by: include_node.order_by.clone(),
        take: magnitude,
        skip: include_node.skip,
        include: include_node.nested.clone(),
        select: HashSet::new(),
        omit: child_query_omit(state, target_model, rel_info, include_node),
        counts: include_node.counts.clone(),
        cursor: None,
        backward: take.is_some_and(|take| take < 0),
        distinct: vec![],
        nearest: None,
        partition: None,
        join: relation_join(state, rel_info)?,
        source: None,
    };

    let child_rows = Box::pin(execute_find_many_rows(
        state,
        target_model,
        query_args,
        tx_id,
    ))
    .await?;
    Ok(Some(child_rows))
}

/// Batched path: load all children for `parent_rows` in one query, then group
/// them by parent. Returns `Ok(None)` when the caller should fall back to
/// per-parent execution.
async fn batch_load_relation_include(
    state: &EngineState,
    parent_rows: &[Row],
    field_name: &str,
    rel_info: &RelationInfo,
    include_node: &IncludeNode,
    tx_id: Option<&str>,
) -> Result<Option<IncludeChildren>, ProtocolError> {
    if !rel_info.additional_key_columns.is_empty() {
        return Ok(None);
    }
    let window = match partition_window_for(rel_info, include_node) {
        Ok(window) => window,
        Err(Unwindowable) => return Ok(None),
    };

    let target_model = relation_target(state, rel_info)?;
    let key_type = key_scalar_type(state, target_model, rel_info, &rel_info.fk_db);
    let parent_join = parent_join_column(rel_info, &rel_info.pk_db);
    let parent_position = column_position(parent_rows.first(), &parent_join);

    let mut row_keys: Vec<Option<GroupKey>> = Vec::with_capacity(parent_rows.len());
    let mut seen: HashSet<GroupKey> = HashSet::with_capacity(parent_rows.len());
    let mut unique_values: Vec<Value> = Vec::with_capacity(parent_rows.len());

    for parent_row in parent_rows {
        match column_value(parent_row, &parent_join, parent_position) {
            Some(Value::Null) | None => row_keys.push(None),
            Some(value) => {
                let key = group_key(value);
                if seen.insert(key.clone()) {
                    unique_values.push(bound_key(value, key_type));
                }
                row_keys.push(Some(key));
            }
        }
    }

    // Keys bound as one array take one parameter however many they are; one
    // parameter each, half the backend's bind limit leaves room for the
    // child filter's own.
    let keys_per_query = if state.dialect().binds_list_as_array(&unique_values) {
        unique_values.len()
    } else {
        (state.max_bind_parameters() / 2).max(1)
    };
    let mut children: Option<HydratedRows> = None;
    let mut remaining_keys = unique_values.into_iter();
    loop {
        let keys: Vec<Value> = remaining_keys.by_ref().take(keys_per_query).collect();
        if keys.is_empty() {
            break;
        }
        let in_predicate = Expr::Column(child_join_column(rel_info).into())
            .in_list(keys.into_iter().map(Expr::param).collect());
        let filter = Some(if let Some(child_filter) = include_node.filter.clone() {
            in_predicate.and(child_filter)
        } else {
            in_predicate
        });

        let query_args = QueryArgs {
            filter,
            order_by: include_node.order_by.clone(),
            take: None,
            skip: None,
            include: include_node.nested.clone(),
            select: HashSet::new(),
            omit: child_query_omit(state, target_model, rel_info, include_node),
            counts: include_node.counts.clone(),
            cursor: None,
            backward: false,
            distinct: vec![],
            nearest: None,
            partition: window.clone(),
            join: relation_join(state, rel_info)?,
            source: None,
        };

        let rows = Box::pin(execute_find_many_rows(
            state,
            target_model,
            query_args,
            tx_id,
        ))
        .await?;
        match children.as_mut() {
            Some(loaded) => loaded.append(rows),
            None => children = Some(rows),
        }
    }
    let children = match children {
        Some(children) => children,
        None => empty_rows(state, target_model, &include_node.nested)?,
    };

    Ok(Some(IncludeChildren::grouped(
        include_alias(field_name),
        rel_info.is_array,
        child_fields(state, target_model, include_node),
        children,
        &child_join_column(rel_info).alias(),
        &row_keys,
    )))
}

/// Load the children of one relation for every row: batched query when
/// possible, per-parent fallback otherwise. The fallback runs its child
/// queries concurrently (bounded, order-preserving) outside transactions and
/// sequentially inside them, where a single connection is available.
///
/// See [`partition_window_for`] for which include shapes still take the
/// fallback.
async fn load_relation_values(
    state: &EngineState,
    rows: &[Row],
    field_name: &str,
    rel_info: &RelationInfo,
    include_node: &IncludeNode,
    tx_id: Option<&str>,
) -> Result<IncludeChildren, ProtocolError> {
    if let Some(include) =
        batch_load_relation_include(state, rows, field_name, rel_info, include_node, tx_id).await?
    {
        return Ok(include);
    }

    let per_parent: Vec<Option<HydratedRows>> = if tx_id.is_none() {
        let child_loads: Vec<_> = rows
            .iter()
            .map(|parent_row| {
                load_relation_include_value(state, parent_row, rel_info, include_node, None)
            })
            .collect();
        stream::iter(child_loads)
            .buffered(PER_PARENT_CONCURRENCY)
            .try_collect()
            .await?
    } else {
        let mut loaded = Vec::with_capacity(rows.len());
        for parent_row in rows {
            loaded.push(
                load_relation_include_value(state, parent_row, rel_info, include_node, tx_id)
                    .await?,
            );
        }
        loaded
    };

    let mut include = empty_include(state, field_name, rel_info, include_node)?;
    for children in per_parent {
        include.push_row(children);
    }
    Ok(include)
}

/// Load the children of every include for `rows`, preferring a single batched
/// child query per relation. Falls back to per-parent execution when the
/// include node carries `take`/`skip`. Relations are processed in field-name
/// order so the `<field>_json` columns (and the child queries) are
/// deterministic across runs. Outside transactions, sibling relations load in
/// parallel (they are independent queries on pooled connections); inside a
/// transaction the single connection forces sequential execution.
pub(super) async fn hydrate_rows_with_includes(
    state: &EngineState,
    model: &ModelIr,
    rows: Vec<Row>,
    includes: &HashMap<String, IncludeNode>,
    tx_id: Option<&str>,
) -> Result<HydratedRows, ProtocolError> {
    if includes.is_empty() {
        return Ok(HydratedRows::flat(rows));
    }
    if rows.is_empty() {
        return empty_rows(state, model, includes);
    }

    let entries = sorted_includes(state, model, includes)?;
    let loaded = if tx_id.is_none() {
        let rows_ref = &rows;
        let loads: Vec<_> = entries
            .iter()
            .map(|(field_name, include_node, rel_info)| {
                load_relation_values(state, rows_ref, field_name, rel_info, include_node, None)
            })
            .collect();
        futures::future::try_join_all(loads).await?
    } else {
        let mut loaded = Vec::with_capacity(entries.len());
        for (field_name, include_node, rel_info) in &entries {
            loaded.push(
                load_relation_values(state, &rows, field_name, rel_info, include_node, tx_id)
                    .await?,
            );
        }
        loaded
    };

    Ok(HydratedRows::new(rows, loaded))
}
