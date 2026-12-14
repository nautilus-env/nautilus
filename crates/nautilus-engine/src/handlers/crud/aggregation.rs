//! The `aggregate` and `groupBy` methods: the aggregate functions a request
//! may ask for, and the grouped select they are rendered into.

use std::collections::HashMap;

use nautilus_core::{Expr, Select, SelectCapacity, SelectItem, Value};
use nautilus_protocol::{
    AggregateParams, GroupByParams, ProtocolError, ResultJson, RowFormat, RpcRequest,
    check_protocol_version,
};
use nautilus_schema::ir::{FieldIr, ModelIr, ResolvedFieldType, ScalarType};
use serde_json::Value as JsonValue;

use nautilus_connector::Row;

use crate::conversion::{ValueHint, data_result};
use crate::filter::{
    EnumOrder, aggregate_call, parse_group_by_order_by, parse_having, parse_int,
    qualify_filter_columns,
};
use crate::handlers::crud::source::{ResolvedSource, resolve_source};
use crate::handlers::{get_model_or_error, parse_params};
use crate::state::EngineState;

/// Which scalar types an aggregate function accepts.
///
/// `AVG` and `SUM` are arithmetic: PostgreSQL and MySQL reject a text column
/// outright and SQLite quietly answers 0. `MIN` and `MAX` need an order, and
/// take the fields of [`FieldIr::has_min_and_max`], which the generated
/// `_min` and `_max` inputs list too.
#[derive(Clone, Copy, PartialEq)]
enum AggDomain {
    Numeric,
    Ordered,
}

impl AggDomain {
    fn accepts(self, field: &FieldIr) -> bool {
        match self {
            Self::Numeric => {
                !field.is_array
                    && matches!(field.field_type, ResolvedFieldType::Scalar(scalar) if scalar.is_numeric())
            }
            Self::Ordered => field.has_min_and_max(),
        }
    }

    fn describe(self) -> &'static str {
        match self {
            Self::Numeric => "a numeric",
            Self::Ordered => "an orderable",
        }
    }
}

fn selected_aggregate_fields<'a>(
    value: &'a JsonValue,
    aggregate: &str,
) -> Result<Vec<&'a str>, ProtocolError> {
    if value == &JsonValue::Bool(false) {
        return Ok(Vec::new());
    }
    let fields = value.as_object().ok_or_else(|| {
        ProtocolError::InvalidParams(format!(
            "{aggregate} must be a boolean or an object of field selections"
        ))
    })?;
    let mut selected = Vec::new();
    for (field, flag) in fields {
        let enabled = flag.as_bool().ok_or_else(|| {
            ProtocolError::InvalidParams(format!("{aggregate}.{field} must be a boolean"))
        })?;
        if enabled {
            selected.push(field.as_str());
        }
    }
    Ok(selected)
}

/// Resolve the fields one aggregate applies to.
///
/// `true` means "every field this aggregate can actually be computed over";
/// a named field that the aggregate cannot handle is an error rather than a
/// database-level failure the caller cannot act on.
fn collect_agg_fields(
    model: &ModelIr,
    value: &serde_json::Value,
    agg_key: &str,
    domain: AggDomain,
) -> Result<Vec<String>, ProtocolError> {
    if value.as_bool() == Some(true) {
        return Ok(model
            .scalar_fields()
            .filter(|field| domain.accepts(field))
            .map(|field| field.logical_name.clone())
            .collect());
    }

    let mut fields = Vec::new();
    for field_name in selected_aggregate_fields(value, agg_key)? {
        let field = crate::metadata::resolve_scalar_field(model, field_name).ok_or_else(|| {
            ProtocolError::InvalidParams(format!(
                "{}: model '{}' has no field '{}'",
                agg_key, model.logical_name, field_name
            ))
        })?;
        if !domain.accepts(field) {
            return Err(ProtocolError::InvalidParams(format!(
                "{} needs {} field, and '{}' is not one",
                agg_key,
                domain.describe(),
                field_name
            )));
        }
        fields.push(field_name.to_owned());
    }
    Ok(fields)
}

/// The `args` keys `groupBy` accepts.
const GROUP_BY_ARG_KEYS: [&str; 12] = [
    "by", "where", "having", "take", "skip", "orderBy", "count", "avg", "sum", "min", "max",
    "source",
];

/// The `args` keys `aggregate` accepts: the aggregates, the pre-aggregate
/// filter and the rows' source, with nothing to group or order.
const AGGREGATE_ARG_KEYS: [&str; 7] = ["where", "count", "avg", "sum", "min", "max", "source"];

