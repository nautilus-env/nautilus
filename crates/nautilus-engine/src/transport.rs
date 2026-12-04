//! JSON-RPC 2.0 request loop over stdin/stdout.
//!
//! Reads newline-delimited JSON-RPC requests from stdin, spawns a Tokio task
//! per request for concurrent handling, and writes responses through a
//! dedicated writer task. Handler panics are caught via `catch_unwind` and
//! converted into JSON-RPC internal-error responses so the client never hangs.
//!
//! Request lines and the waiting queue are bounded. Transaction completion and
//! cancellation can proceed while ordinary queries are waiting on capacity.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{self as tokio_io, AsyncBufRead, AsyncBufReadExt, AsyncWriteExt};
use tokio::sync::{Mutex, Semaphore, mpsc};
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;

use nautilus_protocol::wire::{err, ok};
use nautilus_protocol::{
    ENGINE_QUERY_EVENTS, QueryEventsParams, QueryEventsResult, REQUEST_CANCEL, RequestCancelParams,
    RequestCancelResult, RpcId, RpcRequest, RpcResponse, TRANSACTION_COMMIT, TRANSACTION_ROLLBACK,
    check_protocol_version,
};

use crate::EngineError;
use crate::conversion::result_json;
use crate::handlers;
use crate::state::EngineState;

use futures::FutureExt;
use std::panic::AssertUnwindSafe;

const TRANSACTION_REAPER_INTERVAL: Duration = Duration::from_millis(250);

/// Maximum accepted size, in bytes, of a single newline-delimited request.
///
/// stdin is written by the client library, so a line this large means a
/// malformed or hostile writer; without a cap the read buffer would grow along
/// with it until the process runs out of memory.
const MAX_REQUEST_LINE_BYTES: usize = 64 * 1024 * 1024;

type ActiveRequests = Arc<Mutex<HashMap<RpcId, JoinHandle<()>>>>;

/// One line the writer task puts on stdout.
#[derive(Debug)]
pub enum Outgoing {
    /// A reply, partial or final, to a request.
    Response(RpcResponse),
    /// A notification already written as one line, newline included.
    Notification(Vec<u8>),
}

impl From<RpcResponse> for Outgoing {
    fn from(response: RpcResponse) -> Self {
        Self::Response(response)
    }
}

impl Outgoing {
    /// The reply this line carries, or `None` for a notification.
    pub fn into_response(self) -> Option<RpcResponse> {
        match self {
            Self::Response(response) => Some(response),
            Self::Notification(_) => None,
        }
    }
}

/// Outcome of reading one newline-delimited request from stdin.
enum RequestLine {
    /// A complete line was read into the buffer.
    Read,
    /// The line exceeded the byte limit and was discarded.
    TooLong,
    /// stdin reached end of file.
    Eof,
}

/// Read one newline-delimited line into `line`, discarding it entirely when it
/// grows past `max_bytes`.
///
/// Tokio's `read_line` has no length bound, so a single unterminated line would
/// otherwise be buffered in full before the parser ever saw it. An oversized
/// line is drained up to its newline so the following requests stay readable.
async fn read_request_line<R>(
    reader: &mut R,
    line: &mut Vec<u8>,
    max_bytes: usize,
) -> std::io::Result<RequestLine>
where
    R: AsyncBufRead + Unpin,
{
    line.clear();
    let mut too_long = false;

    loop {
        let (consumed, complete) = {
            let available = reader.fill_buf().await?;
            if available.is_empty() {
                return Ok(if too_long {
                    RequestLine::TooLong
                } else if line.is_empty() {
                    RequestLine::Eof
                } else {
                    RequestLine::Read
                });
            }

            let (chunk, complete) = match available.iter().position(|byte| *byte == b'\n') {
                Some(index) => (&available[..=index], true),
                None => (available, false),
            };

            if too_long || line.len() + chunk.len() > max_bytes {
                too_long = true;
                line.clear();
            } else {
                line.extend_from_slice(chunk);
            }

            (chunk.len(), complete)
        };

        reader.consume(consumed);

        if complete {
            return Ok(if too_long {
                RequestLine::TooLong
            } else {
                RequestLine::Read
            });
        }
    }
}

fn spawn_transaction_reaper(state: Arc<EngineState>) -> JoinHandle<()> {
    spawn_transaction_reaper_with_interval(state, TRANSACTION_REAPER_INTERVAL)
}

fn spawn_transaction_reaper_with_interval(
    state: Arc<EngineState>,
    interval: Duration,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);

        loop {
            ticker.tick().await;
            state.reap_expired_transactions().await;
        }
    })
}

