//! `findMany` and `findFirst`.
//!
//! The RPC, embedded and typed entry points differ only in how they obtain
//! their arguments: each parses its own params, then hands a [`QueryArgs`] to
//! the shared executor, which runs the plan and hydrates relation includes.

use std::sync::Arc;

use nautilus_connector::Row;
use nautilus_dialect::{Sql, SqlOutput};
use nautilus_protocol::{
    FindFirstParams, FindManyParams, ProtocolError, ResultJson, RowFormat, RpcRequest,
    check_protocol_version,
};
use nautilus_schema::ir::ModelIr;
use tokio::sync::mpsc;

use super::plan::{build_find_many_plan, find_many_cache_request};
use super::stream;
use crate::conversion::hydrated::HydratedRows;
use crate::conversion::{ResultRows, data_result, normalize_rows_with_hints};
use crate::filter::{QueryArgs, SchemaContext};
use crate::handlers::crud::include::hydrate_rows_with_includes;
use crate::handlers::{get_model_or_error, parse_params};
use crate::plan_cache::CachedReadPlan;
use crate::state::EngineState;
use crate::transport::Outgoing;

/// Run a parsed `findMany`, from either the plan cache or a freshly built
/// plan, and apply the transformations the plan could not push into the SQL,
/// relation includes among them.
pub(in crate::handlers::crud) async fn execute_find_many_rows(
    state: &EngineState,
    model: &ModelIr,
    query_args: QueryArgs,
    tx_id: Option<&str>,
) -> Result<HydratedRows, ProtocolError> {
    if let Some((cache_key, params)) = find_many_cache_request(state, model, &query_args) {
        if let Some(plan) = state.plan_cache().get_find_many(&cache_key) {
            let mut sql = Sql::new(plan.sql_text.clone(), params);
            sql.persistent = plan.persistent;
            let sql = SqlOutput {
                sql,
                aliases: plan.result_aliases.clone(),
            };
            return normalize_rows_with_hints(
                state.execute_output_on(&sql, "Query", tx_id).await?,
                &plan.row_hints,
            )
            .map(HydratedRows::flat);
        }

        let plan = build_find_many_plan(state, model, query_args)?;
        state.plan_cache().insert_find_many(
            cache_key,
            Arc::new(CachedReadPlan {
                sql_text: plan.sql.text.clone(),
                result_aliases: plan.sql.aliases.clone(),
                row_hints: plan.row_hints.clone(),
                persistent: plan.sql.persistent,
            }),
        );
        return normalize_rows_with_hints(
            state.execute_output_on(&plan.sql, "Query", tx_id).await?,
            &plan.row_hints,
        )
        .map(HydratedRows::flat);
    }

    let plan = build_find_many_plan(state, model, query_args)?;
    let mut rows = normalize_rows_with_hints(
        state.execute_output_on(&plan.sql, "Query", tx_id).await?,
        &plan.row_hints,
    )?;

    if let Some(distinct) = plan.distinct.as_ref() {
        rows = distinct.apply(rows);
    }

    if plan.backward {
        rows.reverse();
    }

    let mut rows = hydrate_rows_with_includes(state, model, rows, &plan.include, tx_id).await?;
    rows.drop_columns(&plan.hidden);
    Ok(rows)
}

/// The rows a `findMany` or `findFirst` answers with, and the format of the
/// request.
pub(super) struct FoundRows {
    pub(super) rows: HydratedRows,
    pub(super) format: RowFormat,
}

pub(super) async fn execute_find_many_params(
    state: &EngineState,
    params: FindManyParams,
    first_only: bool,
) -> Result<FoundRows, ProtocolError> {
    check_protocol_version(params.protocol_version)?;
    let tx_id = params.transaction_id;

    let model = get_model_or_error(state, &params.model)?;
    let metadata = state.model_metadata(model);
    let relation_map = state.relation_map_for_model(model)?;
    let mut query_args = QueryArgs::parse_with_context(
        params.args,
        relation_map,
        metadata.field_types(),
        SchemaContext::with_state(state),
    )?;
    if first_only {
        query_args.take = Some(query_args.take.unwrap_or(1).min(1));
    }

    let rows = execute_find_many_rows(state, model, query_args, tx_id.as_deref()).await?;
    Ok(FoundRows {
        rows,
        format: RowFormat::for_version(params.protocol_version),
    })
}

pub(in crate::handlers) async fn execute_find_many_typed(
    state: &EngineState,
    model_name: &str,
    args: &nautilus_core::FindManyArgs,
    transaction_id: Option<&str>,
) -> Result<Vec<Row>, ProtocolError> {
    let model = get_model_or_error(state, model_name)?;
    let metadata = state.model_metadata(model);
    let query_args = QueryArgs::from_find_many_args(args, metadata.field_types())?;

    execute_find_many_rows(state, model, query_args, transaction_id)
        .await
        .map(HydratedRows::into_rows)
}

