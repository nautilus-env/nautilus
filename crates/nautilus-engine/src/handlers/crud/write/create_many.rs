//! `query.createMany`: many rows in one `INSERT`.
//!
//! One statement means one column list, so every row has to resolve to the
//! same set of columns. Which columns those are is decided by the first row,
//! after dropping the fields whose explicit `null` asks the database for its
//! own default; a later row that resolves differently is rejected rather than
//! silently written with the wrong columns.

use nautilus_connector::Row;
use nautilus_core::{Insert, InsertCapacity, Value};
use nautilus_protocol::{
    CreateManyParams, ProtocolError, ResultJson, RowFormat, RpcRequest, check_protocol_version,
};
use nautilus_schema::ir::{FieldIr, ModelIr, ResolvedFieldType};
use serde_json::{Map as JsonMap, Value as JsonValue};

use super::input::{
    FieldInputMode, ensure_known_data_keys, field_input_value, row_field_json,
    should_omit_server_default,
};
use crate::conversion::{count_result, mutation_result};
use crate::handlers::crud::common::{
    MutationResultData, execute_mutation_result, left_out_columns,
};
use crate::handlers::{field_marker, get_writable_model_or_error, parse_params};
use crate::state::EngineState;

/// The columns one row of a `createMany` actually writes.
///
/// Every row has to resolve to the same list, which is what makes them
/// shareable by a single statement.
fn create_many_effective_fields<'a>(
    model: &'a ModelIr,
    data_obj: &JsonMap<String, JsonValue>,
) -> Vec<&'a FieldIr> {
    model
        .fields
        .iter()
        .filter(|field| !matches!(field.field_type, ResolvedFieldType::Relation(_)))
        .filter(|field| {
            row_field_json(data_obj, field)
                .is_some_and(|json_val| !should_omit_server_default(json_val, field))
        })
        .collect()
}

async fn execute_create_many(
    state: &EngineState,
    params: CreateManyParams,
) -> Result<MutationResultData, ProtocolError> {
    check_protocol_version(params.protocol_version)?;
    let tx_id = params.transaction_id;
    let model = get_writable_model_or_error(state, &params.model)?;
    let metadata = state.model_metadata(model);

    if params.data.is_empty() {
        return Err(ProtocolError::InvalidParams(
            "data array cannot be empty".to_string(),
        ));
    }

    let first_obj = params.data[0]
        .as_object()
        .ok_or_else(|| ProtocolError::InvalidParams("data items must be objects".to_string()))?;

    let relevant_fields = create_many_effective_fields(model, first_obj);
    let expected_keys: Vec<&str> = relevant_fields
        .iter()
        .map(|field| field.logical_name.as_str())
        .collect();
    let expected_key_set: std::collections::HashSet<&str> = expected_keys.iter().copied().collect();

    let columns: Vec<_> = relevant_fields
        .iter()
        .map(|field| field_marker(model, field))
        .collect();

    let mut all_values = Vec::with_capacity(params.data.len());
    for (row_idx, json_value) in params.data.iter().enumerate() {
        let data_obj = json_value.as_object().ok_or_else(|| {
            ProtocolError::InvalidParams("data items must be objects".to_string())
        })?;
        ensure_known_data_keys(model, data_obj)?;

        let row_fields = create_many_effective_fields(model, data_obj);
        let row_keys: Vec<&str> = row_fields
            .iter()
            .map(|field| field.logical_name.as_str())
            .collect();

        if row_keys != expected_keys {
            let row_key_set: std::collections::HashSet<&str> = row_keys.iter().copied().collect();
            let missing: Vec<&str> = expected_keys
                .iter()
                .copied()
                .filter(|key| !row_key_set.contains(key))
                .collect();
            let extra: Vec<&str> = row_keys
                .iter()
                .copied()
                .filter(|key| !expected_key_set.contains(key))
                .collect();
            return Err(ProtocolError::InvalidParams(format!(
                "createMany rows must use the same key set after omitting server defaults; row {} differs from row 0 (missing: [{}], extra: [{}])",
                row_idx,
                missing.join(", "),
                extra.join(", "),
            )));
        }

        let mut row_values = Vec::with_capacity(relevant_fields.len());
        for field in &relevant_fields {
            if let Some(value) = field_input_value(state, data_obj, field, FieldInputMode::Create)?
            {
                row_values.push(value);
            } else {
                row_values.push(Value::Null);
            }
        }
        all_values.push(row_values);
    }

    let return_data = params.return_data;
    let rows_per_statement = (state.max_bind_parameters() / columns.len().max(1)).max(1);

    if all_values.len() <= rows_per_statement {
        let sql = render_insert(state, model, columns, all_values, return_data)?;
        return execute_mutation_result(
            state,
            &sql,
            "Insert",
            tx_id.as_deref(),
            metadata.scalar_hints(),
            return_data,
        )
        .await;
    }

    state
        .in_transaction(tx_id.as_deref(), |tx| async move {
            let mut inserted_rows = Vec::new();
            let mut count = 0;
            let mut remaining = all_values.into_iter();
            loop {
                let chunk: Vec<Vec<Value>> = remaining.by_ref().take(rows_per_statement).collect();
                if chunk.is_empty() {
                    break;
                }
                let sql = render_insert(state, model, columns.clone(), chunk, return_data)?;
                match execute_mutation_result(
                    state,
                    &sql,
                    "Insert",
                    Some(&tx),
                    metadata.scalar_hints(),
                    return_data,
                )
                .await?
                {
                    MutationResultData::Rows(mut rows) => inserted_rows.append(&mut rows),
                    MutationResultData::Count(affected) => count += affected,
                }
            }
            Ok(if return_data {
                MutationResultData::Rows(inserted_rows)
            } else {
                MutationResultData::Count(count)
            })
        })
        .await
}

