//! `query.upsert`: an insert or update scoped to one unique selector.
//!
//! The conflict target comes from the `where` filter, which therefore has to
//! name a whole unique constraint and nothing else. The create half and the
//! update half go through the same input rules as a plain create and update,
//! so the row a conflict writes matches the one an insert would have.

use nautilus_connector::Row;
use nautilus_core::{Assignment, Expr, Insert, InsertCapacity, OnConflict};
use nautilus_dialect::SqlOutput;
use nautilus_migrate::DatabaseProvider;
use nautilus_protocol::{
    ProtocolError, ResultJson, RowFormat, RpcRequest, UpsertParams, check_protocol_version,
};
use nautilus_schema::ir::{FieldIr, ModelIr};
use serde_json::{Map as JsonMap, Value as JsonValue};

use super::input::{
    convert_field_input, ensure_known_data_keys, insert_columns, update_assignments,
    with_generated_ids,
};
use super::read_back::current_rows_filter;
use super::update::update_selected_rows;
use crate::conversion::hydrated::HydratedRows;
use crate::conversion::{count_result, mutation_result};
use crate::filter::{QueryArgs, SchemaContext, qualify_filter_columns};
use crate::handlers::crud::common::{
    MutationResultData, execute_mutation_result, left_out_columns, matching_unique_constraint,
    parse_and_qualify_model_filter, protocol_filter_body, unique_equality_operand,
};
use crate::handlers::crud::read::{execute_find_many_rows, find_rows_for_update};
use crate::handlers::{field_marker, get_writable_model_or_error, parse_params};
use crate::state::EngineState;

/// Resolve the conflict target of an upsert from its unique `where` filter.
///
/// `INSERT ... ON CONFLICT` needs the exact column list of one unique index, so
/// the filter has to name a whole constraint and nothing else — a partial or
/// mixed key would either fail in the database or silently match a different
/// index than the caller meant.
fn unique_conflict_target<'a>(
    model: &'a ModelIr,
    filter: &'a JsonValue,
) -> Result<Vec<(&'a FieldIr, &'a JsonValue)>, ProtocolError> {
    let JsonValue::Object(filter_obj) = protocol_filter_body(filter) else {
        return Err(ProtocolError::InvalidFilter(
            "upsert where must be an object".to_string(),
        ));
    };

    if filter_obj.is_empty() {
        return Err(ProtocolError::InvalidFilter(
            "upsert where cannot be empty".to_string(),
        ));
    }

    let mut filter_fields = Vec::with_capacity(filter_obj.len());
    for (key, value) in filter_obj {
        let field = model
            .scalar_fields()
            .find(|field| field.logical_name == *key || field.db_name == *key)
            .ok_or_else(|| {
                ProtocolError::InvalidFilter(format!(
                    "Unknown field '{}' in upsert where on model '{}'",
                    key, model.logical_name
                ))
            })?;
        let operand = unique_equality_operand(value).ok_or_else(|| {
            ProtocolError::InvalidFilter(format!(
                "upsert where '{}' must be a non-null equality",
                key
            ))
        })?;
        filter_fields.push((field, operand));
    }

    let keys: Vec<&str> = filter_obj.keys().map(String::as_str).collect();

    let Some(candidate) = matching_unique_constraint(model, &keys) else {
        let mut names: Vec<&str> = filter_obj.keys().map(String::as_str).collect();
        names.sort_unstable();
        return Err(ProtocolError::InvalidFilter(format!(
            "upsert where [{}] does not match the primary key or any unique constraint of model '{}'",
            names.join(", "),
            model.logical_name
        )));
    };

    Ok(candidate
        .iter()
        .filter_map(|name| {
            filter_fields
                .iter()
                .copied()
                .find(|(field, _)| field.logical_name == *name || field.db_name == *name)
        })
        .collect())
}

