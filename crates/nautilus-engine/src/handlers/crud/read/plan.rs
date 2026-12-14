//! SELECT planning for the read paths, and the plan-cache keys that let a
//! rendered statement be replayed with fresh parameters.
//!
//! Planning stops at the [`FindManyPlan`]: it carries the rendered SQL, the
//! decoding hints for the projected columns and the transformations the
//! dialect could not express, leaving each entry point free to choose how to
//! consume the rows.

use std::collections::HashMap;

use nautilus_connector::Row;
use nautilus_core::{ColumnRef, Expr, OrderDir, Select, SelectCapacity, SelectItem, Value};
use nautilus_dialect::SqlOutput;
use nautilus_protocol::ProtocolError;
use nautilus_schema::ir::ModelIr;

use super::counts::{relation_count_column, relation_count_order};
use super::ordering::{ResolvedOrderTarget, column_order_target, resolve_order_target};
use crate::conversion::ValueHint;
use crate::filter::{IncludeNode, QueryArgs, qualify_filter_columns};
use crate::handlers::crud::source::apply_source;
use crate::state::EngineState;

/// Pre-execution artefact produced by [`build_find_many_plan`].
///
/// Splitting plan-building from row consumption lets the buffered fast path
/// ([`super::find_many::execute_find_many_rows`]) and the chunked streaming
/// path ([`super::stream::stream_find_many_chunked`]) share the same SQL/hint
/// computation while each owning its consumption strategy. Streaming requires
/// `backward = false` and `include.is_empty()` because both transformations
/// need the full row set in memory before any output can leave the engine.
pub(super) struct FindManyPlan {
    pub(super) sql: SqlOutput,
    pub(super) row_hints: Vec<Option<ValueHint>>,
    pub(super) backward: bool,
    pub(super) include: HashMap<String, IncludeNode>,
    /// Set when `distinct` has to be honoured after the rows come back, because
    /// the dialect has no `DISTINCT ON`.
    pub(super) distinct: Option<DistinctFallback>,
    /// Row keys of the columns the result leaves out but the engine reads
    /// anyway, as the key of an included relation or of the `distinct`
    /// fallback: they are dropped once the rows no longer need them.
    pub(super) hidden: Vec<String>,
}

/// Deduplication the engine performs itself, standing in for `DISTINCT ON`.
///
/// `SELECT DISTINCT` compares whole rows, and the engine always projects the
/// primary key, so on SQLite and MySQL nothing would ever collapse. The query
/// applies deduplication and pagination to decoded rows in database order.
/// A zero limit can be applied directly in SQL.
pub(super) struct DistinctFallback {
    columns: Vec<String>,
    skip: u32,
    take: Option<i32>,
}

impl DistinctFallback {
    pub(super) fn apply(&self, rows: Vec<Row>) -> Vec<Row> {
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut kept = Vec::new();
        let mut skipped = 0u32;

        for row in rows {
            let key = self
                .columns
                .iter()
                .map(|column| format!("{:?}", row.get(column)))
                .collect::<Vec<_>>()
                .join("\u{1f}");
            if !seen.insert(key) {
                continue;
            }
            if skipped < self.skip {
                skipped += 1;
                continue;
            }
            kept.push(row);
            if self.take.is_some_and(|take| kept.len() >= take as usize) {
                break;
            }
        }

        kept
    }
}

