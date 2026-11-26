//! The `queryRaw` and `executeRaw` methods: SQL the caller wrote, run with
//! its parameters bound.

use nautilus_dialect::Sql;
use nautilus_protocol::{
    ProtocolError, RawSql, RawSqlParams, ResultJson, RowFormat, RpcRequest, check_protocol_version,
};

use crate::conversion::{count_result, data_result, raw_param_value};
use crate::handlers::parse_params;
use crate::state::EngineState;

/// Handle `query.queryRaw`: the rows the statement returns.
pub(in crate::handlers) async fn handle_query_raw(
    state: &EngineState,
    request: RpcRequest,
) -> Result<ResultJson, ProtocolError> {
    let params: RawSqlParams = parse_params(&request, "queryRaw")?;
    check_protocol_version(params.protocol_version)?;
    let format = RowFormat::for_version(params.protocol_version);
    let transaction_id = params.transaction_id.clone();
    let sql = raw_statement(state, params)?;

    let rows = state
        .execute_direct_query_on(&sql, "queryRaw", transaction_id.as_deref())
        .await?;
    data_result(&rows, format)
}

/// Handle `query.executeRaw`: how many rows the statement affected.
pub(in crate::handlers) async fn handle_execute_raw(
    state: &EngineState,
    request: RpcRequest,
) -> Result<ResultJson, ProtocolError> {
    let params: RawSqlParams = parse_params(&request, "executeRaw")?;
    check_protocol_version(params.protocol_version)?;
    let transaction_id = params.transaction_id.clone();
    let sql = raw_statement(state, params)?;

    let count = state
        .execute_direct_affected_on(&sql, "executeRaw", transaction_id.as_deref())
        .await?;
    count_result(count)
}

/// The statement `params` describe, with its parameters converted and, when
/// it came in pieces, joined by the placeholders of the engine's database.
fn raw_statement(state: &EngineState, params: RawSqlParams) -> Result<Sql, ProtocolError> {
    if !params.param_types.is_empty() && params.param_types.len() != params.params.len() {
        return Err(ProtocolError::InvalidParams(format!(
            "paramTypes names {} types for {} params",
            params.param_types.len(),
            params.params.len()
        )));
    }
    let values = params
        .params
        .iter()
        .enumerate()
        .map(|(index, json)| {
            let param_type = params.param_types.get(index).copied().flatten();
            raw_param_value(json, param_type).map_err(|error| match error {
                ProtocolError::InvalidParams(message) => {
                    ProtocolError::InvalidParams(format!("parameter {}: {}", index + 1, message))
                }
                other => other,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;

    match params.sql {
        RawSql::Text(text) => Ok(Sql::raw(text, values)),
        RawSql::Pieces(pieces) => state
            .dialect()
            .render_raw(&pieces, values)
            .map_err(|error| ProtocolError::InvalidParams(error.to_string())),
    }
}