/// The resolved `source` of an `aggregate` or `groupBy`, when it has one.
fn aggregate_source(
    state: &EngineState,
    model: &ModelIr,
    args: Option<&serde_json::Value>,
) -> Result<Option<ResolvedSource>, ProtocolError> {
    let Some(serde_json::Value::Object(args)) = args else {
        return Ok(None);
    };
    crate::filter::parse_source(args)?
        .map(|spec| resolve_source(state, model, &spec))
        .transpose()
}

fn ensure_aggregate_arg_keys(
    args: Option<&serde_json::Value>,
    method: &str,
    allowed: &[&str],
) -> Result<(), ProtocolError> {
    match args {
        Some(serde_json::Value::Object(map)) => {
            crate::filter::ensure_known_arg_keys(map, method, allowed)
        }
        Some(_) => Err(ProtocolError::InvalidParams(
            "args must be an object".to_string(),
        )),
        None => Ok(()),
    }
}

pub(super) async fn execute_group_by_rows(
    state: &EngineState,
    params: GroupByParams,
) -> Result<Vec<Row>, ProtocolError> {
    check_protocol_version(params.protocol_version)?;
    let tx_id = params.transaction_id;

    let model = get_model_or_error(state, &params.model)?;
    let metadata = state.model_metadata(model);
    let logical_to_db = metadata.logical_to_db();
    let relation_map = state.relation_map_for_model(model)?;
    let args = params.args.as_ref();
    let enum_order = EnumOrder::of(state.dialect());

    ensure_aggregate_arg_keys(args, "groupBy", &GROUP_BY_ARG_KEYS)?;
    let source = aggregate_source(state, model, args)?;

    let take = args
        .and_then(|value| value.get("take"))
        .map(|value| {
            i32::try_from(parse_int(value, "take")?).map_err(|_| {
                ProtocolError::InvalidParams("take must fit in a 32-bit integer".to_string())
            })
        })
        .transpose()?;
    let skip = args
        .and_then(|value| value.get("skip"))
        .map(|value| parse_int(value, "skip"))
        .transpose()?;

    let by_fields = parse_by_fields(args)?;
    for field in &by_fields {
        if !logical_to_db.contains_key(field) {
            return Err(ProtocolError::InvalidParams(format!(
                "groupBy: model '{}' has no field '{field}'",
                model.logical_name
            )));
        }
        crate::filter::ensure_xml_comparable(field, metadata.field_types(), "groupBy")?;
    }

    let qualified_filter = args
        .and_then(|value| value.get("where"))
        .map(|where_val| {
            crate::filter::parse_where_filter(
                where_val,
                relation_map,
                metadata.field_types(),
                crate::filter::SchemaContext::with_state(state),
            )
            .map(|expr| qualify_filter_columns(expr, &model.db_name, logical_to_db))
        })
        .transpose()?;

    let having_expr = args
        .and_then(|value| value.get("having"))
        .map(|value| {
            parse_having(
                value,
                model,
                logical_to_db,
                &by_fields,
                enum_order,
                state.provider(),
            )
        })
        .transpose()?;

    let group_orders = args
        .and_then(|value| value.get("orderBy"))
        .map(|value| parse_group_by_order_by(value, model, logical_to_db, &by_fields, enum_order))
        .transpose()?
        .unwrap_or_default();

    let aggregate_items = build_aggregate_items(model, args, logical_to_db, enum_order)?;
    let row_hints = projection_hints(metadata, &by_fields, &aggregate_items);

    let select = build_group_by_select(GroupBySelect {
        model,
        logical_to_db,
        by_fields: &by_fields,
        aggregate_items,
        filter: qualified_filter,
        source,
        having: having_expr,
        orders: group_orders,
        take,
        skip,
    })?;

    let sql = state
        .dialect()
        .render_select_output_owned(select)
        .map_err(|e| {
            ProtocolError::QueryPlanning(format!("Failed to render groupBy query: {}", e))
        })?;

    let rows = crate::conversion::normalize_rows_with_hints(
        state
            .execute_output_on(&sql, "GroupBy", tx_id.as_deref())
            .await?,
        &row_hints,
    )?;

    Ok(rows
        .into_iter()
        .map(|row| shape_group_row(row, &model.db_name, metadata.db_to_logical()))
        .collect())
}

fn parse_by_fields(args: Option<&serde_json::Value>) -> Result<Vec<String>, ProtocolError> {
    let columns = args
        .and_then(|value| value.get("by"))
        .and_then(|value| value.as_array())
        .filter(|columns| !columns.is_empty())
        .ok_or_else(|| {
            ProtocolError::InvalidParams("groupBy requires at least one field in `by`".to_string())
        })?;
    columns
        .iter()
        .map(|value| {
            value.as_str().map(str::to_owned).ok_or_else(|| {
                ProtocolError::InvalidParams("groupBy `by` items must be field names".to_string())
            })
        })
        .collect()
}