async fn execute_upsert(
    state: &EngineState,
    params: UpsertParams,
) -> Result<MutationResultData, ProtocolError> {
    check_protocol_version(params.protocol_version)?;
    let tx_id = params.transaction_id;
    let model = get_writable_model_or_error(state, &params.model)?;
    let metadata = state.model_metadata(model);

    let create_obj = params
        .create
        .as_object()
        .ok_or_else(|| ProtocolError::InvalidParams("create must be an object".to_string()))?;
    let update_obj = params
        .update
        .as_object()
        .ok_or_else(|| ProtocolError::InvalidParams("update must be an object".to_string()))?;

    for (branch, data) in [("create", create_obj), ("update", update_obj)] {
        ensure_known_data_keys(model, data)?;
        if let Some(field) = model.relation_fields().find(|field| {
            data.contains_key(&field.logical_name) || data.contains_key(&field.db_name)
        }) {
            return Err(ProtocolError::UnsupportedOperation(format!(
                "upsert {branch} does not support nested writes on '{}.{}'",
                model.logical_name, field.logical_name
            )));
        }
    }

    let target_fields = unique_conflict_target(model, &params.filter)?;

    let create_obj = with_generated_ids(model, create_obj);
    let (columns, values) = insert_columns(state, model, &create_obj)?;

    for (target, operand) in &target_fields {
        let Some((_, create_value)) = columns
            .iter()
            .zip(&values)
            .find(|(column, _)| column.name == target.db_name)
        else {
            return Err(ProtocolError::InvalidParams(format!(
                "upsert create data must set '{}' because it is part of the conflict target",
                target.logical_name
            )));
        };
        let where_value = convert_field_input(state, operand, target)?;
        if *create_value != where_value {
            return Err(ProtocolError::InvalidParams(format!(
                "upsert create data for '{}' must match its where value",
                target.logical_name
            )));
        }
    }

    let mysql = state.provider() == DatabaseProvider::Mysql;
    let returns_inline = params.return_data && state.dialect().supports_returning();
    let mut builder = Insert::into_table(crate::metadata::model_table(model))
        .with_capacity(InsertCapacity {
            columns: columns.len(),
            rows: 1,
            returning: usize::from(returns_inline) * metadata.scalar_markers().len(),
        })
        .columns(columns)
        .values(values);

    if mysql {
        let tx = tx_id.as_deref().ok_or_else(|| {
            ProtocolError::Internal("MySQL upsert needs a transaction".to_string())
        })?;
        return mysql_upsert(
            state,
            model,
            parse_and_qualify_model_filter(state, model, &params.filter)?,
            render_insert(state, builder)?,
            update_obj,
            params.return_data,
            tx,
        )
        .await;
    }

    let assignments = if update_obj.is_empty() {
        if returns_inline {
            let (target, _) = target_fields[0];
            vec![(
                field_marker(model, target),
                Assignment::Expr(Expr::qualified_column(&model.db_name, &target.db_name)),
            )]
        } else {
            Vec::new()
        }
    } else {
        // An operator that reads the row's current value (`increment`,
        // `push`) names its column. Inside `ON CONFLICT DO UPDATE` PostgreSQL
        // finds that name in the table and in `EXCLUDED`, and refuses it as
        // ambiguous unless it is qualified.
        update_assignments(state, model, update_obj)?
            .into_iter()
            .map(|(column, assignment)| {
                let assignment = match assignment {
                    Assignment::Expr(expr) => Assignment::Expr(qualify_filter_columns(
                        expr,
                        &model.db_name,
                        metadata.logical_to_db(),
                    )),
                    value => value,
                };
                (column, assignment)
            })
            .collect()
    };

    builder = builder.on_conflict(OnConflict::do_update(
        target_fields
            .iter()
            .map(|(field, _)| field_marker(model, field))
            .collect(),
        assignments,
    ));
    if returns_inline {
        builder = builder.returning(metadata.scalar_markers().to_vec());
    }

    execute_mutation_result(
        state,
        &render_insert(state, builder)?,
        "Insert",
        tx_id.as_deref(),
        metadata.scalar_hints(),
        returns_inline,
    )
    .await
}

