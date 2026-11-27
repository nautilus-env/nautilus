//! Engine state: the schema, connections and caches every handler reads from.

mod database;
mod execution;
#[cfg(test)]
mod tests;
mod transactions;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use tokio::sync::{Mutex, mpsc};

use nautilus_connector::ConnectorPoolOptions;
use nautilus_dialect::Dialect;
use nautilus_migrate::DatabaseProvider;
use nautilus_protocol::{EngineMetricsResult, ProtocolError};
use nautilus_schema::ir::{ModelIr, SchemaIr};

use crate::filter::RelationMap;
use crate::metadata::ModelMetadata;
use crate::metrics::EngineMetrics;
use crate::plan_cache::PlanCache;
use crate::pool_options::EnginePoolOptions;
use crate::transport::Outgoing;
use crate::{EngineError, datasource_provider, resolve_datasource_url};

use database::build_client;

pub use database::DatabaseClient;
pub(crate) use database::connector_to_protocol;
pub use transactions::{ActiveTransaction, TransactionClient};

/// The session's query-event switch and the transport channel the events go
/// to. Without a channel, as in an embedding process, nothing is reported.
#[derive(Default)]
struct QueryEvents {
    enabled: AtomicBool,
    sink: Option<mpsc::WeakSender<Outgoing>>,
}

/// Engine state holding parsed schema and database connection.
pub struct EngineState {
    /// Cached per-model metadata reused by the hot query paths.
    model_metadata: HashMap<String, ModelMetadata>,
    /// The full validated schema IR.
    schema: SchemaIr,
    /// SQL dialect renderer.
    dialect: Arc<dyn Dialect + Send + Sync>,
    /// Database connection (pooled / proxied URL).
    client: DatabaseClient,
    /// Optional direct connection that bypasses poolers like PgBouncer.
    /// Used for raw SQL queries when `direct_url` is configured in the schema.
    direct_client: Option<DatabaseClient>,
    /// Active interactive transactions, keyed by transaction ID.
    transactions: Arc<Mutex<HashMap<String, ActiveTransaction>>>,
    /// Recently expired interactive transactions, kept briefly so late follow-up
    /// calls still report a timeout instead of an unknown transaction.
    expired_transactions: Arc<Mutex<HashMap<String, Instant>>>,
    /// Cached SQL plans for repeated read shapes (e.g. `findUnique` by id).
    plan_cache: PlanCache,
    /// Upper bound on requests the transport handles concurrently.
    max_concurrent_requests: usize,
    /// Duration past which an executed statement is logged, when configured.
    slow_query_threshold: Option<Duration>,
    /// The query events the client asked for, and where they go.
    query_events: QueryEvents,
    /// Backend this state is connected to.
    provider: DatabaseProvider,
    /// Runtime counters served by `engine.metrics`.
    metrics: EngineMetrics,
}

impl EngineState {
    /// Create a new engine state by connecting to the database.
    ///
    /// `direct_url`, when provided, opens a second connection that bypasses
    /// poolers (e.g. PgBouncer). Raw SQL queries prefer this connection.
    pub async fn new(
        schema: SchemaIr,
        database_url: String,
        direct_url: Option<String>,
    ) -> Result<Self, EngineError> {
        Self::new_with_engine_pool_options(
            schema,
            database_url,
            direct_url,
            EnginePoolOptions::default(),
        )
        .await
    }

    /// Create a new engine state by connecting to the database with explicit pool overrides.
    ///
    /// `direct_url`, when provided, opens a second connection that bypasses
    /// poolers (e.g. PgBouncer). Raw SQL queries prefer this connection.
    pub async fn new_with_pool_options(
        schema: SchemaIr,
        database_url: String,
        direct_url: Option<String>,
        pool_options: ConnectorPoolOptions,
    ) -> Result<Self, EngineError> {
        Self::new_with_engine_pool_options(
            schema,
            database_url,
            direct_url,
            EnginePoolOptions::from_connector_pool_options(pool_options),
        )
        .await
    }

    /// Create a new engine state with explicit engine-level pool overrides.
    ///
    /// # Errors
    ///
    /// [`EngineError::MissingDatasource`] or [`EngineError::UnsupportedProvider`]
    /// when the schema names no backend the engine serves,
    /// [`EngineError::DatabaseUrl`] when a URL is an `env(...)` reference to an
    /// unset variable, and [`EngineError::Connector`] when a connection fails.
    pub async fn new_with_engine_pool_options(
        schema: SchemaIr,
        database_url: String,
        direct_url: Option<String>,
        pool_options: EnginePoolOptions,
    ) -> Result<Self, EngineError> {
        let provider = datasource_provider(&schema)?;

        // Only PostgreSQL stores composite types as native (non-JSON) values,
        // which require record-literal decoding on read.
        let native_composites = matches!(provider, DatabaseProvider::Postgres);
        let model_metadata = schema
            .models
            .iter()
            .map(|(name, model)| {
                (
                    name.clone(),
                    ModelMetadata::new(model, &schema.composite_types, native_composites),
                )
            })
            .collect();

        let resolved_url = resolve_datasource_url(&database_url)?;
        let (dialect, client) = build_client(provider, &resolved_url, pool_options).await?;

        let direct_client = if let Some(raw_direct) = direct_url {
            let resolved_direct = resolve_datasource_url(&raw_direct)?;
            let (_, dc) = build_client(provider, &resolved_direct, pool_options).await?;
            Some(dc)
        } else {
            None
        };

        let state = EngineState {
            model_metadata,
            schema,
            dialect,
            client,
            direct_client,
            transactions: Arc::new(Mutex::new(HashMap::new())),
            expired_transactions: Arc::new(Mutex::new(HashMap::new())),
            plan_cache: PlanCache::default(),
            max_concurrent_requests: pool_options.resolved_max_concurrent_requests(),
            slow_query_threshold: crate::observability::slow_query_threshold(),
            query_events: QueryEvents::default(),
            provider,
            metrics: EngineMetrics::default(),
        };
        Ok(state)
    }