/// The shape an aggregate column should decode to, regardless of what the
/// backend answers with.
///
/// The same query returns a float on SQLite, a numeric string on MySQL and a
/// numeric string on PostgreSQL; hinting the column makes the wire type of an
/// aggregate independent of the provider, exactly as it already is for a model
/// column.
fn aggregate_hint(model: &ModelIr, agg_key: &str, field_name: &str) -> Option<ValueHint> {
    if agg_key == "count" {
        return Some(ValueHint::Int);
    }
    if agg_key == "avg" {
        return Some(ValueHint::Float);
    }

    let field = crate::metadata::resolve_scalar_field(model, field_name)?;

    if agg_key != "sum" {
        return crate::metadata::field_value_hint(field, &HashMap::new(), false);
    }

    match &field.field_type {
        ResolvedFieldType::Scalar(ScalarType::Decimal { .. }) => Some(ValueHint::Decimal),
        ResolvedFieldType::Scalar(ScalarType::Float | ScalarType::Float4) => Some(ValueHint::Float),
        ResolvedFieldType::Scalar(ScalarType::Int | ScalarType::BigInt | ScalarType::SmallInt) => {
            Some(ValueHint::Int)
        }
        _ => None,
    }
}

/// Build the `(alias, expression, hint)` triple for every requested aggregate.
///
/// Aliases carry the aggregate kind (`_count__`, `_avg_`, …) so
/// [`shape_group_row`] can fold the flat result columns back into the nested
/// `_count` / `_avg` / … objects the clients expect.
fn build_aggregate_items(
    model: &ModelIr,
    args: Option<&serde_json::Value>,
    logical_to_db: &HashMap<String, String>,
    enum_order: EnumOrder,
) -> Result<Vec<(String, Expr, Option<ValueHint>)>, ProtocolError> {
    let mut items: Vec<(String, Expr, Option<ValueHint>)> = Vec::new();

    if let Some(count_val) = args.and_then(|value| value.get("count")) {
        if count_val.as_bool() == Some(true) {
            items.push(count_all_item());
        } else {
            for field in selected_aggregate_fields(count_val, "count")? {
                if field == "_all" {
                    items.push(count_all_item());
                } else {
                    if !logical_to_db.contains_key(field) {
                        return Err(ProtocolError::InvalidParams(format!(
                            "count: model '{}' has no field '{field}'",
                            model.logical_name
                        )));
                    }
                    items.push((
                        format!("_count__{}", field),
                        Expr::function_call(
                            "COUNT",
                            vec![aggregate_column(model, logical_to_db, field)],
                        ),
                        Some(ValueHint::Int),
                    ));
                }
            }
        }
    }

    for (agg_key, agg_fn, domain) in [
        ("avg", "AVG", AggDomain::Numeric),
        ("sum", "SUM", AggDomain::Numeric),
        ("min", "MIN", AggDomain::Ordered),
        ("max", "MAX", AggDomain::Ordered),
    ] {
        let Some(agg_val) = args.and_then(|value| value.get(agg_key)) else {
            continue;
        };
        for field in collect_agg_fields(model, agg_val, agg_key, domain)? {
            items.push((
                format!("_{}_{}", agg_key, field),
                aggregate_call(
                    agg_fn,
                    model,
                    &field,
                    aggregate_column(model, logical_to_db, &field),
                    enum_order,
                ),
                aggregate_hint(model, agg_key, &field),
            ));
        }
    }

    Ok(items)
}

/// Decoding hints for the whole projection, in the order
/// [`build_group_by_select`] emits it: the grouped columns first, then the
/// aggregates.
fn projection_hints(
    metadata: &crate::metadata::ModelMetadata,
    by_fields: &[String],
    aggregate_items: &[(String, Expr, Option<ValueHint>)],
) -> Vec<Option<ValueHint>> {
    let mut hints: Vec<Option<ValueHint>> = by_fields
        .iter()
        .map(|field_name| {
            let column = metadata
                .logical_to_db()
                .get(field_name)
                .unwrap_or(field_name);
            metadata
                .scalar_fields()
                .iter()
                .find(|field| field.db_name() == column)
                .and_then(|field| field.hint())
        })
        .collect();
    hints.extend(aggregate_items.iter().map(|(_, _, hint)| hint.clone()));
    hints
}