fn render_insert(
    state: &EngineState,
    builder: nautilus_core::InsertBuilder,
) -> Result<SqlOutput, ProtocolError> {
    let insert = builder
        .build()
        .map_err(|e| ProtocolError::QueryPlanning(format!("Failed to build upsert: {}", e)))?;
    state
        .dialect()
        .render_insert_output_owned(insert)
        .map_err(|e| ProtocolError::QueryPlanning(format!("Failed to render SQL: {}", e)))
}

/// MySQL's ON DUPLICATE KEY UPDATE can fire on any unique constraint.
/// A locking read scopes the update to the requested row. A plain insert
/// lets MySQL reject collisions with other rows.
async fn mysql_upsert(
    state: &EngineState,
    model: &ModelIr,
    filter: Expr,
    insert: SqlOutput,
    update: &JsonMap<String, JsonValue>,
    return_data: bool,
    tx: &str,
) -> Result<MutationResultData, ProtocolError> {
    let assignments = if update.is_empty() {
        Vec::new()
    } else {
        update_assignments(state, model, update)?
    };
    let selected = find_rows_for_update(state, model, Some(filter.clone()), Some(1), tx).await?;
    if !selected.is_empty() {
        if assignments.is_empty() {
            return Ok(if return_data {
                MutationResultData::Rows(selected)
            } else {
                MutationResultData::Count(0)
            });
        }
        return update_selected_rows(
            state,
            model,
            &selected,
            update,
            &assignments,
            return_data,
            tx,
        )
        .await;
    }

    let count = state
        .execute_affected_on(&insert, "Insert", Some(tx))
        .await?;
    Ok(if return_data {
        MutationResultData::Rows(
            find_rows_for_update(state, model, Some(filter), Some(1), tx).await?,
        )
    } else {
        MutationResultData::Count(count as usize)
    })
}

/// [`execute_upsert`] for a caller that answers with the returned rows, which
/// leave out the columns the result omits.
async fn upsert_result(
    state: &EngineState,
    mut params: UpsertParams,
) -> Result<MutationResultData<HydratedRows>, ProtocolError> {
    let Some(include) = params.include.take() else {
        let hidden = left_out_columns(state, &params.model, params.omit.as_ref())?;
        let result = if state.provider() == DatabaseProvider::Mysql {
            let tx_id = params.transaction_id.take();
            state
                .atomically(tx_id.as_deref(), |tx| async move {
                    params.transaction_id = Some(tx);
                    execute_upsert(state, params).await
                })
                .await?
        } else {
            execute_upsert(state, params).await?
        };
        return Ok(match result.without_columns(&hidden) {
            MutationResultData::Rows(rows) => MutationResultData::Rows(HydratedRows::flat(rows)),
            MutationResultData::Count(count) => MutationResultData::Count(count),
        });
    };
    check_protocol_version(params.protocol_version)?;
    if !params.return_data {
        return Err(ProtocolError::InvalidParams(
            "upsert include requires returnData".to_string(),
        ));
    }

    let model = get_writable_model_or_error(state, &params.model)?;
    let mut args = JsonMap::from_iter([("include".to_string(), include)]);
    if let Some(omit) = params.omit.take() {
        args.insert("omit".to_string(), omit);
    }
    let mut query_args = QueryArgs::parse_with_context(
        Some(JsonValue::Object(args)),
        state.relation_map_for_model(model)?,
        state.model_metadata(model).field_types(),
        SchemaContext::with_state(state),
    )?;

    let tx_id = params.transaction_id.take();
    let result = state
        .atomically(tx_id.as_deref(), |tx| async move {
            params.transaction_id = Some(tx.clone());
            let rows = execute_upsert(state, params).await?.into_rows("upsert")?;
            let Some(filter) = current_rows_filter(state, model, &rows)? else {
                return Ok(HydratedRows::flat(rows));
            };
            query_args.filter = Some(filter);
            execute_find_many_rows(state, model, query_args, Some(&tx)).await
        })
        .await?;
    Ok(MutationResultData::Rows(result))
}

/// Handle `query.upsert`.
pub(in crate::handlers) async fn handle_upsert(
    state: &EngineState,
    request: RpcRequest,
) -> Result<ResultJson, ProtocolError> {
    let params: UpsertParams = parse_params(&request, "upsert")?;

    let format = RowFormat::for_version(params.protocol_version);
    match upsert_result(state, params).await? {
        MutationResultData::Rows(rows) => mutation_result(&rows, format),
        MutationResultData::Count(count) => count_result(count),
    }
}

