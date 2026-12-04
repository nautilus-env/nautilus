//! `query.update` and `query.updateMany`: assignments over the rows a filter
//! matches.
//!
//! `updateMany` is the same operation with `return_data` pinned off, so the
//! `RETURNING` projection is never emitted and the answer is the affected-row
//! count alone. An update carrying nested writes runs in a transaction, and
//! applies the related operations to each selected parent key.

use nautilus_connector::Row;
use nautilus_core::{Assignment, ColumnMarker, Expr, Update, UpdateCapacity};
use nautilus_dialect::SqlOutput;
use nautilus_migrate::DatabaseProvider;
use nautilus_protocol::{
    ProtocolError, ResultJson, RowFormat, RpcRequest, UpdateManyParams, UpdateParams,
    check_protocol_version,
};
use nautilus_schema::ir::ModelIr;
use serde_json::{Map as JsonMap, Value as JsonValue};

use super::input::{ensure_known_data_keys, update_assignments};
use super::read_back::{
    current_rows_filter, mutation_key_batch_size, mysql_needs_locked_targets, updated_rows_filter,
};
use crate::conversion::{count_result, mutation_result};
use crate::handlers::crud::common::{
    MutationResultData, ensure_single_record_filter, execute_mutation_result, left_out_columns,
    parse_optional_model_filter,
};
use crate::handlers::crud::nested;
use crate::handlers::crud::read::{find_rows_by_expr, find_rows_for_update};
use crate::handlers::{get_writable_model_or_error, parse_params};
use crate::state::EngineState;

/// Apply one set of column assignments, reading the affected rows back
/// afterwards on a backend without `RETURNING`.
async fn update_rows(
    state: &EngineState,
    model: &ModelIr,
    qualified_filter: Option<Expr>,
    data: &JsonValue,
    return_data: bool,
    tx_id: Option<&str>,
) -> Result<MutationResultData, ProtocolError> {
    let data_obj = data
        .as_object()
        .ok_or_else(|| ProtocolError::InvalidParams("data must be an object".to_string()))?;
    ensure_known_data_keys(model, data_obj)?;

    let assignments = update_assignments(state, model, data_obj)?;
    if !assignments.is_empty()
        && mysql_needs_locked_targets(state, qualified_filter.as_ref(), return_data)
    {
        return state
            .atomically(tx_id, |tx| async move {
                let before =
                    find_rows_for_update(state, model, qualified_filter, None, &tx).await?;
                update_selected_rows(
                    state,
                    model,
                    &before,
                    data_obj,
                    &assignments,
                    return_data,
                    &tx,
                )
                .await
            })
            .await;
    }

    let metadata = state.model_metadata(model);
    let returns_inline = return_data && state.dialect().supports_returning();
    let sql = render_update(state, model, qualified_filter, assignments, returns_inline)?;

    execute_mutation_result(
        state,
        &sql,
        "Update",
        tx_id,
        metadata.scalar_hints(),
        returns_inline,
    )
    .await
}

fn render_update(
    state: &EngineState,
    model: &ModelIr,
    filter: Option<Expr>,
    assignments: Vec<(ColumnMarker, Assignment)>,
    returns_inline: bool,
) -> Result<SqlOutput, ProtocolError> {
    let metadata = state.model_metadata(model);

    let mut builder = Update::table(crate::metadata::model_table(model))
        .with_capacity(UpdateCapacity {
            assignments: assignments.len(),
            returning: usize::from(returns_inline) * metadata.scalar_markers().len(),
        })
        .assignments(assignments);

    if let Some(filter) = filter {
        builder = builder.filter(filter);
    }

    if returns_inline {
        builder = builder.returning(metadata.scalar_markers().to_vec());
    }

    let update = builder
        .build()
        .map_err(|e| ProtocolError::QueryPlanning(format!("Failed to build update: {}", e)))?;

    state
        .dialect()
        .render_update_output_owned(update)
        .map_err(|e| ProtocolError::QueryPlanning(format!("Failed to render SQL: {}", e)))
}

/// Update locked rows by primary key, keeping the SQL below the bind limit.
pub(super) async fn update_selected_rows(
    state: &EngineState,
    model: &ModelIr,
    selected: &[Row],
    data: &JsonMap<String, JsonValue>,
    assignments: &[(ColumnMarker, Assignment)],
    return_data: bool,
    tx: &str,
) -> Result<MutationResultData, ProtocolError> {
    let mut affected = 0;
    let mut rows = Vec::new();
    for batch in selected.chunks(mutation_key_batch_size(state, model)) {
        let Some(keys) = current_rows_filter(state, model, batch)? else {
            continue;
        };
        let sql = render_update(state, model, Some(keys), assignments.to_vec(), false)?;
        affected += state.execute_affected_on(&sql, "Update", Some(tx)).await?;

        if return_data && let Some(keys) = updated_rows_filter(state, model, batch, data)? {
            rows.extend(find_rows_for_update(state, model, Some(keys), None, tx).await?);
        }
    }
    Ok(if return_data {
        MutationResultData::Rows(rows)
    } else {
        MutationResultData::Count(affected)
    })
}

/// Load the one row a nested write hangs off.
///
/// Nested operations link related rows to a specific parent, so the filter has
/// to name exactly one: a filter matching several offers no single key to point
/// children at.
async fn single_nested_target(
    state: &EngineState,
    model: &ModelIr,
    filter: Expr,
    tx: &str,
) -> Result<Row, ProtocolError> {
    let mut rows = if state.provider() == DatabaseProvider::Mysql {
        find_rows_for_update(state, model, Some(filter), Some(2), tx).await?
    } else {
        find_rows_by_expr(state, model, Some(filter), Some(2), Some(tx)).await?
    };

    if rows.len() > 1 {
        return Err(ProtocolError::InvalidFilter(format!(
            "An update on '{}' that writes relations needs a filter matching exactly one row, and this one matches several",
            model.logical_name
        )));
    }

    rows.pop().ok_or_else(|| {
        ProtocolError::RecordNotFound(format!(
            "update on '{}' matched no record to write relations against",
            model.logical_name
        ))
    })
}