pub(super) fn build_find_many_plan(
    state: &EngineState,
    model: &ModelIr,
    query_args: QueryArgs,
) -> Result<FindManyPlan, ProtocolError> {
    let field_types = state.model_metadata(model).field_types();
    for field in &query_args.distinct {
        if !field_types.contains_key(field) {
            return Err(ProtocolError::InvalidParams(format!(
                "Unknown scalar field '{field}' in distinct"
            )));
        }
        crate::filter::ensure_xml_comparable(field, field_types, "distinct")?;
    }
    for order in &query_args.order_by {
        crate::filter::ensure_xml_comparable(order.column.name(), field_types, "orderBy")?;
    }
    let QueryArgs {
        filter,
        mut order_by,
        take,
        skip,
        include,
        select,
        omit,
        counts,
        cursor,
        backward,
        distinct,
        nearest,
        partition,
        join,
        source,
    } = query_args;

    let metadata = state.model_metadata(model);
    let logical_to_db = metadata.logical_to_db();
    let qualified_filter =
        filter.map(|expr| qualify_filter_columns(expr, &model.db_name, logical_to_db));
    let pk_fields = metadata.primary_key_fields();
    let omits = select.is_empty() && metadata.omits_any(&omit);
    if omits {
        metadata.ensure_omittable(&omit, "omit")?;
    }
    let required = if omits || !select.is_empty() {
        required_columns(state, model, &include, &distinct)?
    } else {
        Vec::new()
    };
    let mut hidden = Vec::new();

    let builder =
        Select::from_table(crate::metadata::model_table(model)).with_capacity(SelectCapacity {
            items: metadata.scalar_fields().len() + usize::from(!counts.is_none()),
            joins: usize::from(join.is_some()),
            order_by_columns: order_by.len() + distinct.len() + pk_fields.len(),
            order_by_exprs: usize::from(nearest.is_some()),
            distinct: distinct.len(),
            ..SelectCapacity::default()
        });
    let (mut builder, qualified_filter) =
        apply_source(state, model, source.as_ref(), builder, qualified_filter)?;
    let mut row_hints = Vec::new();

    for field in metadata.scalar_fields() {
        let excluded_by_select = !select.is_empty()
            && !select.contains(field.logical_name())
            && !pk_fields
                .iter()
                .any(|pk_field| pk_field.logical_name() == field.logical_name());
        if excluded_by_select || omits && field.is_left_out(&omit) {
            if !required.contains(&field.db_name()) {
                continue;
            }
            hidden.push(field.marker().alias());
        }
        builder = builder.item(SelectItem::from(field.marker().clone()));
        row_hints.push(field.hint());
    }
    if let Some((item, hint)) = relation_count_column(state, model, counts)? {
        builder = builder.item(item);
        row_hints.push(hint);
    }

    if let Some(filter_expr) = qualified_filter {
        builder = builder.filter(filter_expr);
    }

    if backward && order_by.is_empty() && distinct.is_empty() {
        for field in pk_fields {
            builder = builder.order_by(field.column().clone(), OrderDir::Desc);
        }
    }

    if let Some(nearest) = nearest {
        let db_col = logical_to_db
            .get(nearest.field.as_str())
            .cloned()
            .unwrap_or(nearest.field);
        let distance_expr = Expr::vector_distance(
            nearest.metric,
            Expr::qualified_column(&model.db_name, db_col),
            Expr::param(Value::Vector(nearest.query)),
        );
        builder = builder.order_by_expr(distance_expr, OrderDir::Asc);
    }

    if !distinct.is_empty() {
        let distinct_columns: std::collections::HashSet<_> = distinct
            .iter()
            .map(|field| logical_to_db.get(field).unwrap_or(field).as_str())
            .collect();
        order_by.sort_by_key(|order| {
            let name = order.column.name();
            order.counted_relation().is_some()
                || !distinct_columns.contains(logical_to_db.get(name).map_or(name, String::as_str))
        });
        let existing_order_cols: std::collections::HashSet<&str> = order_by
            .iter()
            .filter(|order| order.counted_relation().is_none())
            .map(|order| {
                let name = order.column.name();
                logical_to_db.get(name).map_or(name, String::as_str)
            })
            .collect();
        for column in &distinct {
            let db_col = logical_to_db
                .get(column.as_str())
                .map_or(column.as_str(), String::as_str);
            if !existing_order_cols.contains(db_col) {
                let dir = if backward {
                    OrderDir::Desc
                } else {
                    OrderDir::Asc
                };
                builder = match column_order_target(state, model, logical_to_db, column) {
                    ResolvedOrderTarget::Column(db_col) => {
                        builder.order_by(ColumnRef::new(db_col), dir)
                    }
                    ResolvedOrderTarget::Expr(expr) => builder.order_by_expr(expr, dir),
                };
            }
        }
    }

    for order in order_by {
        let dir = if backward {
            match order.direction {
                OrderDir::Asc => OrderDir::Desc,
                OrderDir::Desc => OrderDir::Asc,
            }
        } else {
            order.direction
        };
        if let Some(relation) = order.counted_relation() {
            builder = builder.order_by_expr(relation_count_order(state, model, relation)?, dir);
            continue;
        }
        match resolve_order_target(state, model, logical_to_db, order.column.name())? {
            ResolvedOrderTarget::Column(db_col) => {
                let column = if join.is_some() {
                    ColumnRef::qualified(&model.db_name, db_col)
                } else {
                    ColumnRef::new(db_col)
                };
                builder = builder.order_by(column, dir);
            }
            ResolvedOrderTarget::Expr(expr) => {
                builder = builder.order_by_expr(expr, dir);
            }
        }
    }

    let distinct_fallback =
        (!distinct.is_empty() && !state.dialect().supports_distinct_on()).then(|| {
            DistinctFallback {
                columns: distinct
                    .iter()
                    .map(|column| {
                        format!(
                            "{}__{}",
                            model.db_name,
                            logical_to_db
                                .get(column.as_str())
                                .map_or(column.as_str(), String::as_str)
                        )
                    })
                    .collect(),
                skip: skip.unwrap_or(0),
                take,
            }
        });

    if distinct_fallback.is_none() || take == Some(0) {
        if let Some(take) = take {
            builder = builder.take(take);
        }
        if let Some(skip) = skip {
            builder = builder.skip(skip);
        }
    }
    if distinct_fallback.is_none() && !distinct.is_empty() {
        let distinct_db: Vec<ColumnRef> = distinct
            .iter()
            .map(|column| {
                ColumnRef::new(
                    logical_to_db
                        .get(column.as_str())
                        .map_or(column.as_str(), String::as_str),
                )
            })
            .collect();
        builder = builder.distinct(distinct_db);
    }

    if let Some(window) = partition {
        builder = builder.partition_window(window);
    }

    // The joined columns are appended to the select list after the model's own,
    // so their hints have to be appended in the same order for
    // `normalize_row_with_hints` to line up with the row it decodes.
    if let Some(join) = join {
        row_hints.extend(join.hints);
        builder = builder.join(join.clause);
    }

    let mut select = builder
        .build()
        .map_err(|e| ProtocolError::QueryPlanning(format!("Failed to build query: {}", e)))?;

    if let Some(cursor) = &cursor {
        let pk_refs: Vec<_> = pk_fields
            .iter()
            .map(|field| (field.logical_name(), field.column().clone()))
            .collect();
        nautilus_core::apply_ordered_cursor(
            &mut select,
            &pk_refs,
            cursor,
            backward,
            state.dialect().nulls_first_ascending(),
        )
        .map_err(|error| ProtocolError::InvalidParams(format!("Invalid cursor: {error}")))?;
    }

    let sql = state
        .dialect()
        .render_select_output_owned(select)
        .map_err(|e| ProtocolError::QueryPlanning(format!("Failed to render SQL: {}", e)))?;

    Ok(FindManyPlan {
        sql,
        row_hints,
        backward,
        include,
        distinct: distinct_fallback,
        hidden,
    })
}

