//! JSON-RPC 2.0 wire types and helpers.
//!
//! This module defines the base JSON-RPC 2.0 protocol structures.

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use serde_json::value::RawValue;

/// JSON-RPC 2.0 request identifier.
///
/// Can be a number, string, or null. The spec allows clients to omit the id
/// for notifications (requests that don't expect a response).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RpcId {
    Number(i64),
    String(String),
    Null,
}

/// JSON-RPC 2.0 request.
///
/// `params` is kept as raw JSON so that each handler deserializes it once,
/// directly into its concrete params type, instead of going through an
/// intermediate `serde_json::Value` DOM on every request.
///
/// # Example
///
/// ```json
/// {
///   "jsonrpc": "2.0",
///   "id": 1,
///   "method": "engine.handshake",
///   "params": { "protocolVersion": 1 }
/// }
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcRequest {
    pub jsonrpc: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<RpcId>,
    pub method: String,
    pub params: Box<RawValue>,
}

/// The JSON text of a successful `result`.
///
/// It comes from a serializer, so it holds exactly one JSON value and goes into
/// the response line as is: nothing parses it again on the way out. One read
/// from a response through `Deserialize` is checked.
#[derive(Clone, PartialEq, Eq)]
pub struct ResultJson(Vec<u8>);

impl ResultJson {
    /// Wrap the bytes a JSON serializer has just written.
    ///
    /// They are not checked: anything but exactly one JSON value in UTF-8
    /// corrupts the response line it is written into.
    pub fn from_serialized(json: Vec<u8>) -> Self {
        Self(json)
    }

    /// The JSON text.
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl std::fmt::Debug for ResultJson {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("ResultJson")
            .field(&String::from_utf8_lossy(&self.0))
            .finish()
    }
}

impl<'de> Deserialize<'de> for ResultJson {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = Box::<RawValue>::deserialize(deserializer)?;
        Ok(Self(Box::<str>::from(raw).into_boxed_bytes().into_vec()))
    }
}

/// JSON-RPC 2.0 response.
///
/// Either contains a `result` (success) or an `error` (failure), but never both.
/// [`RpcResponse::write_line`] puts one on the wire.
///
/// # Example Success
///
/// ```json
/// {
///   "jsonrpc": "2.0",
///   "id": 1,
///   "result": { "engineVersion": "0.1.0" }
/// }
/// ```
///
/// # Example Error
///
/// ```json
/// {
///   "jsonrpc": "2.0",
///   "id": 1,
///   "error": {
///     "code": -32601,
///     "message": "Method not found"
///   }
/// }
/// ```
#[derive(Debug, Clone, Deserialize)]
pub struct RpcResponse {
    pub jsonrpc: String,
    pub id: Option<RpcId>,
    pub result: Option<ResultJson>,
    pub error: Option<RpcError>,
    pub partial: Option<bool>,
}

impl RpcResponse {
    /// Write the response as one line of JSON, newline included.
    ///
    /// An absent `id` is written as `null`, while an absent `result`, `error`
    /// or `partial` is left out.
    pub fn write_line(&self, out: &mut Vec<u8>) -> serde_json::Result<()> {
        self.write_head(out)?;
        if let Some(result) = &self.result {
            out.extend_from_slice(result.as_bytes());
        }
        self.write_tail(out)
    }

    /// Write the part of [`write_line`](Self::write_line) that comes before
    /// the result's text.
    ///
    /// With [`write_tail`](Self::write_tail), a writer can send a large result
    /// straight from its [`ResultJson`] instead of copying it into the line.
    pub fn write_head(&self, out: &mut Vec<u8>) -> serde_json::Result<()> {
        out.extend_from_slice(b"{\"jsonrpc\":");
        serde_json::to_writer(&mut *out, &self.jsonrpc)?;
        out.extend_from_slice(b",\"id\":");
        serde_json::to_writer(&mut *out, &self.id)?;
        if self.result.is_some() {
            out.extend_from_slice(b",\"result\":");
        }
        Ok(())
    }

    /// Write the part of [`write_line`](Self::write_line) that comes after
    /// the result's text, newline included.
    pub fn write_tail(&self, out: &mut Vec<u8>) -> serde_json::Result<()> {
        if let Some(error) = &self.error {
            out.extend_from_slice(b",\"error\":");
            serde_json::to_writer(&mut *out, error)?;
        }
        match self.partial {
            Some(true) => out.extend_from_slice(b",\"partial\":true"),
            Some(false) => out.extend_from_slice(b",\"partial\":false"),
            None => {}
        }
        out.extend_from_slice(b"}\n");
        Ok(())
    }
}

/// JSON-RPC 2.0 error object.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

pub const PARSE_ERROR: i32 = -32700;
pub const INVALID_REQUEST: i32 = -32600;
pub const METHOD_NOT_FOUND: i32 = -32601;
pub const INVALID_PARAMS: i32 = -32602;
pub const INTERNAL_ERROR: i32 = -32603;

/// Create a successful JSON-RPC response.
pub fn ok(id: Option<RpcId>, result: ResultJson) -> RpcResponse {
    RpcResponse {
        jsonrpc: "2.0".to_string(),
        id,
        result: Some(result),
        error: None,
        partial: None,
    }
}

/// Create an error JSON-RPC response.
pub fn err(id: Option<RpcId>, code: i32, message: String, data: Option<Value>) -> RpcResponse {
    RpcResponse {
        jsonrpc: "2.0".to_string(),
        id,
        result: None,
        error: Some(RpcError {
            code,
            message,
            data,
        }),
        partial: None,
    }
}