pub(in crate::handlers) async fn handle_upsert_embedded(
    state: &EngineState,
    request: RpcRequest,
) -> Result<Vec<Row>, ProtocolError> {
    let params: UpsertParams = parse_params(&request, "upsert")?;
    handle_upsert_typed(state, params).await
}

pub(in crate::handlers) async fn handle_upsert_typed(
    state: &EngineState,
    params: UpsertParams,
) -> Result<Vec<Row>, ProtocolError> {
    match upsert_result(state, params).await? {
        MutationResultData::Rows(rows) => Ok(rows.into_rows()),
        MutationResultData::Count(_) => Err(ProtocolError::Internal(
            "upsert path expected returned rows".to_string(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nautilus_schema::validate_schema_source;

    fn model_of(source: &str, name: &str) -> ModelIr {
        validate_schema_source(source)
            .expect("schema should validate")
            .ir
            .models
            .into_values()
            .find(|model| model.logical_name == name)
            .expect("model missing")
    }

    fn user_model() -> ModelIr {
        model_of(
            r#"
model User {
  id    Int    @id @default(autoincrement())
  email String @unique
  team  String
  slot  Int
  name  String

  @@unique([team, slot])
}
"#,
            "User",
        )
    }

    #[test]
    fn conflict_target_accepts_a_single_column_unique_constraint() {
        let model = user_model();
        let filter = serde_json::json!({ "where": { "email": "alice@example.com" } });

        let target = unique_conflict_target(&model, &filter).expect("email is unique");

        assert_eq!(
            target
                .iter()
                .map(|(field, _)| field.logical_name.as_str())
                .collect::<Vec<_>>(),
            vec!["email"]
        );
    }

    #[test]
    fn conflict_target_accepts_the_primary_key() {
        let model = user_model();
        let filter = serde_json::json!({ "id": 7 });

        let target = unique_conflict_target(&model, &filter).expect("id is the primary key");

        assert_eq!(target.len(), 1);
        assert_eq!(target[0].0.logical_name, "id");
    }

    #[test]
    fn conflict_target_orders_columns_as_the_constraint_declares_them() {
        let model = user_model();
        let filter = serde_json::json!({ "slot": 3, "team": "blue" });

        let target = unique_conflict_target(&model, &filter).expect("(team, slot) is unique");

        assert_eq!(
            target
                .iter()
                .map(|(field, _)| field.logical_name.as_str())
                .collect::<Vec<_>>(),
            vec!["team", "slot"]
        );
    }

    #[test]
    fn conflict_target_rejects_a_partial_composite_key() {
        let model = user_model();
        let filter = serde_json::json!({ "team": "blue" });

        let error = unique_conflict_target(&model, &filter)
            .expect_err("half of a composite unique key is not a conflict target");

        assert!(
            matches!(&error, ProtocolError::InvalidFilter(message) if message.contains("unique constraint")),
            "unexpected error: {error:?}"
        );
    }

    #[test]
    fn conflict_target_rejects_a_non_unique_column() {
        let model = user_model();
        let filter = serde_json::json!({ "name": "Alice" });

        let error =
            unique_conflict_target(&model, &filter).expect_err("name carries no unique constraint");

        assert!(matches!(error, ProtocolError::InvalidFilter(_)));
    }

    #[test]
    fn conflict_target_rejects_an_unknown_field() {
        let model = user_model();
        let filter = serde_json::json!({ "nickname": "Ali" });

        let error =
            unique_conflict_target(&model, &filter).expect_err("nickname is not a model field");

        assert!(
            matches!(&error, ProtocolError::InvalidFilter(message) if message.contains("Unknown field")),
            "unexpected error: {error:?}"
        );
    }

    #[test]
    fn conflict_target_rejects_an_empty_filter() {
        let model = user_model();
        let filter = serde_json::json!({});

        assert!(unique_conflict_target(&model, &filter).is_err());
    }
}
