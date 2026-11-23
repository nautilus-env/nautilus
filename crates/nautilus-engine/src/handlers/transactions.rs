//! Transaction handlers: start, commit, rollback, batch.

use nautilus_protocol::{
    BatchOperation, ProtocolError, RpcId, RpcRequest, TransactionBatchParams,
    TransactionBatchResult, TransactionCommitParams, TransactionCommitResult,
    TransactionRollbackParams, TransactionRollbackResult, TransactionStartParams,
    TransactionStartResult, check_protocol_version,
};

use super::{dispatch, parse_params};
use crate::state::EngineState;

/// Prefix of the only methods a batch may run.
const BATCHABLE_METHOD_PREFIX: &str = "query.";

/// Serialize a transaction result with `serde_json`, the only serializer that
/// writes the `RawValue`s of [`TransactionBatchResult`] verbatim (`sonic_rs`
/// wraps each one in an object).
fn serialize_result<T: serde::Serialize>(
    result: &T,
    context: &str,
) -> Result<Box<serde_json::value::RawValue>, ProtocolError> {
    serde_json::value::to_raw_value(result)
        .map_err(|e| ProtocolError::Internal(format!("Failed to serialize {context}: {}", e)))
}

/// Handle `transaction.start`.
///
/// Begins a new database transaction with an optional isolation level and timeout.
/// Returns `TransactionStartResult { id }` containing the generated UUID.
pub(super) async fn handle_transaction_start(
    state: &EngineState,
    request: RpcRequest,
) -> Result<Box<serde_json::value::RawValue>, ProtocolError> {
    let params: TransactionStartParams = parse_params(&request, "transactionStart")?;
    check_protocol_version(params.protocol_version)?;

    let timeout = std::time::Duration::from_millis(params.timeout_ms.unwrap_or(5000));

    let tx_id = uuid::Uuid::new_v4().to_string();
    tracing::debug!(transaction_id = %tx_id, "starting transaction");

    state
        .begin_transaction(tx_id.clone(), timeout, params.isolation_level)
        .await?;

    serialize_result(
        &TransactionStartResult { id: tx_id },
        "transaction.start result",
    )
}

/// Handle `transaction.commit` — commits the transaction identified by `id`.
pub(super) async fn handle_transaction_commit(
    state: &EngineState,
    request: RpcRequest,
) -> Result<Box<serde_json::value::RawValue>, ProtocolError> {
    let params: TransactionCommitParams = parse_params(&request, "transactionCommit")?;
    check_protocol_version(params.protocol_version)?;

    tracing::debug!(transaction_id = %params.id, "committing transaction");

    state.commit_transaction(&params.id).await?;

    serialize_result(&TransactionCommitResult {}, "transaction.commit result")
}

/// Handle `transaction.rollback` — rolls back the transaction identified by `id`.
pub(super) async fn handle_transaction_rollback(
    state: &EngineState,
    request: RpcRequest,
) -> Result<Box<serde_json::value::RawValue>, ProtocolError> {
    let params: TransactionRollbackParams = parse_params(&request, "transactionRollback")?;
    check_protocol_version(params.protocol_version)?;

    tracing::debug!(transaction_id = %params.id, "rolling back transaction");

    state.rollback_transaction(&params.id).await?;

    serialize_result(&TransactionRollbackResult {}, "transaction.rollback result")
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
) -> Result<Box<serde_json::value::RawValue>, ProtocolError> {
    let params: TransactionBatchParams = parse_params(&request, "transactionBatch")?;
    check_protocol_version(params.protocol_version)?;

    for (index, operation) in params.operations.iter().enumerate() {
        ensure_batchable(index, operation)?;
    }

    let timeout = std::time::Duration::from_millis(params.timeout_ms.unwrap_or(5000));

    let tx_id = uuid::Uuid::new_v4().to_string();
    tracing::debug!(
        transaction_id = %tx_id,
        operations = params.operations.len(),
        "starting batch transaction"
    );

    state
        .begin_transaction(tx_id.clone(), timeout, params.isolation_level)
        .await?;

    let mut results: Vec<Box<serde_json::value::RawValue>> =
        Vec::with_capacity(params.operations.len());

    for (i, op) in params.operations.into_iter().enumerate() {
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
                let _ = state.rollback_transaction(&tx_id).await;
                return Err(ProtocolError::BatchOperationFailed {
                    index: i,
                    method,
                    source: Box::new(e),
                });
            }
        }
    }

    state.commit_transaction(&tx_id).await?;

    serialize_result(
        &TransactionBatchResult { results },
        "transaction.batch result",
    )
}