fn count_all_item() -> (String, Expr, Option<ValueHint>) {
    (
        "_count___all".to_string(),
        Expr::function_call("COUNT", vec![Expr::Star]),
        Some(ValueHint::Int),
    )
}

fn aggregate_column(model: &ModelIr, logical_to_db: &HashMap<String, String>, field: &str) -> Expr {
    Expr::qualified_column(&model.db_name, db_column_for(logical_to_db, field))
}

fn db_column_for(logical_to_db: &HashMap<String, String>, field: &str) -> String {
    logical_to_db
        .get(field)
        .cloned()
        .unwrap_or_else(|| field.to_string())
}

struct GroupBySelect<'a> {
    model: &'a ModelIr,
    logical_to_db: &'a HashMap<String, String>,
    by_fields: &'a [String],
    aggregate_items: Vec<(String, Expr, Option<ValueHint>)>,
    filter: Option<Expr>,
    source: Option<ResolvedSource>,
    having: Option<Expr>,
    orders: Vec<crate::filter::GroupByOrderItem>,
    take: Option<i32>,
    skip: Option<u32>,
}

fn build_group_by_select(spec: GroupBySelect<'_>) -> Result<Select, ProtocolError> {
    use nautilus_core::ColumnMarker;

    let order_by_columns = spec
        .orders
        .iter()
        .filter(|order| matches!(order, crate::filter::GroupByOrderItem::Column(_)))
        .count();

    let mut builder = Select::from_table(crate::metadata::model_table(spec.model)).with_capacity(
        SelectCapacity {
            items: spec.by_fields.len() + spec.aggregate_items.len(),
            order_by_columns,
            order_by_exprs: spec.orders.len() - order_by_columns,
            group_by: spec.by_fields.len(),
            ..SelectCapacity::default()
        },
    );

    for field_name in spec.by_fields {
        let marker = ColumnMarker::new(
            &spec.model.db_name,
            db_column_for(spec.logical_to_db, field_name),
        );
        builder = builder.item(SelectItem::from(marker.clone()));
        builder = builder.group_by_column(marker);
    }

    for (alias, expr, _) in spec.aggregate_items {
        builder = builder.item(SelectItem::computed(expr, alias));
    }

    let filter = match spec.source {
        Some(source) => {
            let (sourced, filter) = source.apply(builder, spec.filter);
            builder = sourced;
            filter
        }
        None => spec.filter,
    };
    if let Some(filter) = filter {
        builder = builder.filter(filter);
    }
    if let Some(having) = spec.having {
        builder = builder.having(having);
    }

    for order in spec.orders {
        builder = match order {
            crate::filter::GroupByOrderItem::Column(order) => {
                builder.order_by(order.column, order.direction)
            }
            crate::filter::GroupByOrderItem::Expr(expr, dir) => builder.order_by_expr(expr, dir),
        };
    }

    if let Some(value) = spec.take {
        builder = builder.take(value);
    }
    if let Some(value) = spec.skip {
        builder = builder.skip(value);
    }

    builder
        .build()
        .map_err(|e| ProtocolError::QueryPlanning(format!("Failed to build groupBy query: {}", e)))
}

/// Fold the flat aggregate columns of one result row into the nested shape the
/// clients consume: grouped columns keep their logical names, `_count__*`,
/// `_avg_*`, … columns become `_count`, `_avg`, … objects.
///
/// A grouped column comes back under its `table__column` alias; only the
/// model's own table prefix is removed, since either name may contain `__`.
fn shape_group_row(row: Row, table: &str, db_to_logical: &HashMap<String, String>) -> Row {
    const AGGREGATE_PREFIXES: [(&str, &str); 4] = [
        ("_avg_", "_avg"),
        ("_sum_", "_sum"),
        ("_min_", "_min"),
        ("_max_", "_max"),
    ];

    let table_prefix = format!("{table}__");
    let mut shaped_row = Row::with_capacity(row.len() + 5);
    let mut count_map = serde_json::Map::new();
    let mut aggregate_maps: [serde_json::Map<String, JsonValue>; 4] = Default::default();

    'columns: for (col_name, value) in row.into_columns_iter() {
        if let Some(rest) = col_name.strip_prefix("_count__") {
            count_map.insert(rest.to_string(), value.to_json_plain());
            continue;
        }
        for (index, (prefix, _)) in AGGREGATE_PREFIXES.iter().enumerate() {
            if let Some(rest) = col_name.strip_prefix(prefix) {
                aggregate_maps[index].insert(rest.to_string(), value.to_json_plain());
                continue 'columns;
            }
        }

        let field_key = col_name
            .strip_prefix(table_prefix.as_str())
            .unwrap_or(col_name.as_ref());
        let field_key = db_to_logical
            .get(field_key)
            .cloned()
            .unwrap_or_else(|| field_key.to_string());
        shaped_row.push_column(field_key, value);
    }

    if !count_map.is_empty() {
        shaped_row.push_column(
            "_count".to_string(),
            Value::Json(JsonValue::Object(count_map)),
        );
    }
    for ((_, key), map) in AGGREGATE_PREFIXES.iter().zip(aggregate_maps) {
        if !map.is_empty() {
            shaped_row.push_column(key.to_string(), Value::Json(JsonValue::Object(map)));
        }
    }

    shaped_row
}