async fn take_active_request(
    active_requests: &ActiveRequests,
    request_id: &RpcId,
) -> Option<JoinHandle<()>> {
    active_requests.lock().await.remove(request_id)
}

/// Whether `request_id` names a request still being served; reusing it would
/// replace that request's handle and make it uncancellable.
async fn is_in_flight(active_requests: &ActiveRequests, request_id: &RpcId) -> bool {
    active_requests.lock().await.contains_key(request_id)
}

/// Abort the engine task serving an in-flight request.
///
/// Aborting the task drops the future waiting on the database; the statement
/// itself keeps running server-side until it completes or hits the datasource's
/// `statement_timeout` / `max_execution_time`. Only that server-side limit ends
/// a runaway query.
async fn handle_cancel_request(
    request: RpcRequest,
    active_requests: &ActiveRequests,
) -> Option<RpcResponse> {
    let response_id = request.id.clone();
    let params: RequestCancelParams = match serde_json::from_str(request.params.get()) {
        Ok(params) => params,
        Err(e) => {
            return response_id.map(|id| {
                err(
                    Some(id),
                    -32602,
                    format!("Invalid cancel params: {}", e),
                    None,
                )
            });
        }
    };

    if let Err(e) = check_protocol_version(params.protocol_version) {
        return response_id.map(|id| err(Some(id), e.code(), e.to_string(), None));
    }

    let maybe_handle = take_active_request(active_requests, &params.request_id).await;
    let cancelled = maybe_handle.is_some();
    if let Some(handle) = maybe_handle {
        handle.abort();
    }

    let id = response_id?;
    Some(match result_json(&RequestCancelResult { cancelled }) {
        Ok(result) => ok(Some(id), result),
        Err(e) => err(Some(id), e.code(), e.to_string(), None),
    })
}

/// Turn the query events on or off before the next line is read, so every
/// request written after this one runs under the new setting. A notification
/// gets no reply, not even for invalid parameters.
fn handle_query_events_request(state: &EngineState, request: RpcRequest) -> Option<RpcResponse> {
    let response_id = request.id;
    let params: QueryEventsParams = match serde_json::from_str(request.params.get()) {
        Ok(params) => params,
        Err(e) => {
            tracing::warn!(error = %e, "invalid engine.queryEvents params");
            return response_id
                .map(|id| err(Some(id), -32602, format!("Invalid params: {}", e), None));
        }
    };
    if let Err(e) = check_protocol_version(params.protocol_version) {
        return response_id.map(|id| err(Some(id), e.code(), e.to_string(), None));
    }

    state.set_query_events(params.enabled);

    let id = response_id?;
    Some(
        match result_json(&QueryEventsResult {
            enabled: params.enabled,
        }) {
            Ok(result) => ok(Some(id), result),
            Err(e) => err(Some(id), e.code(), e.to_string(), None),
        },
    )
}

/// Write one outgoing line.
async fn write_outgoing<W>(
    out: &mut W,
    outgoing: &Outgoing,
    scratch: &mut Vec<u8>,
) -> std::io::Result<()>
where
    W: tokio::io::AsyncWrite + Unpin,
{
    match outgoing {
        Outgoing::Response(response) => write_response(out, response, scratch).await,
        Outgoing::Notification(line) => out.write_all(line).await,
    }
}

/// Write one response, sending its result straight from the handler's buffer.
///
/// Only the envelope around the result goes through `scratch`; a large result
/// bypasses the buffered writer, so neither copies nor keeps it.
async fn write_response<W>(
    out: &mut W,
    response: &RpcResponse,
    scratch: &mut Vec<u8>,
) -> std::io::Result<()>
where
    W: tokio::io::AsyncWrite + Unpin,
{
    scratch.clear();
    let envelope = response.write_head(scratch).and_then(|()| {
        let tail_start = scratch.len();
        response.write_tail(scratch).map(|()| tail_start)
    });
    let tail_start = match envelope {
        Ok(tail_start) => tail_start,
        Err(e) => {
            tracing::error!(error = %e, "failed to serialize response");
            scratch.clear();
            let fallback = err(
                response.id.clone(),
                -32603,
                format!("Failed to serialize response: {}", e),
                None,
            );
            if fallback.write_line(scratch).is_err() {
                return Ok(());
            }
            return out.write_all(scratch).await;
        }
    };

    out.write_all(&scratch[..tail_start]).await?;
    if let Some(result) = &response.result {
        out.write_all(result.as_bytes()).await?;
    }
    out.write_all(&scratch[tail_start..]).await
}

