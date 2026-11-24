//! The `rawQuery` and `rawStmtQuery` methods: SQL the caller wrote, run as
//! given.

use nautilus_protocol::{ProtocolError, ResultJson, RowFormat, RpcRequest, check_protocol_version};

use crate::conversion::{data_result, json_to_value};
use crate::handlers::parse_params;
use crate::state::EngineState;

/// Handle `query.rawQuery`.
pub(in crate::handlers) async fn handle_raw_query(
    state: &EngineState,
    request: RpcRequest,
) -> Result<ResultJson, ProtocolError> {
    use nautilus_protocol::RawQueryParams;

    let params: RawQueryParams = parse_params(&request, "rawQuery")?;

    check_protocol_version(params.protocol_version)?;
    let format = RowFormat::for_version(params.protocol_version);

    let sql = nautilus_dialect::Sql {
        text: params.sql,
        params: vec![],
    };

    let rows = state
        .execute_direct_query_on(&sql, "rawQuery", params.transaction_id.as_deref())
        .await?;
    data_result(&rows, format)
}

/// Handle `query.rawStmtQuery`.
pub(in crate::handlers) async fn handle_raw_stmt_query(
    state: &EngineState,
    request: RpcRequest,
) -> Result<ResultJson, ProtocolError> {
    use nautilus_protocol::RawStmtQueryParams;

    let params: RawStmtQueryParams = parse_params(&request, "rawStmtQuery")?;

    check_protocol_version(params.protocol_version)?;
    let format = RowFormat::for_version(params.protocol_version);

    let values: Vec<nautilus_core::Value> = params
        .params
        .iter()
        .map(json_to_value)
        .collect::<Result<_, _>>()?;

    let sql = nautilus_dialect::Sql {
        text: params.sql,
        params: values,
    };

    let rows = state
        .execute_direct_query_on(&sql, "rawStmtQuery", params.transaction_id.as_deref())
        .await?;
    data_result(&rows, format)
}