/// Create a partial (chunked) JSON-RPC response. Used for streaming large result sets.
pub fn ok_partial(id: Option<RpcId>, result: ResultJson) -> RpcResponse {
    RpcResponse {
        jsonrpc: "2.0".to_string(),
        id,
        result: Some(result),
        error: None,
        partial: Some(true),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_rpc_id_serialization() {
        let id = RpcId::Number(42);
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, "42");
        let parsed: RpcId = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, id);

        let id = RpcId::String("abc-123".to_string());
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, r#""abc-123""#);
        let parsed: RpcId = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, id);

        let id = RpcId::Null;
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, "null");
        let parsed: RpcId = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, id);
    }

    #[test]
    fn test_request_serialization() {
        let request = RpcRequest {
            jsonrpc: "2.0".to_string(),
            id: Some(RpcId::Number(1)),
            method: "test.method".to_string(),
            params: serde_json::value::to_raw_value(&json!({"key": "value"})).unwrap(),
        };

        let serialized = serde_json::to_string(&request).unwrap();
        let json: serde_json::Value = serde_json::from_str(&serialized).unwrap();
        assert_eq!(json["jsonrpc"], "2.0");
        assert_eq!(json["id"], 1);
        assert_eq!(json["method"], "test.method");
        assert_eq!(json["params"]["key"], "value");

        let parsed: RpcRequest = serde_json::from_str(&serialized).unwrap();
        assert_eq!(parsed.jsonrpc, "2.0");
        assert_eq!(parsed.id, Some(RpcId::Number(1)));
        assert_eq!(parsed.method, "test.method");
        assert_eq!(parsed.params.get(), r#"{"key":"value"}"#);
    }

    fn result(value: serde_json::Value) -> ResultJson {
        ResultJson::from_serialized(serde_json::to_vec(&value).unwrap())
    }

    fn line(response: &RpcResponse) -> String {
        let mut out = Vec::new();
        response.write_line(&mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn test_response_ok() {
        let response = ok(Some(RpcId::Number(1)), result(json!({"status": "ok"})));

        assert_eq!(response.jsonrpc, "2.0");
        assert_eq!(response.id, Some(RpcId::Number(1)));
        assert!(response.result.is_some());
        assert!(response.error.is_none());

        let json: serde_json::Value = serde_json::from_str(&line(&response)).unwrap();
        assert_eq!(json["result"]["status"], "ok");
        assert!(json.get("error").is_none());
    }

    #[test]
    fn a_response_line_has_the_fields_in_order_and_leaves_out_the_absent_ones() {
        assert_eq!(
            line(&ok(Some(RpcId::Number(1)), result(json!({"data": []})))),
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"data\":[]}}\n"
        );
        assert_eq!(
            line(&ok_partial(
                Some(RpcId::String("a\"b".to_string())),
                result(json!({"data": [1]}))
            )),
            "{\"jsonrpc\":\"2.0\",\"id\":\"a\\\"b\",\"result\":{\"data\":[1]},\"partial\":true}\n"
        );
        assert_eq!(
            line(&err(None, PARSE_ERROR, "Parse error".to_string(), None)),
            "{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32700,\"message\":\"Parse error\"}}\n"
        );
        assert_eq!(
            line(&err(
                Some(RpcId::Null),
                INVALID_PARAMS,
                "bad".to_string(),
                Some(json!({"field": "x"}))
            )),
            "{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32602,\"message\":\"bad\",\"data\":{\"field\":\"x\"}}}\n"
        );
    }

    #[test]
    fn head_result_and_tail_make_up_the_line() {
        let response = ok_partial(Some(RpcId::Number(9)), result(json!({"count": 3})));
        let mut parts = Vec::new();
        response.write_head(&mut parts).unwrap();
        parts.extend_from_slice(response.result.as_ref().unwrap().as_bytes());
        response.write_tail(&mut parts).unwrap();

        assert_eq!(String::from_utf8(parts).unwrap(), line(&response));
    }

    #[test]
    fn a_written_line_reads_back_with_the_same_result_text() {
        let text = r#"{"data":[{"User__name":"é \"q\"","n":1.5}]}"#.as_bytes();
        let response = ok(
            Some(RpcId::Number(4)),
            ResultJson::from_serialized(text.to_vec()),
        );

        let read: RpcResponse = serde_json::from_str(&line(&response)).unwrap();

        assert_eq!(read.id, Some(RpcId::Number(4)));
        assert_eq!(read.result.unwrap().as_bytes(), text);
        assert!(read.error.is_none());
        assert!(read.partial.is_none());
    }

    #[test]
    fn reading_a_result_rejects_text_that_is_not_json() {
        let read =
            serde_json::from_str::<RpcResponse>(r#"{"jsonrpc":"2.0","id":1,"result":{"data":[}"#);
        assert!(read.is_err());
    }

    #[test]
    fn test_response_error() {
        let response = err(
            Some(RpcId::Number(2)),
            METHOD_NOT_FOUND,
            "Method not found".to_string(),
            Some(json!({"method": "unknown.method"})),
        );

        assert_eq!(response.jsonrpc, "2.0");
        assert_eq!(response.id, Some(RpcId::Number(2)));
        assert!(response.result.is_none());
        assert!(response.error.is_some());

        let error = response.error.unwrap();
        assert_eq!(error.code, METHOD_NOT_FOUND);
        assert_eq!(error.message, "Method not found");
        assert_eq!(error.data.unwrap()["method"], "unknown.method");
    }

    #[test]
    fn test_notification_no_id() {
        let request = RpcRequest {
            jsonrpc: "2.0".to_string(),
            id: None,
            method: "notification".to_string(),
            params: serde_json::value::to_raw_value(&json!(null)).unwrap(),
        };

        let json = serde_json::to_value(&request).unwrap();
        assert!(json["id"].is_null() || !json.as_object().unwrap().contains_key("id"));
    }
}
