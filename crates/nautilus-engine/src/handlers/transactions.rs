//! Transaction handlers: start, commit, rollback, batch.

use nautilus_protocol::{
    BatchOperation, ProtocolError, ResultJson, RpcId, RpcRequest, TransactionBatchParams,
    TransactionBatchResult, TransactionCommitParams, TransactionCommitResult,
    TransactionRollbackParams, TransactionRollbackResult, TransactionStartParams,
    TransactionStartResult, check_protocol_version,
};

use super::{dispatch, parse_params};
use crate::conversion::result_json;
use crate::state::EngineState;

/// Prefix of the only methods a batch may run.
const BATCHABLE_METHOD_PREFIX: &str = "query.";

/// Handle `transaction.start`.
///
/// Begins a new database transaction with an optional isolation level and timeout.
/// Returns `TransactionStartResult { id }` containing the generated UUID.
pub(super) async fn handle_transaction_start(
    state: &EngineState,
    request: RpcRequest,
) -> Result<ResultJson, ProtocolError> {
    let params: TransactionStartParams = parse_params(&request, "transactionStart")?;
    check_protocol_version(params.protocol_version)?;

    let timeout = std::time::Duration::from_millis(params.timeout_ms.unwrap_or(5000));

    let tx_id = uuid::Uuid::new_v4().to_string();
    tracing::debug!(transaction_id = %tx_id, "starting transaction");

    state
        .begin_transaction(tx_id.clone(), timeout, params.isolation_level)
        .await?;

    result_json(&TransactionStartResult { id: tx_id })
}

/// Handle `transaction.commit` — commits the transaction identified by `id`.
pub(super) async fn handle_transaction_commit(
    state: &EngineState,
    request: RpcRequest,
) -> Result<ResultJson, ProtocolError> {
    let params: TransactionCommitParams = parse_params(&request, "transactionCommit")?;
    check_protocol_version(params.protocol_version)?;

    tracing::debug!(transaction_id = %params.id, "committing transaction");

    state.commit_transaction(&params.id).await?;

    result_json(&TransactionCommitResult {})
}

/// Handle `transaction.rollback` — rolls back the transaction identified by `id`.
pub(super) async fn handle_transaction_rollback(
    state: &EngineState,
    request: RpcRequest,
) -> Result<ResultJson, ProtocolError> {
    let params: TransactionRollbackParams = parse_params(&request, "transactionRollback")?;
    check_protocol_version(params.protocol_version)?;

    tracing::debug!(transaction_id = %params.id, "rolling back transaction");

    state.rollback_transaction(&params.id).await?;

    result_json(&TransactionRollbackResult {})
}

/// Refuse an operation that would escape the batch transaction: anything but a
/// `query.*` method, or params that are not an object and so cannot carry the
/// batch's `transactionId`.
fn ensure_batchable(index: usize, operation: &BatchOperation) -> Result<(), ProtocolError> {
    if !operation.method.starts_with(BATCHABLE_METHOD_PREFIX) {
        return Err(ProtocolError::InvalidParams(format!(
            "transaction.batch operation {index} uses '{}'; only query.* methods can run in a batch",
            operation.method
        )));
    }
    if !operation.params.is_object() {
        return Err(ProtocolError::InvalidParams(format!(
            "transaction.batch operation {index} ('{}') must have an object as params",
            operation.method
        )));
    }
    Ok(())
}

/// Handle `transaction.batch`.
///
/// Runs a sequence of operations inside a single auto-managed transaction.
/// If any operation fails the transaction is rolled back and the error is returned.
/// On success all results are committed and returned in order.
pub(super) async fn handle_transaction_batch(
    state: &EngineState,
    request: RpcRequest,
) -> Result<ResultJson, ProtocolError> {
    let params: TransactionBatchParams = parse_params(&request, "transactionBatch")?;
    check_protocol_version(params.protocol_version)?;

    let timeout = std::time::Duration::from_millis(params.timeout_ms.unwrap_or(5000));

    validate_batch(&params.operations)?;
    let results = state
        .in_new_transaction(Some(timeout), params.isolation_level, |tx_id| {
            run_batch_operations(state, params.operations, tx_id)
        })
        .await?;
    Ok(TransactionBatchResult { results }.to_result_json())
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct BatchInTransactionParams {
    protocol_version: u32,
    transaction_id: String,
    operations: Vec<BatchOperation>,
}

/// Run a batch in a transaction whose caller decides when to commit.
pub(super) async fn handle_batch_in_transaction(
    state: &EngineState,
    request: RpcRequest,
) -> Result<ResultJson, ProtocolError> {
    let params: BatchInTransactionParams = parse_params(&request, "transactionBatchInTransaction")?;
    check_protocol_version(params.protocol_version)?;
    validate_batch(&params.operations)?;
    let results = run_batch_operations(state, params.operations, params.transaction_id).await?;
    Ok(TransactionBatchResult { results }.to_result_json())
}

fn validate_batch(operations: &[BatchOperation]) -> Result<(), ProtocolError> {
    for (index, operation) in operations.iter().enumerate() {
        ensure_batchable(index, operation)?;
    }
    Ok(())
}

async fn run_batch_operations(
    state: &EngineState,
    operations: Vec<BatchOperation>,
    tx_id: String,
) -> Result<Vec<ResultJson>, ProtocolError> {
    let mut results = Vec::with_capacity(operations.len());
    for (i, op) in operations.into_iter().enumerate() {
        let BatchOperation { method, mut params } = op;
        if let serde_json::Value::Object(ref mut m) = params {
            m.insert("transactionId".into(), serde_json::json!(tx_id));
        }

        let sub_request = RpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(RpcId::Number(i as i64)),
            method: method.clone(),
            params: serde_json::value::to_raw_value(&params).map_err(|e| {
                ProtocolError::Internal(format!("Failed to serialize batch op params: {}", e))
            })?,
            trace_context: None,
        };

        match Box::pin(dispatch(state, sub_request)).await {
            Ok(value) => results.push(value),
            Err(e) => {
                tracing::warn!(
                    transaction_id = %tx_id,
                    operation = i,
                    method = %method,
                    error = ?e,
                    "batch operation failed, rolling back"
                );
                return Err(ProtocolError::BatchOperationFailed {
                    index: i,
                    method,
                    source: Box::new(e),
                });
            }
        }
    }

    Ok(results)
}