/// The columns of `model` a read has to fetch regardless of its projection: the
/// parent-side key of every relation it includes, and the columns it
/// deduplicates on when the dialect cannot do it in SQL.
fn required_columns<'m>(
    state: &'m EngineState,
    model: &ModelIr,
    include: &HashMap<String, IncludeNode>,
    distinct: &'m [String],
) -> Result<Vec<&'m str>, ProtocolError> {
    let mut required = Vec::new();
    if !include.is_empty() {
        let relations = state.relation_map_for_model(model)?;
        required.extend(
            include
                .keys()
                .filter_map(|field| relations.get(field))
                .flat_map(|relation| relation.key_columns().map(|(parent, _)| parent)),
        );
    }
    if !state.dialect().supports_distinct_on() {
        let logical_to_db = state.model_metadata(model).logical_to_db();
        required.extend(distinct.iter().map(|field| {
            logical_to_db
                .get(field.as_str())
                .map_or(field.as_str(), String::as_str)
        }));
    }
    Ok(required)
}

/// Canonicalise a projection for use in a plan-cache key: selected fields
/// plus implicit PK fields, sorted, or empty for the projection of a read with
/// neither `select` nor `omit`.
fn resolved_projection(
    metadata: &crate::metadata::ModelMetadata,
    selected_fields: &std::collections::HashSet<&str>,
) -> Vec<String> {
    if selected_fields.is_empty() {
        return Vec::new();
    }
    let mut combined: Vec<String> = selected_fields.iter().map(|s| s.to_string()).collect();
    for pk in metadata.primary_key_fields() {
        let logical = pk.logical_name();
        if !selected_fields.contains(logical) {
            combined.push(logical.to_string());
        }
    }
    combined.sort();
    combined.dedup();
    combined
}

