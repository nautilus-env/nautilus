//! Statement execution: every read and write reaches the database through one
//! of these entry points, which pick the pooled, direct or transaction-scoped
//! connection and observe what they run.

use std::future::Future;
use std::time::{Instant, SystemTime};

use nautilus_connector::{
    ConnectorError, Executor, MysqlWarnings, Row, RowStream, SqlxErrorKind, execute_all,
};
use nautilus_dialect::Sql;
use nautilus_protocol::ProtocolError;
use tracing::Instrument;

use crate::observability;
use crate::state::EngineState;
use crate::state::database::connector_to_protocol;

/// What the engine records about one statement while it runs: its span, and
/// the clock the slow-statement log and the query event read. The clock is
/// left unread when neither of them is on, so the default configuration costs
/// the hot path a disabled span and nothing else.
pub(crate) struct StatementObservation {
    span: tracing::Span,
    started: Option<Instant>,
    started_at: Option<SystemTime>,
}

impl StatementObservation {
    /// The span the statement runs in.
    pub(crate) fn span(&self) -> &tracing::Span {
        &self.span
    }

    /// Whether finishing it needs the statement: to log it when slow or
    /// report it to the client.
    pub(crate) fn is_timed(&self) -> bool {
        self.started.is_some()
    }
}

impl EngineState {
    /// Execute modeled SQL and restore its full protocol field names.
    pub(crate) async fn execute_output_on(
        &self,
        output: &nautilus_dialect::SqlOutput,
        context: &str,
        tx_id: Option<&str>,
    ) -> Result<Vec<Row>, ProtocolError> {
        let rows = self.execute_query_on(&output.sql, context, tx_id).await?;
        if output.aliases.is_empty() {
            return Ok(rows);
        }
        Ok(rows
            .into_iter()
            .map(|row| row.restore_result_names(&output.aliases))
            .collect())
    }

    /// Execute raw DDL SQL statements against the database.
    ///
    /// Used for running migrations (CREATE TABLE, etc.).
    pub async fn execute_ddl_sql(&self, statements: Vec<String>) -> Result<(), ConnectorError> {
        for stmt in &statements {
            if stmt.trim().is_empty() {
                continue;
            }
            self.client().execute_raw(stmt).await?;
        }
        Ok(())
    }

    /// Execute the `--migrate` DDL, skipping each object that already exists.
    ///
    /// Every statement is written `IF NOT EXISTS` (or catches the duplicate)
    /// except MySQL's `CREATE INDEX`, which has no such clause: without the
    /// skip, a schema with an `@@index` fails the second time the engine starts.
    pub(crate) async fn create_missing_schema_objects(
        &self,
        statements: Vec<String>,
    ) -> Result<(), ConnectorError> {
        for stmt in &statements {
            if stmt.trim().is_empty() {
                continue;
            }
            match self.client().execute_raw(stmt).await {
                Err(err) if err.sqlx_kind() == SqlxErrorKind::DuplicateObject => {
                    tracing::debug!(statement = %stmt, "schema object already exists, skipped");
                }
                result => result?,
            }
        }
        Ok(())
    }

    /// Start observing a statement: open its span and, when the slow-statement
    /// log or the query events need it, read the clock.
    pub(crate) fn observe_statement(&self, sql: &Sql, context: &str) -> StatementObservation {
        let reports = self.reports_queries();
        let timed = reports || self.logs_slow_statements();
        StatementObservation {
            span: observability::statement_span(
                observability::db_system_name(self.provider()),
                &sql.text,
                context,
            ),
            started: timed.then(Instant::now),
            started_at: reports.then(SystemTime::now),
        }
    }

    /// Close the observation of a statement that ended with `error`, or
    /// succeeded: mark its span, log it when slow, report it when the client
    /// asked for query events. `sql` may be left out of an observation that
    /// [`StatementObservation::is_timed`] says is not timed.
    pub(crate) async fn finish_statement(
        &self,
        observation: StatementObservation,
        sql: Option<&Sql>,
        context: &str,
        tx_id: Option<&str>,
        error: Option<&ProtocolError>,
    ) {
        if let Some(error) = error {
            observability::record_span_error(&observation.span, error);
        }
        let (Some(started), Some(sql)) = (observation.started, sql) else {
            return;
        };
        let elapsed = started.elapsed();
        observability::report_slow_statement(
            self.slow_query_threshold,
            elapsed,
            context,
            &sql.text,
        );
        let Some(started_at) = observation.started_at else {
            return;
        };
        match observability::query_event_line(
            super::transactions::query_event_transaction_id(tx_id),
            context,
            &sql.text,
            &sql.params,
            started_at,
            elapsed,
            error.is_none(),
        ) {
            Ok(line) => self.send_query_event(line).await,
            Err(e) => tracing::warn!(error = %e, "failed to serialize a query event"),
        }
    }

    /// Run one statement under observation.
    async fn observed<T>(
        &self,
        sql: &Sql,
        context: &str,
        tx_id: Option<&str>,
        run: impl Future<Output = Result<T, ProtocolError>>,
    ) -> Result<T, ProtocolError> {
        let observation = self.observe_statement(sql, context);
        let outcome = run.instrument(observation.span.clone()).await;
        self.finish_statement(
            observation,
            Some(sql),
            context,
            tx_id,
            outcome.as_ref().err(),
        )
        .await;
        outcome
    }