/// Render one multi-row `INSERT` of `rows` into `columns`.
fn render_insert(
    state: &EngineState,
    model: &ModelIr,
    columns: Vec<nautilus_core::ColumnMarker>,
    rows: Vec<Vec<Value>>,
    return_data: bool,
) -> Result<nautilus_dialect::SqlOutput, ProtocolError> {
    let metadata = state.model_metadata(model);
    let mut builder = Insert::into_table(crate::metadata::model_table(model))
        .with_capacity(InsertCapacity {
            columns: columns.len(),
            rows: rows.len(),
            returning: usize::from(return_data) * metadata.scalar_markers().len(),
        })
        .columns(columns)
        .rows(rows);
    if return_data {
        builder = builder.returning(metadata.scalar_markers().to_vec());
    }

    let insert = builder
        .build()
        .map_err(|e| ProtocolError::QueryPlanning(format!("Failed to build insert: {}", e)))?;

    state
        .dialect()
        .render_insert_output_owned(insert)
        .map_err(|e| ProtocolError::QueryPlanning(format!("Failed to render SQL: {}", e)))
}

/// [`execute_create_many`] for a caller that answers with the returned rows, which
/// leave out the columns the result omits.
async fn create_many_result(
    state: &EngineState,
    params: CreateManyParams,
) -> Result<MutationResultData, ProtocolError> {
    let hidden = left_out_columns(state, &params.model, params.omit.as_ref())?;
    Ok(execute_create_many(state, params)
        .await?
        .without_columns(&hidden))
}

/// Handle `query.createMany`.
pub(in crate::handlers) async fn handle_create_many(
    state: &EngineState,
    request: RpcRequest,
) -> Result<ResultJson, ProtocolError> {
    let params: CreateManyParams = parse_params(&request, "createMany")?;

    let format = RowFormat::for_version(params.protocol_version);
    match create_many_result(state, params).await? {
        MutationResultData::Rows(rows) => mutation_result(&rows, format),
        MutationResultData::Count(count) => count_result(count),
    }
}

pub(in crate::handlers) async fn handle_create_many_embedded(
    state: &EngineState,
    request: RpcRequest,
) -> Result<Vec<Row>, ProtocolError> {
    let params: CreateManyParams = parse_params(&request, "createMany")?;
    create_many_result(state, params)
        .await?
        .into_rows("createMany")
}

pub(in crate::handlers) async fn handle_create_many_typed(
    state: &EngineState,
    params: CreateManyParams,
) -> Result<Vec<Row>, ProtocolError> {
    create_many_result(state, params)
        .await?
        .into_rows("createMany")
}
