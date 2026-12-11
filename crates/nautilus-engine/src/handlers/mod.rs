//! RPC request dispatch.
//!
//! [`handle_request`] and [`handle_request_inline`] answer a request that
//! arrived over the wire; `dispatch` is the routing table they and
//! `transactions::handle_transaction_batch` share. The handlers themselves
//! live in `crud` for the model methods, `service` for the methods about
//! the engine and `transactions` for the transaction lifecycle, while
//! `embedded` holds the in-process entry points of the Rust client.

use nautilus_protocol::wire::{err, ok};
use nautilus_protocol::{
    ENGINE_HANDSHAKE, ENGINE_METRICS, EXECUTE_RAW, ProtocolError, QUERY_AGGREGATE,
    QUERY_CALL_FUNCTION, QUERY_CALL_PROCEDURE, QUERY_COUNT, QUERY_CREATE, QUERY_CREATE_MANY,
    QUERY_DELETE, QUERY_DELETE_MANY, QUERY_EXPLAIN, QUERY_FIND_FIRST, QUERY_FIND_FIRST_OR_THROW,
    QUERY_FIND_MANY, QUERY_FIND_UNIQUE, QUERY_FIND_UNIQUE_OR_THROW, QUERY_GROUP_BY, QUERY_RAW,
    QUERY_UPDATE, QUERY_UPDATE_MANY, QUERY_UPSERT, ResultJson, RpcError, RpcId, RpcRequest,
    RpcResponse, SCHEMA_VALIDATE, TRANSACTION_BATCH, TRANSACTION_COMMIT, TRANSACTION_ROLLBACK,
    TRANSACTION_START,
};
use tokio::sync::mpsc;
use tracing::Instrument;

use crate::observability;
use crate::state::EngineState;
use crate::transport::Outgoing;

pub(crate) mod crud;
mod embedded;
mod request;
mod service;
mod transactions;

pub use embedded::{
    EmbeddedResponse, engine_metrics_typed, handle_aggregate_typed, handle_count_typed,
    handle_create_many_typed, handle_create_typed, handle_delete_many_typed, handle_explain_typed,
    handle_find_many_typed, handle_find_unique_typed, handle_group_by_typed,
    handle_request_embedded, handle_update_many_typed, handle_update_typed, handle_upsert_typed,
};

pub(super) use request::{
    field_marker, get_model_or_error, get_writable_model_or_error, parse_params,
};

#[cfg(test)]
pub(super) use request::build_field_type_map;

/// Dispatch RPC request to the appropriate handler.
///
/// `tx` is the transport's outgoing channel — forwarded to `handle_find_many`
/// so that it can emit partial (chunked) responses before returning the final
/// chunk.
///
/// While slow-statement logging is on or spans are exported, the request runs
/// in a `request` span carrying its JSON-RPC id and method. The transport
/// answers requests concurrently and many of them render the same statement
/// text, so the span is what ties a slow-statement record, or an exported
/// statement span, to the request that ran it; an exported one continues the
/// trace the client sent in `traceContext`. With neither on there is nothing
/// to attribute and no span is built, which keeps its cost off the default
/// path.
pub async fn handle_request(
    state: &EngineState,
    request: RpcRequest,
    tx: mpsc::Sender<Outgoing>,
) -> RpcResponse {
    let span = if observability::exports_traces() {
        let span = tracing::info_span!(
            "request",
            id = %WireId(&request.id),
            method = %request.method,
            otel.name = %request.method,
            otel.kind = "server",
            otel.status_code = tracing::field::Empty,
            otel.status_description = tracing::field::Empty,
            rpc.system = "jsonrpc",
            rpc.method = %request.method,
            rpc.jsonrpc.error_code = tracing::field::Empty,
        );
        observability::continue_trace(&span, request.trace_context.as_ref());
        span
    } else if state.logs_slow_statements() {
        tracing::info_span!("request", id = %WireId(&request.id), method = %request.method)
    } else {
        tracing::Span::none()
    };
    let id = request.id.clone();
    let response = observability::with_request_id(
        id,
        answer_request(state, request, tx).instrument(span.clone()),
    )
    .await;
    if let Some(error) = &response.error {
        span.record("rpc.jsonrpc.error_code", error.code);
        observability::record_span_error(&span, &error.message);
    }
    response
}

