//! Nautilus protocol method definitions.
//!
//! This module defines stable method names and their request/response payloads,
//! one module per family of methods. The names below are the public surface:
//! the modules themselves are an internal arrangement.

mod aggregate;
mod engine;
mod raw;
mod read;
mod routine;
mod schema;
mod transaction;
mod write;

pub use aggregate::{
    AggregateParams, CountParams, GroupByParams, QUERY_AGGREGATE, QUERY_COUNT, QUERY_GROUP_BY,
};
pub use engine::{
    ENGINE_HANDSHAKE, ENGINE_METRICS, ENGINE_QUERY_EVENTS, EngineMetricsParams,
    EngineMetricsResult, HandshakeParams, HandshakeResult, MethodMetrics, PlanCacheMetrics,
    PlanCacheSectionMetrics, PoolMetrics, QUERY_EVENT, QueryEvent, QueryEventsParams,
    QueryEventsResult, REQUEST_CANCEL, RequestCancelParams, RequestCancelResult,
};
pub use raw::{EXECUTE_RAW, QUERY_RAW, RawParamType, RawSql, RawSqlParams};
pub use read::{
    ExplainParams, ExplainResult, FindFirstOrThrowParams, FindFirstParams, FindManyParams,
    FindUniqueOrThrowParams, FindUniqueParams, QUERY_EXPLAIN, QUERY_FIND_FIRST,
    QUERY_FIND_FIRST_OR_THROW, QUERY_FIND_MANY, QUERY_FIND_UNIQUE, QUERY_FIND_UNIQUE_OR_THROW,
    QueryResult,
};
pub use routine::{
    CallRoutineParams, FunctionSourceArgs, QUERY_CALL_FUNCTION, QUERY_CALL_PROCEDURE,
};
pub use schema::{SCHEMA_VALIDATE, SchemaValidateParams, SchemaValidateResult};
pub use transaction::{
    BatchOperation, IsolationLevel, TRANSACTION_BATCH, TRANSACTION_COMMIT, TRANSACTION_ROLLBACK,
    TRANSACTION_START, TransactionBatchParams, TransactionBatchResult, TransactionCommitParams,
    TransactionCommitResult, TransactionRollbackParams, TransactionRollbackResult,
    TransactionStartParams, TransactionStartResult,
};
pub use write::{
    CreateManyParams, CreateParams, DeleteManyParams, DeleteParams, MutationResult, QUERY_CREATE,
    QUERY_CREATE_MANY, QUERY_DELETE, QUERY_DELETE_MANY, QUERY_UPDATE, QUERY_UPDATE_MANY,
    QUERY_UPSERT, UpdateManyParams, UpdateParams, UpsertParams,
};