pub(in crate::handlers::crud) async fn execute_update(
    state: &EngineState,
    params: UpdateParams,
) -> Result<MutationResultData, ProtocolError> {
    execute_update_with_scope(state, params, false).await
}

async fn execute_update_with_scope(
    state: &EngineState,
    params: UpdateParams,
    bulk: bool,
) -> Result<MutationResultData, ProtocolError> {
    check_protocol_version(params.protocol_version)?;
    let model = get_writable_model_or_error(state, &params.model)?;
    let plan = nested::split(state, model, &params.data, true)?;
    let filter = parse_optional_model_filter(state, model, &params.filter)?;

    if plan.is_empty() {
        return update_rows(
            state,
            model,
            filter,
            &params.data,
            params.return_data,
            params.transaction_id.as_deref(),
        )
        .await;
    }

    let return_data = params.return_data;
    state
        .atomically(params.transaction_id.as_deref(), |tx| async move {
            let targets = if bulk {
                if state.provider() == DatabaseProvider::Sqlite {
                    find_rows_by_expr(state, model, filter, None, Some(&tx)).await?
                } else {
                    find_rows_for_update(state, model, filter, None, &tx).await?
                }
            } else {
                let filter = filter.ok_or_else(|| {
                    ProtocolError::InvalidFilter("where cannot be empty".to_string())
                })?;
                vec![single_nested_target(state, model, filter, &tx).await?]
            };
            let count = targets.len();
            let mut rows = Vec::new();

            for current in targets {
                let (data, deferred) =
                    nested::prepare_parent_data(state, model, &plan, Some(&current), &tx).await?;
                let result = if data.as_object().is_some_and(|obj| !obj.is_empty()) {
                    let key = current_rows_filter(state, model, std::slice::from_ref(&current))?;
                    Some(update_rows(state, model, key, &data, true, Some(&tx)).await?)
                } else {
                    None
                };
                let parent = result
                    .as_ref()
                    .and_then(MutationResultData::first_row)
                    .unwrap_or(&current);
                nested::apply_children(state, model, &plan, parent, &tx).await?;
                deferred.run(state, &tx).await?;
                if return_data {
                    if let Some(result) = result {
                        rows.extend(result.into_rows("nested update")?);
                    } else {
                        rows.push(current);
                    }
                }
            }

            Ok(if return_data {
                MutationResultData::Rows(rows)
            } else {
                MutationResultData::Count(count)
            })
        })
        .await
}

/// [`execute_update`] for a caller that answers with the returned rows, which
/// leave out the columns the result omits.
async fn update_result(
    state: &EngineState,
    params: UpdateParams,
) -> Result<MutationResultData, ProtocolError> {
    let hidden = left_out_columns(state, &params.model, params.omit.as_ref())?;
    Ok(execute_update(state, params)
        .await?
        .without_columns(&hidden))
}

/// Handle `query.update`.
pub(in crate::handlers) async fn handle_update(
    state: &EngineState,
    request: RpcRequest,
) -> Result<ResultJson, ProtocolError> {
    let params: UpdateParams = parse_params(&request, "update")?;
    ensure_single_record_filter("update", &params.filter)?;

    let format = RowFormat::for_version(params.protocol_version);
    match update_result(state, params).await? {
        MutationResultData::Rows(rows) => mutation_result(&rows, format),
        MutationResultData::Count(count) => count_result(count),
    }
}

pub(in crate::handlers) async fn handle_update_embedded(
    state: &EngineState,
    request: RpcRequest,
) -> Result<Vec<Row>, ProtocolError> {
    let params: UpdateParams = parse_params(&request, "update")?;
    ensure_single_record_filter("update", &params.filter)?;
    update_result(state, params).await?.into_rows("update")
}

pub(in crate::handlers) async fn handle_update_typed(
    state: &EngineState,
    params: UpdateParams,
) -> Result<Vec<Row>, ProtocolError> {
    ensure_single_record_filter("update", &params.filter)?;
    update_result(state, params).await?.into_rows("update")
}

/// Handle `query.updateMany`.
///
/// Reuses the `query.update` statement builder with `return_data` pinned off,
/// so the model's `RETURNING` projection is never emitted and the result is the
/// affected-row count alone.
pub(in crate::handlers) async fn handle_update_many(
    state: &EngineState,
    request: RpcRequest,
) -> Result<ResultJson, ProtocolError> {
    let params: UpdateManyParams = parse_params(&request, "updateMany")?;

    count_result(execute_update_many(state, params).await?)
}

pub(in crate::handlers) async fn handle_update_many_typed(
    state: &EngineState,
    params: UpdateManyParams,
) -> Result<usize, ProtocolError> {
    execute_update_many(state, params).await
}

async fn execute_update_many(
    state: &EngineState,
    params: UpdateManyParams,
) -> Result<usize, ProtocolError> {
    Ok(execute_update_with_scope(
        state,
        UpdateParams {
            protocol_version: params.protocol_version,
            model: params.model,
            filter: params.filter,
            data: params.data,
            transaction_id: params.transaction_id,
            return_data: false,
            omit: None,
        },
        true,
    )
    .await?
    .into_count())
}
