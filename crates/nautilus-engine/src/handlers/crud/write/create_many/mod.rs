//! `query.createMany`: many rows in as few `INSERT`s as the bind limit allows.
//!
//! The rows need not write the same fields ([`batches`]). With
//! `skipDuplicates`, a row that collides with the primary key or a unique
//! constraint is left out instead of failing the call. More than one statement
//! runs atomically — in a transaction, or a savepoint of the caller's — so a
//! failure leaves none of the rows behind. MySQL, which has no `RETURNING`,
//! has its own path ([`mysql`]).

mod batches;
mod mysql;

use nautilus_connector::Row;
use nautilus_core::{Insert, InsertCapacity, OnConflict};
use nautilus_migrate::DatabaseProvider;
use nautilus_protocol::{
    CreateManyParams, ProtocolError, ResultJson, RowFormat, RpcRequest, check_protocol_version,
};
use nautilus_schema::ir::ModelIr;

use super::input::rows_with_generated_ids;
use crate::conversion::{count_result, mutation_result};
use crate::handlers::crud::common::{
    MutationResultData, execute_mutation_result, left_out_columns,
};
use crate::handlers::{get_writable_model_or_error, parse_params};
use crate::state::EngineState;
use batches::{InsertBatch, plan_batches, read_rows};

async fn execute_create_many(
    state: &EngineState,
    params: CreateManyParams,
) -> Result<MutationResultData, ProtocolError> {
    check_protocol_version(params.protocol_version)?;
    let model = get_writable_model_or_error(state, &params.model)?;

    if params.data.is_empty() {
        return Err(ProtocolError::InvalidParams(
            "data array cannot be empty".to_string(),
        ));
    }

    let data = rows_with_generated_ids(model, &params.data);
    let rows = read_rows(state, model, &data)?;
    let tx_id = params.transaction_id.as_deref();
    let return_data = params.return_data;

    if !state.dialect().supports_returning() && (return_data || params.skip_duplicates) {
        return mysql::create_many(
            state,
            model,
            &data,
            rows,
            return_data,
            params.skip_duplicates,
            tx_id,
        )
        .await;
    }

    let skip_duplicates = params.skip_duplicates;
    let mut batches = plan_batches(state, model, rows, usize::MAX);

    let needs_savepoint = tx_id.is_some() && state.provider() == DatabaseProvider::Postgres;
    if batches.len() == 1 && !needs_savepoint {
        let batch = batches.pop().expect("one batch");
        return execute_batch(state, model, batch, return_data, skip_duplicates, tx_id).await;
    }

    state
        .atomically(tx_id, |tx| async move {
            let mut inserted_rows = Vec::new();
            let mut count = 0;
            for batch in batches {
                match execute_batch(state, model, batch, return_data, skip_duplicates, Some(&tx))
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

async fn execute_batch(
    state: &EngineState,
    model: &ModelIr,
    batch: InsertBatch,
    return_data: bool,
    skip_duplicates: bool,
    tx_id: Option<&str>,
) -> Result<MutationResultData, ProtocolError> {
    // SQLite has no UPSERT clause on DEFAULT VALUES. Apply the same policy by
    // skipping only the unique violations reported by that statement.
    let skip_unique_error =
        skip_duplicates && batch.columns.is_empty() && state.provider() == DatabaseProvider::Sqlite;
    let sql = render_insert(
        state,
        model,
        batch,
        return_data,
        skip_duplicates,
        skip_unique_error,
    )?;
    let result = execute_mutation_result(
        state,
        &sql,
        "Insert",
        tx_id,
        state.model_metadata(model).scalar_hints(),
        return_data,
    )
    .await;
    match result {
        Err(ProtocolError::UniqueConstraintViolation(_)) if skip_unique_error => {
            Ok(if return_data {
                MutationResultData::Rows(Vec::new())
            } else {
                MutationResultData::Count(0)
            })
        }
        other => other,
    }
}

/// Render one `INSERT` of a `createMany`, returning its rows when `returning`
/// (on a dialect that can).
fn render_insert(
    state: &EngineState,
    model: &ModelIr,
    batch: InsertBatch,
    returning: bool,
    skip_duplicates: bool,
    skip_unique_error: bool,
) -> Result<nautilus_dialect::SqlOutput, ProtocolError> {
    let metadata = state.model_metadata(model);
    let returning = returning && state.dialect().supports_returning();
    let mut builder = Insert::into_table(crate::metadata::model_table(model))
        .with_capacity(InsertCapacity {
            columns: batch.columns.len(),
            rows: 0,
            returning: usize::from(returning) * metadata.scalar_markers().len(),
        })
        .columns(batch.columns)
        .rows_with_defaults(batch.rows);
    if skip_duplicates && !skip_unique_error {
        builder = builder.on_conflict(OnConflict::skip_duplicates());
    }
    if returning {
        builder = builder.returning(metadata.scalar_markers().to_vec());
    }

    let insert = builder
        .build()
        .map_err(|e| ProtocolError::QueryPlanning(format!("Failed to build insert: {}", e)))?;

    let sql = if skip_unique_error {
        nautilus_dialect::SqliteDialect
            .render_defaults_only_with_abort(insert)
            .map(Into::into)
    } else {
        state.dialect().render_insert_output_owned(insert)
    };
    sql.map_err(|e| ProtocolError::QueryPlanning(format!("Failed to render SQL: {}", e)))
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