/// Handle `query.findMany`.
///
/// Builds a SELECT for the requested model, applying optional `where`, `orderBy`,
/// `take`, `skip`, `cursor`, `distinct`, `select`, and `include` arguments.
/// Relation includes are hydrated after the parent rows load so child ordering
/// and pagination execute on the related query before serialization.
/// Answers with the rows in the format of the request's protocol version.
/// Supports transactional execution via `transactionId`.
///
/// When the client sets `chunkSize` and the dispatcher provided a response
/// channel, the reply is chunked: a request [`stream::is_streamable`] accepts
/// emits its chunks as rows arrive, the rest are chunked after the fact.
pub(in crate::handlers) async fn handle_find_many(
    state: &EngineState,
    request: RpcRequest,
    sender: Option<mpsc::Sender<Outgoing>>,
) -> Result<ResultJson, ProtocolError> {
    let params: FindManyParams = parse_params(&request, "findMany")?;
    let request_id = request.id;
    let sender = sender.filter(|_| request_id.is_some());

    if params.chunk_size == Some(0) {
        return Err(ProtocolError::InvalidParams(
            "chunkSize must be at least 1".to_string(),
        ));
    }
    let chunk_size = params.chunk_size;
    check_protocol_version(params.protocol_version)?;
    let format = RowFormat::for_version(params.protocol_version);
    let tx_id = params.transaction_id;
    let model = get_model_or_error(state, &params.model)?;
    let metadata = state.model_metadata(model);
    let relation_map = state.relation_map_for_model(model)?;
    let query_args = QueryArgs::parse_with_context(
        params.args,
        relation_map,
        metadata.field_types(),
        SchemaContext::with_state(state),
    )?;

    let streamable =
        chunk_size.is_some() && sender.is_some() && stream::is_streamable(state, &query_args);

    if streamable {
        let plan = build_find_many_plan(state, model, query_args)?;
        return stream::stream_find_many_chunked(
            state,
            plan,
            tx_id.as_deref(),
            chunk_size.expect("checked above"),
            request_id,
            sender.expect("checked above"),
            format,
        )
        .await;
    }

    let rows = execute_find_many_rows(state, model, query_args, tx_id.as_deref()).await?;

    if let (Some(size), Some(channel)) = (chunk_size, sender)
        && let Some(last) =
            stream::emit_buffered_chunks(ResultRows::from(&rows), size, request_id, channel, format)
                .await?
    {
        return Ok(last);
    }

    data_result(&rows, format)
}

pub(in crate::handlers) async fn handle_find_many_embedded(
    state: &EngineState,
    request: RpcRequest,
) -> Result<Vec<Row>, ProtocolError> {
    let params: FindManyParams = parse_params(&request, "findMany")?;
    Ok(execute_find_many_params(state, params, false)
        .await?
        .rows
        .into_rows())
}

/// The rows of a `findFirst`: a `findMany` capped at one row.
async fn find_first_rows(
    state: &EngineState,
    request: RpcRequest,
) -> Result<FoundRows, ProtocolError> {
    let params: FindFirstParams = parse_params(&request, "findFirst")?;

    let find_many_params = FindManyParams {
        protocol_version: params.protocol_version,
        model: params.model,
        args: params
            .args
            .map(|mut value| {
                if let serde_json::Value::Object(ref mut map) = value {
                    map.entry("take").or_insert(serde_json::json!(1));
                }
                value
            })
            .or_else(|| Some(serde_json::json!({ "take": 1 }))),
        transaction_id: params.transaction_id,
        chunk_size: None,
    };

    execute_find_many_params(state, find_many_params, true).await
}

/// Handle `query.findFirst`.
pub(in crate::handlers) async fn handle_find_first(
    state: &EngineState,
    request: RpcRequest,
) -> Result<ResultJson, ProtocolError> {
    let found = find_first_rows(state, request).await?;
    data_result(&found.rows, found.format)
}

/// Handle `query.findFirstOrThrow`.
pub(in crate::handlers) async fn handle_find_first_or_throw(
    state: &EngineState,
    request: RpcRequest,
) -> Result<ResultJson, ProtocolError> {
    let found = find_first_rows(state, request).await?;
    if found.rows.is_empty() {
        return Err(ProtocolError::RecordNotFound(
            "findFirstOrThrow: no record found matching the given filter".to_string(),
        ));
    }
    data_result(&found.rows, found.format)
}