    /// Execute a SQL query, optionally inside a transaction.
    ///
    /// If `tx_id` is `Some`, the query runs on the transaction's connection;
    /// otherwise it runs on the pool-backed default connection.
    pub async fn execute_query_on(
        &self,
        sql: &Sql,
        context: &str,
        tx_id: Option<&str>,
    ) -> Result<Vec<Row>, ProtocolError> {
        self.observed(sql, context, tx_id, async {
            match tx_id {
                None => self.client().execute_query(sql, context).await,
                Some(id) => {
                    let tx_client = self.transaction_client_for_request(id).await?;
                    execute_all(tx_client.executor(), sql)
                        .await
                        .map_err(|e| connector_to_protocol(e, context))
                }
            }
        })
        .await
    }

    /// Execute a SQL query and return a row-by-row stream, optionally inside a
    /// transaction.
    ///
    /// Unlike [`Self::execute_query_on`], which buffers the full result set,
    /// this path keeps memory bounded for large reads by streaming each row
    /// through a worker-owned connection. The returned stream is `'static`,
    /// so the caller can move it between tasks; dropping the stream
    /// mid-iteration releases the connection cleanly.
    ///
    /// The statement is not observed here, unlike the other entry points: it
    /// runs while the caller drains the stream, so its span, slow-statement
    /// record and query event are the caller's to emit.
    pub async fn execute_query_stream_on(
        &self,
        sql: Sql,
        tx_id: Option<&str>,
    ) -> Result<RowStream<'static>, ProtocolError> {
        match tx_id {
            None => Ok(self.client().execute_query_stream(sql)),
            Some(id) => {
                let tx_client = self.transaction_client_for_request(id).await?;
                Ok(tx_client.stream(sql))
            }
        }
    }

    /// Execute a SQL query using the direct connection when available, otherwise the pooled one.
    ///
    /// Raw SQL queries should use this so they bypass connection poolers
    /// (e.g. PgBouncer) when possible and disable sqlx statement persistence.
    /// If a `tx_id` is provided the query always runs on the transaction's
    /// connection regardless.
    pub async fn execute_direct_query_on(
        &self,
        sql: &Sql,
        context: &str,
        tx_id: Option<&str>,
    ) -> Result<Vec<Row>, ProtocolError> {
        self.observed(sql, context, tx_id, async {
            match tx_id {
                Some(tx_id) => {
                    let tx_client = self.transaction_client_for_request(tx_id).await?;
                    tx_client
                        .executor()
                        .execute_collect_unprepared(sql)
                        .await
                        .map_err(|e| connector_to_protocol(e, context))
                }
                None => match &self.direct_client {
                    Some(direct) => direct.execute_query_unprepared(sql, context).await,
                    None => self.client().execute_query_unprepared(sql, context).await,
                },
            }
        })
        .await
    }

    /// [`Self::execute_affected_on`] on the direct connection when one is
    /// configured, as [`Self::execute_direct_query_on`] runs a query.
    pub async fn execute_direct_affected_on(
        &self,
        sql: &Sql,
        context: &str,
        tx_id: Option<&str>,
    ) -> Result<usize, ProtocolError> {
        let Some(direct) = self.direct_client.as_ref().filter(|_| tx_id.is_none()) else {
            return self.execute_affected_on(sql, context, tx_id).await;
        };
        self.observed(sql, context, tx_id, direct.execute_affected(sql, context))
            .await
    }

    /// Execute a mutation SQL and return the affected-row count, optionally
    /// inside a transaction.
    ///
    /// Use this when `return_data = false` so no RETURNING clause is emitted.
    pub async fn execute_affected_on(
        &self,
        sql: &Sql,
        context: &str,
        tx_id: Option<&str>,
    ) -> Result<usize, ProtocolError> {
        self.observed(sql, context, tx_id, async {
            match tx_id {
                None => self.client().execute_affected(sql, context).await,
                Some(id) => {
                    let tx_client = self.transaction_client_for_request(id).await?;
                    tx_client
                        .executor()
                        .execute_affected(sql)
                        .await
                        .map_err(|e| connector_to_protocol(e, context))
                }
            }
        })
        .await
    }

    /// [`Self::execute_affected_on`] inside the transaction `tx_id`, which also
    /// reads back the warnings the statement raised on MySQL (`None`
    /// elsewhere).
    pub(crate) async fn execute_affected_with_warnings_on(
        &self,
        sql: &Sql,
        context: &str,
        tx_id: &str,
    ) -> Result<(usize, Option<MysqlWarnings>), ProtocolError> {
        self.observed(sql, context, Some(tx_id), async {
            let tx_client = self.transaction_client_for_request(tx_id).await?;
            tx_client
                .executor()
                .execute_affected_with_warnings(sql)
                .await
                .map_err(|e| connector_to_protocol(e, context))
        })
        .await
    }
}