/// Handle `query.aggregate`.
///
/// One aggregate row over the whole filtered set. The select carries no
/// grouping key, so the database returns exactly one row even when the filter
/// matches nothing — the aggregates are then `0` for counts and `NULL` for the
/// rest.
pub(in crate::handlers) async fn handle_aggregate(
    state: &EngineState,
    request: RpcRequest,
) -> Result<ResultJson, ProtocolError> {
    let params: AggregateParams = parse_params(&request, "aggregate")?;
    let format = RowFormat::for_version(params.protocol_version);
    let rows = execute_aggregate_rows(state, params).await?;
    data_result(&rows, format)
}

pub(in crate::handlers) async fn handle_aggregate_typed(
    state: &EngineState,
    params: AggregateParams,
) -> Result<Vec<Row>, ProtocolError> {
    execute_aggregate_rows(state, params).await
}

async fn execute_aggregate_rows(
    state: &EngineState,
    params: AggregateParams,
) -> Result<Vec<Row>, ProtocolError> {
    check_protocol_version(params.protocol_version)?;
    let tx_id = params.transaction_id;

    let model = get_model_or_error(state, &params.model)?;
    let metadata = state.model_metadata(model);
    let logical_to_db = metadata.logical_to_db();
    let relation_map = state.relation_map_for_model(model)?;
    let args = params.args.as_ref();

    ensure_aggregate_arg_keys(args, "aggregate", &AGGREGATE_ARG_KEYS)?;
    let source = aggregate_source(state, model, args)?;

    let aggregate_items =
        build_aggregate_items(model, args, logical_to_db, EnumOrder::of(state.dialect()))?;
    if aggregate_items.is_empty() {
        return Err(ProtocolError::InvalidParams(
            "aggregate requires at least one of count, avg, sum, min, max".to_string(),
        ));
    }

    let qualified_filter = args
        .and_then(|value| value.get("where"))
        .map(|where_val| {
            crate::filter::parse_where_filter(
                where_val,
                relation_map,
                metadata.field_types(),
                crate::filter::SchemaContext::with_state(state),
            )
            .map(|expr| qualify_filter_columns(expr, &model.db_name, logical_to_db))
        })
        .transpose()?;

    let row_hints = projection_hints(metadata, &[], &aggregate_items);

    let select = build_group_by_select(GroupBySelect {
        model,
        logical_to_db,
        by_fields: &[],
        aggregate_items,
        filter: qualified_filter,
        source,
        having: None,
        orders: Vec::new(),
        take: None,
        skip: None,
    })?;

    let sql = state
        .dialect()
        .render_select_output_owned(select)
        .map_err(|e| {
            ProtocolError::QueryPlanning(format!("Failed to render aggregate query: {}", e))
        })?;

    let rows = crate::conversion::normalize_rows_with_hints(
        state
            .execute_output_on(&sql, "Aggregate", tx_id.as_deref())
            .await?,
        &row_hints,
    )?;

    Ok(rows
        .into_iter()
        .map(|row| shape_group_row(row, &model.db_name, metadata.db_to_logical()))
        .collect())
}

/// Handle `query.groupBy`.
pub(in crate::handlers) async fn handle_group_by(
    state: &EngineState,
    request: RpcRequest,
) -> Result<ResultJson, ProtocolError> {
    let params: GroupByParams = parse_params(&request, "groupBy")?;
    let format = RowFormat::for_version(params.protocol_version);
    let rows = execute_group_by_rows(state, params).await?;
    data_result(&rows, format)
}

pub(in crate::handlers) async fn handle_group_by_embedded(
    state: &EngineState,
    request: RpcRequest,
) -> Result<Vec<Row>, ProtocolError> {
    let params: GroupByParams = parse_params(&request, "groupBy")?;
    execute_group_by_rows(state, params).await
}

pub(in crate::handlers) async fn handle_group_by_typed(
    state: &EngineState,
    params: GroupByParams,
) -> Result<Vec<Row>, ProtocolError> {
    execute_group_by_rows(state, params).await
}
