//! Every nested operation reaches the database through the handler a top-level
//! request would use, on the caller's transaction.
//!
//! That is what makes value conversion, defaults, `RETURNING` handling and one
//! more level of nesting shared with the flat paths instead of reimplemented
//! for children.
use nautilus_connector::Row;
use nautilus_protocol::{
    CreateParams, DeleteParams, PROTOCOL_VERSION, ProtocolError, UpdateParams,
};
use nautilus_schema::ir::ModelIr;
use serde_json::{Value as JsonValue, json};

use super::binding::{RelationBinding, linked_key, row_key_values};
use super::payload::unwrap_where;
use super::plan::NestedWrite;
use crate::handlers::crud::read::{find_all_rows_by_filter, find_rows_by_filter};
use crate::handlers::crud::write::{execute_create, execute_delete, execute_update};
use crate::state::EngineState;

pub(super) async fn create_related(
    state: &EngineState,
    target_model: &str,
    data: JsonValue,
    tx: &str,
) -> Result<Vec<Row>, ProtocolError> {
    let params = CreateParams {
        protocol_version: PROTOCOL_VERSION,
        model: target_model.to_string(),
        data,
        transaction_id: Some(tx.to_string()),
        return_data: true,
        omit: None,
    };
    Box::pin(execute_create(state, params))
        .await?
        .into_rows("nested create")
}

pub(super) async fn update_related(
    state: &EngineState,
    target_model: &str,
    filter: JsonValue,
    data: JsonValue,
    tx: &str,
) -> Result<usize, ProtocolError> {
    let params = UpdateParams {
        protocol_version: PROTOCOL_VERSION,
        model: target_model.to_string(),
        filter,
        data,
        transaction_id: Some(tx.to_string()),
        return_data: false,
        omit: None,
    };
    Ok(Box::pin(execute_update(state, params)).await?.into_count())
}

pub(super) async fn delete_related(
    state: &EngineState,
    target_model: &str,
    filter: JsonValue,
    tx: &str,
) -> Result<usize, ProtocolError> {
    let params = DeleteParams {
        protocol_version: PROTOCOL_VERSION,
        model: target_model.to_string(),
        filter,
        transaction_id: Some(tx.to_string()),
        return_data: false,
        omit: None,
    };
    Ok(Box::pin(execute_delete(state, params)).await?.into_count())
}

/// Resolve one target for `connect`, `connectOrCreate` or an entry in `set`.
pub(super) async fn find_related(
    state: &EngineState,
    target_model: &str,
    filter: &JsonValue,
    tx: &str,
) -> Result<Option<Row>, ProtocolError> {
    let target = model_or_error(state, target_model)?;
    let filter = unwrap_where(filter);
    if !filter.as_object().is_some_and(|object| !object.is_empty()) {
        return Err(ProtocolError::InvalidFilter(format!(
            "Nested selector for '{target_model}' needs a non-empty where filter"
        )));
    }
    select_one_related(state, target, &filter, tx).await
}

pub(super) async fn select_one_related(
    state: &EngineState,
    target: &ModelIr,
    filter: &JsonValue,
    tx: &str,
) -> Result<Option<Row>, ProtocolError> {
    let mut rows = find_rows_by_filter(state, target, filter, 2, Some(tx)).await?;
    if rows.len() > 1 {
        return Err(ProtocolError::InvalidFilter(format!(
            "Nested selector for '{}' matched more than one record",
            target.logical_name
        )));
    }
    Ok(rows.pop())
}

pub(super) fn related_primary_key(
    state: &EngineState,
    target_model: &str,
    row: &Row,
) -> Result<JsonValue, ProtocolError> {
    let target = model_or_error(state, target_model)?;
    let key_fields = target.primary_key.fields();
    let values = row_key_values(state, target, row, &key_fields)?;
    linked_key(&key_fields, &values)
        .map(JsonValue::Object)
        .ok_or_else(|| {
            ProtocolError::Internal(format!(
                "Nested write could not read the primary key of '{target_model}'"
            ))
        })
}

/// Pin a single-record mutation to the selected primary key even if other rows
/// start matching the original relation filter before the write runs.
pub(super) async fn pin_related_filter(
    state: &EngineState,
    write: &NestedWrite<'_>,
    operation: &str,
    filter: JsonValue,
    tx: &str,
) -> Result<JsonValue, ProtocolError> {
    let model = model_or_error(state, &write.binding.target_model)?;
    let row = select_one_related(state, model, &filter, tx)
        .await?
        .ok_or_else(|| not_found(operation, write.field_name, &write.binding))?;
    let key = related_primary_key(state, &model.logical_name, &row)?;
    Ok(json!({"AND": [filter, key]}))
}

/// Every row `filter` selects, already narrowed to the parent's children.
pub(super) async fn find_all_related(
    state: &EngineState,
    target_model: &str,
    filter: &JsonValue,
    tx: &str,
) -> Result<Vec<Row>, ProtocolError> {
    let target = model_or_error(state, target_model)?;
    find_all_rows_by_filter(state, target, filter, Some(tx)).await
}

fn model_or_error<'a>(
    state: &'a EngineState,
    target_model: &str,
) -> Result<&'a ModelIr, ProtocolError> {
    state
        .models()
        .get(target_model)
        .ok_or_else(|| ProtocolError::InvalidModel(target_model.to_string()))
}

/// The row a nested create was supposed to produce.
pub(super) fn first_row<'a>(rows: &'a [Row], field_name: &str) -> Result<&'a Row, ProtocolError> {
    rows.first().ok_or_else(|| {
        ProtocolError::Internal(format!(
            "Nested create on '{}' returned no row to link the parent to",
            field_name
        ))
    })
}

/// The error for an operation that named a row the relation does not reach.
pub(super) fn not_found(
    operation: &str,
    field_name: &str,
    binding: &RelationBinding,
) -> ProtocolError {
    ProtocolError::RecordNotFound(format!(
        "Nested {} on '{}' matched no '{}' record",
        operation, field_name, binding.target_model
    ))
}
