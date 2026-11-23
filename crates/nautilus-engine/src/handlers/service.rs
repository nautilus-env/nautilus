//! The methods that answer about the engine itself rather than about a model:
//! the handshake, the runtime counters and schema validation.

use nautilus_protocol::{
    EngineMetricsParams, HandshakeParams, HandshakeResult, PROTOCOL_VERSION, ProtocolError,
    ResultJson, RpcRequest, SchemaValidateParams, SchemaValidateResult, check_protocol_version,
};
use nautilus_schema::{Severity, analyze};

use super::request::parse_params;
use crate::conversion::result_json;
use crate::state::EngineState;

/// Handle engine.handshake
pub(super) async fn handle_handshake(
    _state: &EngineState,
    request: RpcRequest,
) -> Result<ResultJson, ProtocolError> {
    let params: HandshakeParams = parse_params(&request, "handshake")?;

    check_protocol_version(params.protocol_version)?;

    let result = HandshakeResult {
        engine_version: env!("CARGO_PKG_VERSION").to_string(),
        protocol_version: PROTOCOL_VERSION,
    };

    result_json(&result)
}

/// Handle `engine.metrics`.
pub(super) async fn handle_engine_metrics(
    state: &EngineState,
    request: RpcRequest,
) -> Result<ResultJson, ProtocolError> {
    let params: EngineMetricsParams = parse_params(&request, "engine.metrics")?;

    check_protocol_version(params.protocol_version)?;

    result_json(&state.metrics_snapshot(params.reset).await)
}

pub(super) async fn handle_schema_validate(
    _state: &EngineState,
    request: RpcRequest,
) -> Result<ResultJson, ProtocolError> {
    let params: SchemaValidateParams = parse_params(&request, "schema.validate")?;

    check_protocol_version(params.protocol_version)?;

    let analysis = analyze(&params.schema);
    let errors: Vec<String> = analysis
        .diagnostics
        .into_iter()
        .filter(|diagnostic| diagnostic.severity == Severity::Error)
        .map(|diagnostic| diagnostic.message)
        .collect();

    let result = SchemaValidateResult {
        valid: errors.is_empty(),
        errors: (!errors.is_empty()).then_some(errors),
    };

    result_json(&result)
}
