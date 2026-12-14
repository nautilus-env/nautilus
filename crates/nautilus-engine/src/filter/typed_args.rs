//! Adaptation of the Rust client's typed `FindManyArgs` into [`QueryArgs`],
//! without passing through the JSON protocol shape.
//!
//! The typed form already carries parsed expressions, so this path only
//! normalizes the names it received and applies the checks the JSON parser
//! applies to the arguments it produces.

use std::collections::{HashMap, HashSet};

use nautilus_core::{ColumnRef, FindManyArgs, IncludeRelation, OrderBy, RelationCounts};
use nautilus_protocol::ProtocolError;
use nautilus_schema::ir::{ResolvedFieldType, ScalarType};

use super::include::{RELATION_COUNT_KEY, empty_selection, projection_name};
use super::types::{FieldTypeMap, IncludeNode, OmitMap, QueryArgs, VectorNearestQuery};
use super::validate::{ensure_nearest_supported, ensure_select_include_exclusive};

/// The typed ordering names a column of the model, qualified by its table;
/// the planner resolves the bare field name like the JSON one.
fn normalize_order_by(order_by: &[OrderBy]) -> Vec<OrderBy> {
    order_by
        .iter()
        .map(|order| OrderBy::new(ColumnRef::new(order.column.name()), order.direction))
        .collect()
}

pub(crate) fn selected_fields<'a, T: From<&'a str> + Eq + std::hash::Hash>(
    select: &'a HashMap<String, bool>,
    field_types: &'a FieldTypeMap,
    counts: &RelationCounts,
) -> Result<HashSet<T>, ProtocolError> {
    let mut fields = HashSet::with_capacity(select.len());
    for (field, enabled) in select {
        if !enabled {
            continue;
        }
        if !field_types.is_empty() && !field_types.contains_key(field) {
            return Err(ProtocolError::InvalidParams(format!(
                "select names unknown field '{field}'"
            )));
        }
        fields.insert(T::from(projection_name(field, field_types)));
    }
    if !select.is_empty() && fields.is_empty() {
        if counts.is_none() {
            return Err(empty_selection());
        }
        fields.insert(T::from(RELATION_COUNT_KEY));
    }
    Ok(fields)
}

fn include_relation_to_node(include: &IncludeRelation) -> IncludeNode {
    IncludeNode {
        filter: include.where_.clone(),
        nested: include_map_to_nodes(&include.include),
        take: include.take,
        skip: include.skip,
        order_by: normalize_order_by(&include.order_by),
        counts: include.count.clone(),
        omit: OmitMap::new(),
    }
}

fn include_map_to_nodes(
    include: &HashMap<String, IncludeRelation>,
) -> HashMap<String, IncludeNode> {
    include
        .iter()
        .map(|(field, relation)| (field.clone(), include_relation_to_node(relation)))
        .collect()
}
impl QueryArgs {
    /// Convert typed Rust `FindManyArgs` into internal query components without
    /// passing through the JSON protocol shape.
    pub(crate) fn from_find_many_args(
        args: &FindManyArgs,
        field_types: &FieldTypeMap,
    ) -> Result<Self, ProtocolError> {
        let select = selected_fields(&args.select, field_types, &args.count)?;
        let include = include_map_to_nodes(&args.include);

        ensure_select_include_exclusive(&select, &include, &RelationCounts::None)?;

        let backward = args.take.is_some_and(|take| take < 0);
        let take = args
            .take
            .map(|take| {
                take.checked_abs()
                    .ok_or_else(|| ProtocolError::InvalidParams("take is out of range".into()))
            })
            .transpose()?;

        let cursor = args.cursor.clone();
        let distinct = args.distinct.clone();
        let nearest = if let Some(nearest) = args.nearest.as_ref() {
            let field = nearest.field.clone();
            let field_type = field_types.get(field.as_str()).ok_or_else(|| {
                ProtocolError::InvalidParams(format!(
                    "'nearest.field' references unknown field '{}'",
                    field
                ))
            })?;

            let ResolvedFieldType::Scalar(ScalarType::Vector { .. }) = &field_type.field_type
            else {
                return Err(ProtocolError::InvalidParams(format!(
                    "'nearest.field' must reference a Vector field, got '{}'",
                    field
                )));
            };

            Some(VectorNearestQuery {
                field,
                query: nearest.query.clone(),
                metric: nearest.metric,
            })
        } else {
            None
        };

        ensure_nearest_supported(
            nearest.as_ref(),
            take,
            backward,
            cursor.is_some(),
            &distinct,
        )?;

        Ok(QueryArgs {
            filter: args.where_.clone(),
            order_by: normalize_order_by(&args.order_by),
            take,
            skip: args.skip.filter(|&skip| skip > 0),
            include,
            select,
            omit: OmitMap::new(),
            counts: args.count.clone(),
            cursor,
            backward,
            distinct,
            nearest,
            partition: None,
            join: None,
            source: args.source.clone().map(super::SourceSpec::Typed),
        })
    }
}