/// Run the main request loop: read JSON-RPC requests from stdin, dispatch handlers, write responses to stdout
///
/// Returns once stdin reaches EOF and every in-flight response is written, or
/// with [`EngineError::Io`] when reading stdin fails.
pub async fn run_request_loop(mut state: EngineState) -> Result<(), EngineError> {
    let (tx, mut rx) = mpsc::channel::<Outgoing>(100);
    state.attach_query_events(tx.downgrade());
    let state = Arc::new(state);
    let reaper_task = spawn_transaction_reaper(Arc::clone(&state));
    let stdin = tokio_io::stdin();
    let mut reader = tokio_io::BufReader::new(stdin);
    let stdout = tokio_io::stdout();

    let active_requests: ActiveRequests = Arc::new(Mutex::new(HashMap::new()));

    let writer_task = tokio::spawn(async move {
        // Buffered writer amortizes syscalls; we flush after each drained batch
        // so chunked findMany partials still reach the client promptly.
        let mut stdout = tokio_io::BufWriter::with_capacity(64 * 1024, stdout);
        let mut batch: Vec<Outgoing> = Vec::with_capacity(32);
        let mut scratch: Vec<u8> = Vec::with_capacity(1024);

        loop {
            let received = rx.recv_many(&mut batch, 32).await;
            if received == 0 {
                break;
            }

            let mut write_failed = false;
            for outgoing in batch.drain(..) {
                if let Err(e) = write_outgoing(&mut stdout, &outgoing, &mut scratch).await {
                    tracing::error!(error = %e, "failed to write response");
                    write_failed = true;
                    break;
                }
            }

            if write_failed {
                break;
            }

            if let Err(e) = stdout.flush().await {
                tracing::error!(error = %e, "failed to flush stdout");
                break;
            }
        }
    });

    let concurrency = state.max_concurrent_requests();
    let permits = Arc::new(Semaphore::new(concurrency));
    let admission = Arc::new(Semaphore::new(
        concurrency
            .saturating_add(concurrency.max(64))
            .min(Semaphore::MAX_PERMITS),
    ));
    let mut line: Vec<u8> = Vec::new();
    let mut read_error = None;

    loop {
        let request = match read_request_line(&mut reader, &mut line, MAX_REQUEST_LINE_BYTES).await
        {
            Ok(RequestLine::Eof) => {
                tracing::info!("received EOF, shutting down");
                break;
            }
            Ok(RequestLine::TooLong) => {
                let message = format!(
                    "Invalid Request: line exceeds the {}-byte limit",
                    MAX_REQUEST_LINE_BYTES
                );
                tracing::warn!(
                    limit_bytes = MAX_REQUEST_LINE_BYTES,
                    "discarded oversized request line"
                );
                let _ = tx.send(err(None, -32600, message, None).into()).await;
                continue;
            }
            Ok(RequestLine::Read) => {
                let line_trimmed = line.trim_ascii();
                if line_trimmed.is_empty() {
                    continue;
                }

                match serde_json::from_slice::<RpcRequest>(line_trimmed) {
                    Ok(request) => request,
                    Err(e) => {
                        tracing::warn!(error = %e, "invalid JSON-RPC request");
                        let (code, message) = if e.is_data()
                            && serde_json::from_slice::<&serde_json::value::RawValue>(line_trimmed)
                                .is_ok()
                        {
                            (-32600, "Invalid Request")
                        } else {
                            (-32700, "Parse error")
                        };
                        let response = err(None, code, message.to_string(), None);
                        let _ = tx.send(response.into()).await;
                        continue;
                    }
                }
            }
            Err(e) => {
                read_error = Some(e);
                break;
            }
        };

        if request.jsonrpc != "2.0" {
            let response = err(
                request.id.clone(),
                -32600,
                "Invalid Request: jsonrpc must be '2.0'".to_string(),
                None,
            );
            let _ = tx.send(response.into()).await;
            continue;
        }

        if request.method == REQUEST_CANCEL {
            if let Some(response) = handle_cancel_request(request, &active_requests).await {
                let _ = tx.send(response.into()).await;
            }
            continue;
        }

        if request.method == ENGINE_QUERY_EVENTS {
            if let Some(response) = handle_query_events_request(&state, request) {
                let _ = tx.send(response.into()).await;
            }
            continue;
        }

        if let Some(request_id) = &request.id
            && is_in_flight(&active_requests, request_id).await
        {
            let response = err(
                request.id.clone(),
                -32600,
                "Invalid Request: id is already used by a request that has not completed"
                    .to_string(),
                None,
            );
            let _ = tx.send(response.into()).await;
            continue;
        }

        // These requests can release the database locks ordinary queries are
        // waiting for. They must be able to run even when every query slot is busy.
        let is_transaction_finish = matches!(
            request.method.as_str(),
            TRANSACTION_COMMIT | TRANSACTION_ROLLBACK
        );
        let admitted = if is_transaction_finish {
            None
        } else if let Ok(permit) = Arc::clone(&admission).try_acquire_owned() {
            Some(permit)
        } else {
            if request.id.is_some() {
                let response = err(
                    request.id,
                    -32000,
                    "Engine request queue is full".to_string(),
                    None,
                );
                let _ = tx.send(response.into()).await;
            }
            continue;
        };

        let state_ref = Arc::clone(&state);
        let permits = Arc::clone(&permits);
        let tx_clone = tx.clone();
        let active_requests_ref = Arc::clone(&active_requests);
        let tracked_request_id = request.id.clone();
        let cleanup_request_id = tracked_request_id.clone();
        let (start_tx, start_rx) = tokio::sync::oneshot::channel();

        let request_task = tokio::spawn(async move {
            let _admitted = admitted;
            if start_rx.await.is_err() {
                return;
            }
            let _permit = if is_transaction_finish {
                None
            } else {
                Some(
                    permits
                        .acquire_owned()
                        .await
                        .expect("request semaphore stays open"),
                )
            };

            let request_id = request.id.clone();
            let response = AssertUnwindSafe(handlers::handle_request(
                &state_ref,
                request,
                tx_clone.clone(),
            ))
            .catch_unwind()
            .await
            .unwrap_or_else(|panic_err| {
                let msg = if let Some(s) = panic_err.downcast_ref::<&str>() {
                    format!("Internal engine panic: {}", s)
                } else if let Some(s) = panic_err.downcast_ref::<String>() {
                    format!("Internal engine panic: {}", s)
                } else {
                    "Internal engine panic (unknown)".to_string()
                };
                tracing::error!(panic = %msg, "handler panicked");
                err(request_id.clone(), -32603, msg, None)
            });
            if request_id.is_some() {
                let _ = tx_clone.send(response.into()).await;
            }

            if let Some(request_id) = cleanup_request_id {
                active_requests_ref.lock().await.remove(&request_id);
            }
        });

        if let Some(request_id) = tracked_request_id {
            active_requests
                .lock()
                .await
                .insert(request_id, request_task);
        }

        let _ = start_tx.send(());
    }

    drop(tx);

    reaper_task.abort();
    let _ = reaper_task.await;
    let _ = writer_task.await;

    match read_error {
        Some(e) => Err(EngineError::Io(e)),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    use nautilus_core::Value;
    use nautilus_dialect::Sql;
    use nautilus_migrate::{DatabaseProvider, DdlGenerator};
    use nautilus_schema::validate_schema_source;
    use tempfile::TempDir;

    fn parse_ir(source: &str) -> nautilus_schema::ir::SchemaIr {
        validate_schema_source(source)
            .expect("validation failed")
            .ir
    }

    fn test_db_url() -> (String, TempDir) {
        let dir = tempfile::Builder::new()
            .prefix("transaction-timeout-transport-tests")
            .tempdir()
            .expect("failed to create sqlite test directory");

        let path = dir.path().join("test.db");
        fs::File::create(&path).expect("failed to create sqlite test file");
        let url = format!("sqlite:///{}", path.to_string_lossy().replace('\\', "/"));
        (url, dir)
    }

    async fn sqlite_state(schema_source: &str) -> (Arc<EngineState>, TempDir) {
        let schema = parse_ir(schema_source);
        let (database_url, temp_dir) = test_db_url();
        let state = Arc::new(
            EngineState::new(schema.clone(), database_url, None)
                .await
                .expect("failed to create engine state"),
        );

        let ddl = DdlGenerator::new(DatabaseProvider::Sqlite)
            .generate_create_tables(&schema)
            .expect("failed to build ddl");
        state
            .execute_ddl_sql(ddl)
            .await
            .expect("failed to apply ddl");

        (state, temp_dir)
    }

    fn schema_source() -> &'static str {
        r#"
datasource db {
  provider = "sqlite"
  url      = "sqlite::memory:"
}

model User {
  id   Int    @id @default(autoincrement())
  name String
}
"#
    }

    fn insert_user_sql(name: &str) -> Sql {
        Sql::new(
            r#"INSERT INTO "User" ("name") VALUES (?)"#.to_string(),
            vec![Value::String(name.to_string())],
        )
    }

    async fn count_users(state: &EngineState) -> usize {
        let sql = Sql::new(r#"SELECT "id" FROM "User""#.to_string(), vec![]);
        state
            .execute_query_on(&sql, "count users", None)
            .await
            .expect("count query should succeed")
            .len()
    }

    async fn read_capped(input: &[u8], max_bytes: usize) -> Vec<Result<Vec<u8>, ()>> {
        let mut reader = tokio_io::BufReader::new(input);
        let mut line = Vec::new();
        let mut read = Vec::new();

        loop {
            match read_request_line(&mut reader, &mut line, max_bytes)
                .await
                .expect("reading from a slice cannot fail")
            {
                RequestLine::Read => read.push(Ok(line.trim_ascii().to_vec())),
                RequestLine::TooLong => read.push(Err(())),
                RequestLine::Eof => break,
            }
        }

        read
    }

    #[tokio::test]
    async fn capped_reader_splits_lines_and_reports_eof() {
        let read = read_capped(b"{\"a\":1}\n{\"b\":2}\n", 1024).await;
        assert_eq!(
            read,
            vec![Ok(br#"{"a":1}"#.to_vec()), Ok(br#"{"b":2}"#.to_vec())]
        );
    }

    #[tokio::test]
    async fn capped_reader_yields_trailing_line_without_newline() {
        let read = read_capped(b"{\"a\":1}", 1024).await;
        assert_eq!(read, vec![Ok(br#"{"a":1}"#.to_vec())]);
    }

    #[tokio::test]
    async fn capped_reader_discards_oversized_line_and_resumes() {
        let oversized = "x".repeat(64);
        let input = format!("{oversized}\n{{\"b\":2}}\n");

        let read = read_capped(input.as_bytes(), 16).await;

        assert_eq!(read, vec![Err(()), Ok(br#"{"b":2}"#.to_vec())]);
    }

    #[tokio::test]
    async fn take_active_request_removes_and_returns_handle() {
        let active_requests: ActiveRequests = Arc::new(Mutex::new(HashMap::new()));
        let request_id = RpcId::String("stream-many".to_string());
        let handle = tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(30)).await;
        });

        active_requests
            .lock()
            .await
            .insert(request_id.clone(), handle);

        let handle = take_active_request(&active_requests, &request_id)
            .await
            .expect("request should be present");
        handle.abort();

        let join_err = handle.await.expect_err("aborted task should not complete");
        assert!(join_err.is_cancelled());
        assert!(
            active_requests.lock().await.is_empty(),
            "tracked request should be removed after take"
        );
    }

    #[tokio::test]
    async fn an_id_is_in_flight_until_its_request_is_taken() {
        let active_requests: ActiveRequests = Arc::new(Mutex::new(HashMap::new()));
        let request_id = RpcId::Number(7);
        assert!(!is_in_flight(&active_requests, &request_id).await);

        let handle = tokio::spawn(std::future::pending::<()>());
        active_requests
            .lock()
            .await
            .insert(request_id.clone(), handle);
        assert!(is_in_flight(&active_requests, &request_id).await);
        assert!(!is_in_flight(&active_requests, &RpcId::Number(8)).await);

        take_active_request(&active_requests, &request_id)
            .await
            .expect("request should be present")
            .abort();
        assert!(!is_in_flight(&active_requests, &request_id).await);
    }

    #[tokio::test]
    async fn spawned_reaper_expires_idle_transactions() {
        let (state, temp_dir) = sqlite_state(schema_source()).await;
        let tx_id = "background-reaper-timeout".to_string();

        state
            .begin_transaction(tx_id.clone(), Duration::from_millis(10), None)
            .await
            .expect("transaction should start");
        state
            .execute_affected_on(&insert_user_sql("Alice"), "insert user", Some(&tx_id))
            .await
            .expect("insert inside tx should succeed");

        let reaper =
            spawn_transaction_reaper_with_interval(Arc::clone(&state), Duration::from_millis(5));

        tokio::time::sleep(Duration::from_millis(40)).await;

        let err = state
            .commit_transaction(&tx_id)
            .await
            .expect_err("background reaper should expire the idle tx");
        assert!(matches!(
            err,
            nautilus_protocol::ProtocolError::TransactionTimeout(_)
        ));
        assert_eq!(count_users(&state).await, 0);

        reaper.abort();
        let _ = reaper.await;

        drop(state);
        drop(temp_dir);
    }
}