    /// The validated schema this state serves.
    pub fn schema(&self) -> &SchemaIr {
        &self.schema
    }

    /// SQL renderer for the connected backend.
    pub fn dialect(&self) -> &(dyn Dialect + Send + Sync) {
        self.dialect.as_ref()
    }

    /// The pooled connection that runs statements outside a transaction.
    pub fn client(&self) -> &DatabaseClient {
        &self.client
    }

    /// Model lookup map (logical name -> IR), borrowed from the schema IR.
    pub fn models(&self) -> &HashMap<String, ModelIr> {
        &self.schema().models
    }

    /// Read-plan cache shared by hot read paths.
    pub(crate) fn plan_cache(&self) -> &PlanCache {
        &self.plan_cache
    }

    /// Backend this state is connected to.
    pub fn provider(&self) -> DatabaseProvider {
        self.provider
    }

    /// Most bind parameters one statement may carry on this backend.
    pub(crate) fn max_bind_parameters(&self) -> usize {
        match self.provider {
            DatabaseProvider::Postgres | DatabaseProvider::Mysql => 65_535,
            DatabaseProvider::Sqlite => 32_766,
        }
    }

    /// Record one dispatched request against the per-method counters.
    pub(crate) fn record_request(&self, method: &str, elapsed: Duration, failed: bool) {
        self.metrics.record(method, elapsed, failed);
    }

    /// Snapshot every runtime counter, optionally zeroing the cumulative ones.
    pub(crate) async fn metrics_snapshot(&self, reset: bool) -> EngineMetricsResult {
        let snapshot = EngineMetricsResult {
            uptime_seconds: self.metrics.uptime(),
            plan_cache: self.plan_cache.metrics(),
            pool: self.client().pool_metrics(),
            active_transactions: self.transactions.lock().await.len(),
            methods: self.metrics.method_snapshot(),
        };
        if reset {
            self.metrics.reset();
            self.plan_cache.reset_metrics();
        }
        snapshot
    }

    /// Whether executed statements are timed against a slow-statement
    /// threshold, set through `NAUTILUS_SLOW_QUERY_MS`.
    pub(crate) fn logs_slow_statements(&self) -> bool {
        self.slow_query_threshold.is_some()
    }

    /// Send query events to `sink`, the transport's outgoing lines, while a
    /// client has them on. Weak, so the transport still sees its channel close.
    pub(crate) fn attach_query_events(&mut self, sink: mpsc::WeakSender<Outgoing>) {
        self.query_events.sink = Some(sink);
    }

    /// Turn the query events on or off for the requests read from now on.
    pub(crate) fn set_query_events(&self, enabled: bool) {
        self.query_events.enabled.store(enabled, Ordering::Relaxed);
    }

    /// Whether the statements run now are reported to the client.
    pub(crate) fn reports_queries(&self) -> bool {
        self.query_events.sink.is_some() && self.query_events.enabled.load(Ordering::Relaxed)
    }

    /// Hand one query event line to the transport, which writes it before the
    /// reply of the request that ran the statement.
    pub(crate) async fn send_query_event(&self, line: Vec<u8>) {
        if let Some(sink) = self
            .query_events
            .sink
            .as_ref()
            .and_then(mpsc::WeakSender::upgrade)
        {
            let _ = sink.send(Outgoing::Notification(line)).await;
        }
    }

    /// Upper bound on requests the transport handles concurrently.
    pub fn max_concurrent_requests(&self) -> usize {
        self.max_concurrent_requests
    }

    /// Whether the active backend stores composite types as native PostgreSQL
    /// composite types (and therefore needs `Value::Composite` binding) rather
    /// than as JSON. Only PostgreSQL supports user-defined composite types.
    pub(crate) fn uses_native_composite_types(&self) -> bool {
        matches!(self.client(), DatabaseClient::Postgres(_))
    }

    /// Return cached metadata for a validated model.
    pub(crate) fn model_metadata(&self, model: &ModelIr) -> &ModelMetadata {
        self.model_metadata
            .get(&model.logical_name)
            .expect("engine metadata missing for validated model")
    }

    /// Return the lazily cached relation map for a validated model.
    pub(crate) fn relation_map_for_model(
        &self,
        model: &ModelIr,
    ) -> Result<&RelationMap, ProtocolError> {
        self.model_metadata(model)
            .relation_map(model, &self.schema().models)
    }

    /// Look up a related model together with its cached metadata.
    pub(crate) fn related_model(&self, model_name: &str) -> Option<(&ModelIr, &ModelMetadata)> {
        Some((
            self.schema().models.get(model_name)?,
            self.model_metadata.get(model_name)?,
        ))
    }
}