async fn answer_request(
    state: &EngineState,
    request: RpcRequest,
    tx: mpsc::Sender<Outgoing>,
) -> RpcResponse {
    let id = request.id.clone();

    if request.method == QUERY_FIND_MANY {
        let started = std::time::Instant::now();
        let result = crud::handle_find_many(state, request, Some(tx)).await;
        state.record_request(QUERY_FIND_MANY, started.elapsed(), result.is_err());
        return response_from_result(id, result);
    }

    response_from_result(id, dispatch(state, request).await)
}

/// Handle an in-process request without allocating a response channel.
///
/// This is intended for embedded callers that only consume the final response
/// and do not use chunked `findMany` partials.
pub async fn handle_request_inline(state: &EngineState, request: RpcRequest) -> RpcResponse {
    let id = request.id.clone();
    response_from_result(id, dispatch(state, request).await)
}

/// A request id as the client wrote it, for log fields.
struct WireId<'a>(&'a Option<RpcId>);

impl std::fmt::Display for WireId<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            Some(RpcId::Number(n)) => write!(f, "{n}"),
            Some(RpcId::String(s)) => write!(f, "{s:?}"),
            Some(RpcId::Null) | None => f.write_str("null"),
        }
    }
}

fn response_from_result(
    id: Option<nautilus_protocol::RpcId>,
    result: Result<ResultJson, ProtocolError>,
) -> RpcResponse {
    match result {
        Ok(value) => ok(id, value),
        Err(protocol_error) => {
            let rpc_error: RpcError = protocol_error.into();
            err(id, rpc_error.code, rpc_error.message, rpc_error.data)
        }
    }
}

/// Inner dispatch: route method name to handler, returning a raw Result.
///
/// Extracted so that [`transactions::handle_transaction_batch`] can re-use the
/// same routing table without constructing full RPC responses.
pub(super) async fn dispatch(
    state: &EngineState,
    request: RpcRequest,
) -> Result<ResultJson, ProtocolError> {
    let started = std::time::Instant::now();
    let method = request.method.clone();
    let result = dispatch_inner(state, request).await;
    state.record_request(&method, started.elapsed(), result.is_err());
    result
}

pub(super) async fn dispatch_inner(
    state: &EngineState,
    request: RpcRequest,
) -> Result<ResultJson, ProtocolError> {
    match request.method.as_str() {
        ENGINE_HANDSHAKE => service::handle_handshake(state, request).await,
        SCHEMA_VALIDATE => service::handle_schema_validate(state, request).await,
        ENGINE_METRICS => service::handle_engine_metrics(state, request).await,
        QUERY_FIND_MANY => crud::handle_find_many(state, request, None).await,
        QUERY_FIND_FIRST => crud::handle_find_first(state, request).await,
        QUERY_FIND_UNIQUE => crud::handle_find_unique(state, request).await,
        QUERY_FIND_UNIQUE_OR_THROW => crud::handle_find_unique_or_throw(state, request).await,
        QUERY_FIND_FIRST_OR_THROW => crud::handle_find_first_or_throw(state, request).await,
        QUERY_CREATE => crud::handle_create(state, request).await,
        QUERY_CREATE_MANY => crud::handle_create_many(state, request).await,
        QUERY_UPDATE => crud::handle_update(state, request).await,
        QUERY_UPDATE_MANY => crud::handle_update_many(state, request).await,
        QUERY_UPSERT => crud::handle_upsert(state, request).await,
        QUERY_DELETE => crud::handle_delete(state, request).await,
        QUERY_DELETE_MANY => crud::handle_delete_many(state, request).await,
        QUERY_COUNT => crud::handle_count(state, request).await,
        QUERY_GROUP_BY => crud::handle_group_by(state, request).await,
        QUERY_AGGREGATE => crud::handle_aggregate(state, request).await,
        QUERY_EXPLAIN => crud::handle_explain(state, request).await,
        QUERY_RAW => crud::handle_query_raw(state, request).await,
        EXECUTE_RAW => crud::handle_execute_raw(state, request).await,
        QUERY_CALL_FUNCTION => crud::handle_call_function(state, request).await,
        QUERY_CALL_PROCEDURE => crud::handle_call_procedure(state, request).await,
        TRANSACTION_START => transactions::handle_transaction_start(state, request).await,
        TRANSACTION_COMMIT => transactions::handle_transaction_commit(state, request).await,
        TRANSACTION_ROLLBACK => transactions::handle_transaction_rollback(state, request).await,
        TRANSACTION_BATCH => transactions::handle_transaction_batch(state, request).await,
        "transaction.batchInTransaction" => {
            transactions::handle_batch_in_transaction(state, request).await
        }
        _ => Err(ProtocolError::InvalidMethod(request.method)),
    }
}
