//! `query.delete` and `query.deleteMany`: removing the rows a filter matches.
//!
//! `deleteMany` is the same operation with `return_data` pinned off, so the
//! `RETURNING` projection is never emitted and the answer is the affected-row
//! count alone. Without `RETURNING` the rows are read before the statement
//! runs, on its transaction, since afterwards they are gone.

use nautilus_core::{Delete, DeleteCapacity};
use nautilus_protocol::{
    DeleteManyParams, DeleteParams, ProtocolError, ResultJson, RowFormat, RpcRequest,
    check_protocol_version,
};

use crate::conversion::{count_result, mutation_result};
use crate::handlers::crud::common::{
    MutationResultData, ensure_single_record_filter, execute_mutation_result, left_out_columns,
    parse_optional_model_filter,
};
use crate::handlers::crud::read::find_rows_by_expr;
use crate::handlers::{get_writable_model_or_error, parse_params};
use crate::state::EngineState;

pub(in crate::handlers::crud) async fn execute_delete(
    state: &EngineState,
    params: DeleteParams,
) -> Result<MutationResultData, ProtocolError> {
    check_protocol_version(params.protocol_version)?;
    let model = get_writable_model_or_error(state, &params.model)?;
    let tx_id = params.transaction_id;
    let metadata = state.model_metadata(model);

    let qualified_filter = parse_optional_model_filter(
        model,
        &params.filter,
        metadata.field_types(),
        metadata.logical_to_db(),
    )?;

    let returns_inline = params.return_data && state.dialect().supports_returning();

    let mut builder =
        Delete::from_table(crate::metadata::model_table(model)).with_capacity(DeleteCapacity {
            returning: usize::from(returns_inline) * metadata.scalar_markers().len(),
        });
    if let Some(filter) = qualified_filter.clone() {
        builder = builder.filter(filter);
    }

    if returns_inline {
        builder = builder.returning(metadata.scalar_markers().to_vec());
    }

    let delete = builder
        .build()
        .map_err(|e| ProtocolError::QueryPlanning(format!("Failed to build delete: {}", e)))?;

    let sql = state
        .dialect()
        .render_delete_output_owned(delete)
        .map_err(|e| ProtocolError::QueryPlanning(format!("Failed to render SQL: {}", e)))?;

    if returns_inline || !params.return_data {
        return execute_mutation_result(
            state,
            &sql,
            "Delete",
            tx_id.as_deref(),
            metadata.scalar_hints(),
            returns_inline,
        )
        .await;
    }

    state
        .in_transaction(tx_id.as_deref(), |tx| async move {
            let rows = find_rows_by_expr(state, model, qualified_filter, None, Some(&tx)).await?;
            state.execute_affected_on(&sql, "Delete", Some(&tx)).await?;
            Ok(MutationResultData::Rows(rows))
        })
        .await
}

/// [`execute_delete`] for a caller that answers with the returned rows, which
/// leave out the columns the result omits.
async fn delete_result(
    state: &EngineState,
    params: DeleteParams,
) -> Result<MutationResultData, ProtocolError> {
    let hidden = left_out_columns(state, &params.model, params.omit.as_ref())?;
    Ok(execute_delete(state, params)
        .await?
        .without_columns(&hidden))
}

/// Handle `query.delete`.
pub(in crate::handlers) async fn handle_delete(
    state: &EngineState,
    request: RpcRequest,
) -> Result<ResultJson, ProtocolError> {
    let params: DeleteParams = parse_params(&request, "delete")?;
    ensure_single_record_filter("delete", &params.filter)?;

    let format = RowFormat::for_version(params.protocol_version);
    match delete_result(state, params).await? {
        MutationResultData::Rows(rows) => mutation_result(&rows, format),
        MutationResultData::Count(count) => count_result(count),
    }
}

/// Handle `query.deleteMany`. See [`super::update::handle_update_many`].
pub(in crate::handlers) async fn handle_delete_many(
    state: &EngineState,
    request: RpcRequest,
) -> Result<ResultJson, ProtocolError> {
    let params: DeleteManyParams = parse_params(&request, "deleteMany")?;

    count_result(execute_delete_many(state, params).await?)
}

pub(in crate::handlers) async fn handle_delete_many_typed(
    state: &EngineState,
    params: DeleteManyParams,
) -> Result<usize, ProtocolError> {
    execute_delete_many(state, params).await
}

async fn execute_delete_many(
    state: &EngineState,
    params: DeleteManyParams,
) -> Result<usize, ProtocolError> {
    Ok(execute_delete(
        state,
        DeleteParams {
            protocol_version: params.protocol_version,
            model: params.model,
            filter: params.filter,
            transaction_id: params.transaction_id,
            return_data: false,
            omit: None,
        },
    )
    .await?
    .into_count())
}
