//! # Nautilus Protocol
//!
//! JSON-RPC 2.0 protocol for multi-language Nautilus clients.
//!
//! This crate defines the stable wire format for communication between:
//! - Language-specific clients (JavaScript, Python, etc.)
//! - The Nautilus engine (Rust binary running over stdin/stdout)
//!
//! ## Protocol Overview
//!
//! - **Transport**: Line-delimited JSON over stdin/stdout
//! - **Format**: JSON-RPC 2.0
//! - **Versioning**: Protocol version included in every request; the
//!   handshake settles the one a session speaks, and [`RowFormat`] says how
//!   results carry rows in it
//!
//! ## Example Usage
//!
//! ```rust
//! use nautilus_protocol::*;
//! use serde_json::json;
//! let request = RpcRequest {
//!     jsonrpc: "2.0".to_string(),
//!     id: Some(RpcId::Number(1)),
//!     method: ENGINE_HANDSHAKE.to_string(),
//!     params: serde_json::value::to_raw_value(&HandshakeParams {
//!         protocol_version: PROTOCOL_VERSION,
//!         client_name: Some("nautilus-js".to_string()),
//!         client_version: Some("0.1.0".to_string()),
//!     }).unwrap(),
//!     trace_context: None,
//! };
//! let json = serde_json::to_string(&request).unwrap();
//! ```

#![forbid(unsafe_code)]
#![warn(unreachable_pub)]

pub mod error;
pub mod methods;
pub mod rows;
pub mod version;
pub mod wire;

pub use error::{BatchOperationErrorData, ProtocolError, ProtocolErrorCause, Result};
pub use methods::{
    AggregateParams, BatchOperation, CallRoutineParams, CountParams, CreateManyParams,
    CreateParams, DeleteManyParams, DeleteParams, ENGINE_HANDSHAKE, ENGINE_METRICS,
    ENGINE_QUERY_EVENTS, EXECUTE_RAW, EngineMetricsParams, EngineMetricsResult, ExplainParams,
    ExplainResult, FindFirstOrThrowParams, FindFirstParams, FindManyParams,
    FindUniqueOrThrowParams, FindUniqueParams, FunctionSourceArgs, GroupByParams, HandshakeParams,
    HandshakeResult, IsolationLevel, MethodMetrics, MutationResult, PlanCacheMetrics,
    PlanCacheSectionMetrics, PoolMetrics, QUERY_AGGREGATE, QUERY_CALL_FUNCTION,
    QUERY_CALL_PROCEDURE, QUERY_COUNT, QUERY_CREATE, QUERY_CREATE_MANY, QUERY_DELETE,
    QUERY_DELETE_MANY, QUERY_EVENT, QUERY_EXPLAIN, QUERY_FIND_FIRST, QUERY_FIND_FIRST_OR_THROW,
    QUERY_FIND_MANY, QUERY_FIND_UNIQUE, QUERY_FIND_UNIQUE_OR_THROW, QUERY_GROUP_BY, QUERY_RAW,
    QUERY_UPDATE, QUERY_UPDATE_MANY, QUERY_UPSERT, QueryEvent, QueryEventsParams,
    QueryEventsResult, QueryResult, REQUEST_CANCEL, RawParamType, RawSql, RawSqlParams,
    RequestCancelParams, RequestCancelResult, SCHEMA_VALIDATE, SchemaValidateParams,
    SchemaValidateResult, TRANSACTION_BATCH, TRANSACTION_COMMIT, TRANSACTION_ROLLBACK,
    TRANSACTION_START, TransactionBatchParams, TransactionBatchResult, TransactionCommitParams,
    TransactionCommitResult, TransactionRollbackParams, TransactionRollbackResult,
    TransactionStartParams, TransactionStartResult, UpdateManyParams, UpdateParams, UpsertParams,
};
pub use rows::{IncludeColumn, RowColumn, RowFormat, RowSet};
pub use version::{
    MIN_PROTOCOL_VERSION, PROTOCOL_VERSION, ProtocolVersion, check_protocol_version,
};
pub use wire::{ResultJson, RpcError, RpcId, RpcRequest, RpcResponse};