/// Build the plan-cache key (and the owned parameter values to bind on a hit)
/// for a `findMany`/`findFirst` request, or `None` when the request is not
/// cacheable: cursor, backward pagination, distinct, vector ordering, a joined
/// relation table, a function source, includes and relation counts change the
/// SQL or the post-processing in ways the cached replay does not cover (a
/// count's filter binds parameters ahead of the `where`), an offset the dialect
/// writes into the text makes a statement of its own, and the filter must be a
/// flat parametric AND chain.
///
/// The values follow the order the dialect binds them in: the filter's, then
/// the offset, which comes last in the statement because the ordering of a
/// cacheable request binds no parameter: it names columns, or ranks an enum
/// column against labels written into the text.
pub(super) fn find_many_cache_request(
    state: &EngineState,
    model: &ModelIr,
    query_args: &QueryArgs,
) -> Option<(crate::plan_cache::FindManyPlanKey, Vec<Value>)> {
    if query_args.cursor.is_some()
        || query_args.backward
        || query_args.nearest.is_some()
        || query_args.partition.is_some()
        || query_args.join.is_some()
        || query_args.source.is_some()
        || !query_args.distinct.is_empty()
        || !query_args.include.is_empty()
        || !query_args.counts.is_none()
        || query_args
            .skip
            .is_some_and(|skip| !state.dialect().binds_offset(skip))
    {
        return None;
    }

    let (filter_shape, mut params) = match &query_args.filter {
        None => (Vec::new(), Vec::new()),
        Some(filter) => {
            let shape = crate::plan_cache::extract_param_filter(filter)?;
            (
                shape
                    .predicates
                    .iter()
                    .map(|(column, op, variant, folded)| {
                        ((*column).clone(), op.clone(), *variant, *folded)
                    })
                    .collect(),
                shape.values.iter().map(|value| (*value).clone()).collect(),
            )
        }
    };

    if let Some(skip) = query_args.skip {
        params.push(Value::I64(i64::from(skip)));
    }

    let metadata = state.model_metadata(model);
    let selected_logical_fields = if query_args.omit.is_empty() {
        let selected_refs: std::collections::HashSet<&str> =
            query_args.select.iter().map(String::as_str).collect();
        resolved_projection(metadata, &selected_refs)
    } else {
        let mut kept: Vec<String> = metadata
            .scalar_fields()
            .iter()
            .filter(|field| !field.is_left_out(&query_args.omit))
            .map(|field| field.logical_name().to_string())
            .collect();
        kept.sort();
        kept
    };

    Some((
        crate::plan_cache::FindManyPlanKey {
            model_db_name: crate::metadata::model_table(model).to_string(),
            selected_logical_fields,
            filter_shape,
            order_by: query_args
                .order_by
                .iter()
                .map(|order| (order.column.clone(), order.direction))
                .collect(),
            take: query_args.take,
            has_skip: query_args.skip.is_some(),
        },
        params,
    ))
}

/// Build the [`crate::plan_cache::FindUniquePlanKey`] for a request matched
/// by [`crate::plan_cache::extract_simple_eq_filter`].
///
/// The resolved projection is canonicalised (selected fields plus implicit PK
/// fields, sorted) so semantically equivalent inputs share a cache entry.
pub(super) fn find_unique_plan_key(
    model: &ModelIr,
    metadata: &crate::metadata::ModelMetadata,
    selected_fields: &std::collections::HashSet<&str>,
    shape: &crate::plan_cache::EqFilterShape<'_>,
) -> crate::plan_cache::FindUniquePlanKey {
    crate::plan_cache::FindUniquePlanKey {
        model_db_name: crate::metadata::model_table(model).to_string(),
        selected_logical_fields: resolved_projection(metadata, selected_fields),
        filter_columns: shape
            .columns
            .iter()
            .map(|column| (*column).clone())
            .collect(),
    }
}
