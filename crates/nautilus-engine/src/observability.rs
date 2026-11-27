//! Structured diagnostics for the engine: the log subscriber, the
//! slow-statement threshold, the spans requests and statements run in and the
//! query events a client asks for. With the `otel` feature the spans are also
//! exported over OTLP.
//!
//! The engine is a subprocess of the client library, so stdout carries the
//! JSON-RPC stream and every diagnostic goes to stderr. The knobs are read
//! from the environment because the engine is spawned by generated clients
//! that pass no logging flags of their own.

use std::borrow::Cow;
use std::collections::HashMap;
use std::future::Future;
use std::io::IsTerminal;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use nautilus_core::{PlainValueRef, Value};
use nautilus_migrate::DatabaseProvider;
use nautilus_protocol::wire::write_notification;
use nautilus_protocol::{QUERY_EVENT, QueryEvent, RpcId};
use serde::{Serialize, Serializer};
use tracing::Instrument;
use tracing_subscriber::Layer;
use tracing_subscriber::filter::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// Environment variable holding `tracing` filter directives
/// (e.g. `nautilus_engine=debug`). Falls back to `RUST_LOG`.
pub const LOG_FILTER_ENV: &str = "NAUTILUS_LOG";

/// Environment variable holding the slow-statement threshold in milliseconds.
/// Unset — or `0` — disables slow-statement logging.
pub const SLOW_QUERY_ENV: &str = "NAUTILUS_SLOW_QUERY_MS";

/// Filter applied when neither [`LOG_FILTER_ENV`] nor `RUST_LOG` is set.
///
/// Scoped to this crate: `sqlx` emits a record per executed statement, which
/// at a bare `info` default would duplicate the whole query stream onto
/// stderr.
const DEFAULT_LOG_FILTER: &str = "nautilus_engine=info";

/// `tracing` target carrying slow-statement records, so operators can route
/// them separately (`NAUTILUS_LOG=nautilus_engine=warn`, or
/// `nautilus_engine::slow_query=warn` alone).
pub(crate) const SLOW_QUERY_TARGET: &str = "nautilus_engine::slow_query";

/// `tracing` target of the span each statement runs in.
///
/// It sits outside `nautilus_engine`, so the engine's default log filter does
/// not build these spans. An application running the engine in-process, as
/// the Rust client does, gets them from a subscriber that takes this target
/// at `info` (`RUST_LOG=nautilus::query=info`, or any filter that admits
/// every target at `info`).
pub const STATEMENT_TARGET: &str = "nautilus::query";

/// Whether [`init`] installed a span exporter, which needs a span for every
/// request.
static EXPORTS_TRACES: AtomicBool = AtomicBool::new(false);

tokio::task_local! {
    /// `id` of the request the current task answers, for its query events.
    static REQUEST_ID: Option<RpcId>;
}

/// The span export [`init`] started, if it started one.
#[must_use = "without `shutdown` the spans not exported yet are lost"]
pub struct Telemetry {
    #[cfg(feature = "otel")]
    provider: Option<opentelemetry_sdk::trace::SdkTracerProvider>,
}

impl Telemetry {
    /// Export the spans still buffered and stop the exporter.
    pub async fn shutdown(self) {
        #[cfg(feature = "otel")]
        if let Some(provider) = self.provider {
            EXPORTS_TRACES.store(false, Ordering::Relaxed);
            if let Ok(Err(error)) = tokio::task::spawn_blocking(move || provider.shutdown()).await {
                tracing::warn!(error = %error, "could not export the last spans");
            }
        }
    }
}

/// Install the process-wide log subscriber writing to stderr and, with the
/// `otel` feature and `OTEL_EXPORTER_OTLP_ENDPOINT` set, the span exporter.
///
/// Idempotent: a subscriber installed by an embedding application wins and
/// this call becomes a no-op, so the engine never steals logging from a host
/// process that links it as a library.
pub fn init() -> Telemetry {
    if tracing::dispatcher::has_been_set() {
        return Telemetry {
            #[cfg(feature = "otel")]
            provider: None,
        };
    }

    let log = tracing_subscriber::fmt::layer()
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .with_filter(resolve_filter(
            std::env::var(LOG_FILTER_ENV).ok().as_deref(),
            std::env::var("RUST_LOG").ok().as_deref(),
        ));

    #[cfg(feature = "otel")]
    {
        let (provider, problem) = match otel::export_setting(|name| std::env::var(name).ok()) {
            otel::ExportSetting::Off => (None, None),
            otel::ExportSetting::Unsupported(reason) => (None, Some(reason)),
            otel::ExportSetting::Export => match otel::tracer_provider() {
                Ok(provider) => (Some(provider), None),
                Err(reason) => (None, Some(reason)),
            },
        };
        let spans = provider.as_ref().map(otel::layer);
        let installed = tracing_subscriber::registry()
            .with(log)
            .with(spans)
            .try_init()
            .is_ok();
        if let Some(reason) = problem {
            tracing::warn!(reason = %reason, "spans are not exported");
        }
        let provider = provider.filter(|_| installed);
        EXPORTS_TRACES.store(provider.is_some(), Ordering::Relaxed);
        Telemetry { provider }
    }

    #[cfg(not(feature = "otel"))]
    {
        let _ = tracing_subscriber::registry().with(log).try_init();
        Telemetry {}
    }
}

/// Whether the engine exports spans, so every request gets one.
pub(crate) fn exports_traces() -> bool {
    EXPORTS_TRACES.load(Ordering::Relaxed)
}

/// Slow-statement threshold configured for this process, or `None` when
/// slow-statement logging is disabled.
pub fn slow_query_threshold() -> Option<Duration> {
    parse_slow_query_threshold(std::env::var(SLOW_QUERY_ENV).ok().as_deref())
}

/// Build the filter from the two supported variables, falling back to
/// [`DEFAULT_LOG_FILTER`] when both are absent or hold invalid directives.
fn resolve_filter(nautilus_log: Option<&str>, rust_log: Option<&str>) -> EnvFilter {
    nautilus_log
        .or(rust_log)
        .and_then(|directives| EnvFilter::try_new(directives).ok())
        .unwrap_or_else(|| EnvFilter::new(DEFAULT_LOG_FILTER))
}

/// Parse the millisecond threshold, treating an unparsable or zero value as
/// "disabled" rather than an error: a mistyped variable must not stop an
/// engine the client already spawned.
fn parse_slow_query_threshold(raw: Option<&str>) -> Option<Duration> {
    raw?.trim()
        .parse::<u64>()
        .ok()
        .filter(|ms| *ms > 0)
        .map(Duration::from_millis)
}

/// Emit the slow-statement record of a statement that ran for `elapsed`, if
/// that is past `threshold`.
pub(crate) fn report_slow_statement(
    threshold: Option<Duration>,
    elapsed: Duration,
    context: &str,
    sql: &str,
) {
    if threshold.is_none_or(|threshold| elapsed < threshold) {
        return;
    }
    tracing::warn!(
        target: SLOW_QUERY_TARGET,
        context,
        elapsed_ms = elapsed.as_millis() as u64,
        sql,
        "slow statement"
    );
}

/// The `db.system.name` of a backend, as the OpenTelemetry conventions spell
/// it.
pub(crate) fn db_system_name(provider: DatabaseProvider) -> &'static str {
    match provider {
        DatabaseProvider::Postgres => "postgresql",
        DatabaseProvider::Mysql => "mysql",
        DatabaseProvider::Sqlite => "sqlite",
    }
}

/// The span one statement runs in, a child of the current span.
///
/// Its fields follow the OpenTelemetry database conventions: `db.system.name`
/// (`postgresql`, `mysql` or `sqlite`, as
/// [`Executor::db_system_name`](nautilus_connector::Executor::db_system_name)
/// spells it), `db.query.text` (the statement with its placeholders, never
/// the bound values) and `db.operation.name` (the statement's first keyword,
/// which also names the span), plus `nautilus.operation`, what the engine was
/// doing (`Query`, `Insert`, ...). A disabled [`STATEMENT_TARGET`] makes it
/// [`tracing::Span::none`].
pub fn statement_span(system: &'static str, sql: &str, operation: &str) -> tracing::Span {
    let keyword = sql_keyword(sql);
    tracing::info_span!(
        target: STATEMENT_TARGET,
        "db.query",
        otel.name = keyword,
        otel.kind = "client",
        otel.status_code = tracing::field::Empty,
        otel.status_description = tracing::field::Empty,
        db.system.name = system,
        db.query.text = sql,
        db.operation.name = keyword,
        nautilus.operation = operation,
    )
}

/// Mark a span as failed with `error`: a [`statement_span`], or a request span.
pub fn record_span_error(span: &tracing::Span, error: &dyn std::fmt::Display) {
    span.record("otel.status_code", "error");
    span.record("otel.status_description", tracing::field::display(error));
}

/// Run a statement the caller sends itself in its [`statement_span`], marked
/// failed when it fails, so it is seen as the engine's own statements are.
/// The Rust client's direct path runs its statements through it.
pub async fn run_statement<T, E: std::fmt::Display>(
    system: &'static str,
    sql: &str,
    operation: &str,
    statement: impl Future<Output = Result<T, E>>,
) -> Result<T, E> {
    let span = statement_span(system, sql, operation);
    let outcome = statement.instrument(span.clone()).await;
    if let Err(error) = &outcome {
        record_span_error(&span, error);
    }
    outcome
}

/// The first word of a statement: `SELECT`, `INSERT`, `WITH`, ...
fn sql_keyword(sql: &str) -> &str {
    let sql = sql.trim_start_matches(|c: char| c.is_whitespace() || c == '(');
    let end = sql
        .find(|c: char| !c.is_ascii_alphabetic())
        .unwrap_or(sql.len());
    &sql[..end]
}

/// Make `span` continue the trace whose context the client sent with the
/// request, a carrier an OpenTelemetry propagator wrote (`traceparent`,
/// `tracestate`). Without the `otel` feature there is no trace to continue.
pub(crate) fn continue_trace(span: &tracing::Span, carrier: Option<&HashMap<String, String>>) {
    #[cfg(feature = "otel")]
    if let Some(carrier) = carrier {
        otel::continue_trace(span, carrier);
    }
    #[cfg(not(feature = "otel"))]
    let _ = (span, carrier);
}

/// Run `request` with `id` as the request its query events name.
pub(crate) async fn with_request_id<F: Future>(id: Option<RpcId>, request: F) -> F::Output {
    REQUEST_ID.scope(id, request).await
}

/// The `engine.queryEvent` notification line of one statement.
pub(crate) fn query_event_line(
    transaction_id: Option<&str>,
    operation: &str,
    sql: &str,
    params: &[Value],
    started_at: SystemTime,
    elapsed: Duration,
    success: bool,
) -> serde_json::Result<Vec<u8>> {
    let event = QueryEvent {
        request_id: REQUEST_ID.try_with(Clone::clone).ok().flatten(),
        transaction_id: transaction_id.map(Cow::Borrowed),
        operation: Cow::Borrowed(operation),
        sql: Cow::Borrowed(sql),
        params: PlainParams(params),
        started_at: Cow::Owned(rfc3339_utc(started_at)),
        duration_ms: elapsed.as_secs_f64() * 1000.0,
        success,
    };
    let mut line = Vec::with_capacity(sql.len() + 192);
    write_notification(&mut line, QUERY_EVENT, &event)?;
    Ok(line)
}

/// Bound values in the shape results use, serialized without copying them.
struct PlainParams<'a>(&'a [Value]);

impl Serialize for PlainParams<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.0.iter().map(PlainValueRef))
    }
}

/// `2026-11-26T10:00:00.123456Z`: an instant in UTC, to the microsecond.
fn rfc3339_utc(at: SystemTime) -> String {
    let at = time::OffsetDateTime::from(at);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:06}Z",
        at.year(),
        u8::from(at.month()),
        at.day(),
        at.hour(),
        at.minute(),
        at.second(),
        at.microsecond()
    )
}

#[cfg(feature = "otel")]
mod otel {
    //! The OTLP/HTTP span exporter, configured by the standard `OTEL_*`
    //! variables the exporter and the SDK read themselves (endpoint, headers,
    //! sampler, resource attributes).

    use std::collections::HashMap;
    use std::future::Future;
    use std::pin::Pin;
    use std::time::Duration;

    use opentelemetry::propagation::TextMapPropagator;
    use opentelemetry::trace::TracerProvider as _;
    use opentelemetry_http::{Bytes, HttpClient, HttpError, Request, Response};
    use opentelemetry_otlp::{SpanExporter, WithHttpConfig};
    use opentelemetry_sdk::Resource;
    use opentelemetry_sdk::propagation::TraceContextPropagator;
    use opentelemetry_sdk::trace::SdkTracerProvider;
    use tracing::Subscriber;
    use tracing_opentelemetry::OpenTelemetrySpanExt;
    use tracing_subscriber::Layer;
    use tracing_subscriber::filter::Targets;
    use tracing_subscriber::registry::LookupSpan;

    use super::STATEMENT_TARGET;

    const DEFAULT_SERVICE_NAME: &str = "nautilus-engine";
    const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

    /// What the environment asks of the exporter.
    #[derive(Debug, PartialEq, Eq)]
    pub(super) enum ExportSetting {
        Off,
        Export,
        Unsupported(String),
    }

    /// Spans are exported when an OTLP endpoint is set, unless
    /// `OTEL_SDK_DISABLED=true` or `OTEL_TRACES_EXPORTER` names something
    /// else. Only the `http/protobuf` protocol is built in.
    pub(super) fn export_setting(env: impl Fn(&str) -> Option<String>) -> ExportSetting {
        let var = |name: &str| {
            env(name)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        if var("OTEL_SDK_DISABLED").is_some_and(|v| v.eq_ignore_ascii_case("true")) {
            return ExportSetting::Off;
        }
        if var("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT")
            .or_else(|| var("OTEL_EXPORTER_OTLP_ENDPOINT"))
            .is_none()
        {
            return ExportSetting::Off;
        }
        match var("OTEL_TRACES_EXPORTER") {
            Some(exporter) if exporter.eq_ignore_ascii_case("none") => return ExportSetting::Off,
            Some(exporter) if !exporter.eq_ignore_ascii_case("otlp") => {
                return ExportSetting::Unsupported(format!(
                    "OTEL_TRACES_EXPORTER={exporter}: the engine exports over OTLP only"
                ));
            }
            _ => {}
        }
        match var("OTEL_EXPORTER_OTLP_TRACES_PROTOCOL")
            .or_else(|| var("OTEL_EXPORTER_OTLP_PROTOCOL"))
        {
            Some(protocol) if !protocol.eq_ignore_ascii_case("http/protobuf") => {
                ExportSetting::Unsupported(format!(
                    "OTLP protocol {protocol}: the engine sends http/protobuf only"
                ))
            }
            _ => ExportSetting::Export,
        }
    }

    /// Milliseconds from `OTEL_EXPORTER_OTLP_TRACES_TIMEOUT` or
    /// `OTEL_EXPORTER_OTLP_TIMEOUT`, ten seconds otherwise.
    pub(super) fn export_timeout(env: impl Fn(&str) -> Option<String>) -> Duration {
        [
            "OTEL_EXPORTER_OTLP_TRACES_TIMEOUT",
            "OTEL_EXPORTER_OTLP_TIMEOUT",
        ]
        .iter()
        .find_map(|name| env(name)?.trim().parse::<u64>().ok())
        .map_or(DEFAULT_TIMEOUT, Duration::from_millis)
    }

    /// The `service.name` to set, unless the environment names one.
    pub(super) fn default_service_name(
        env: impl Fn(&str) -> Option<String>,
    ) -> Option<&'static str> {
        let named = env("OTEL_SERVICE_NAME").is_some_and(|v| !v.trim().is_empty())
            || env("OTEL_RESOURCE_ATTRIBUTES").is_some_and(|attributes| {
                attributes
                    .split(',')
                    .any(|pair| pair.trim_start().starts_with("service.name="))
            });
        (!named).then_some(DEFAULT_SERVICE_NAME)
    }

    pub(super) fn tracer_provider() -> Result<SdkTracerProvider, String> {
        let env = |name: &str| std::env::var(name).ok();
        let client = BlockingClient::new(export_timeout(env))?;
        let exporter = SpanExporter::builder()
            .with_http()
            .with_http_client(client)
            .build()
            .map_err(|error| error.to_string())?;
        let mut resource = Resource::builder();
        if let Some(name) = default_service_name(env) {
            resource = resource.with_service_name(name);
        }
        Ok(SdkTracerProvider::builder()
            .with_batch_exporter(exporter)
            .with_resource(resource.build())
            .build())
    }

    /// The layer that turns the engine's request and statement spans into
    /// OpenTelemetry spans. Its own filter: the log filter does not decide
    /// what is exported.
    pub(super) fn layer<S>(provider: &SdkTracerProvider) -> impl Layer<S>
    where
        S: Subscriber + for<'span> LookupSpan<'span>,
    {
        tracing_opentelemetry::layer()
            .with_tracer(provider.tracer("nautilus-engine"))
            .with_filter(
                Targets::new()
                    .with_target("nautilus_engine", tracing::Level::INFO)
                    .with_target(STATEMENT_TARGET, tracing::Level::INFO),
            )
    }

    pub(super) fn continue_trace(span: &tracing::Span, carrier: &HashMap<String, String>) {
        let parent = TraceContextPropagator::new().extract(carrier);
        let _ = span.set_parent(parent);
    }

    /// The exporter's HTTP client: the workspace's blocking reqwest, which the
    /// exporter's own thread calls.
    #[derive(Debug)]
    struct BlockingClient(reqwest::blocking::Client);

    impl BlockingClient {
        /// Built on a thread of its own: building a blocking client inside the
        /// engine's runtime panics.
        fn new(timeout: Duration) -> Result<Self, String> {
            std::thread::spawn(move || {
                reqwest::blocking::Client::builder()
                    .timeout(timeout)
                    .build()
            })
            .join()
            .map_err(|_| "the OTLP HTTP client could not be built".to_string())?
            .map(Self)
            .map_err(|error| error.to_string())
        }

        fn send(&self, request: Request<Bytes>) -> Result<Response<Bytes>, HttpError> {
            let request = reqwest::blocking::Request::try_from(request)?;
            let response = self.0.execute(request)?;
            let status = response.status();
            let headers = response.headers().clone();
            let body = response.bytes()?;
            let mut reply = Response::builder().status(status).body(body)?;
            *reply.headers_mut() = headers;
            Ok(reply)
        }
    }

    impl HttpClient for BlockingClient {
        fn send_bytes<'client, 'call>(
            &'client self,
            request: Request<Bytes>,
        ) -> Pin<Box<dyn Future<Output = Result<Response<Bytes>, HttpError>> + Send + 'call>>
        where
            'client: 'call,
            Self: 'call,
        {
            Box::pin(std::future::ready(self.send(request)))
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::{Arc, Mutex};
    use tracing_subscriber::fmt::MakeWriter;

    /// Writer that keeps emitted log lines in memory for assertions.
    #[derive(Clone, Default)]
    pub(crate) struct CapturedLog(Arc<Mutex<Vec<u8>>>);

    impl CapturedLog {
        pub(crate) fn contents(&self) -> String {
            String::from_utf8(self.0.lock().expect("log buffer").clone()).expect("utf-8 log")
        }
    }

    impl Write for CapturedLog {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("log buffer").extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for CapturedLog {
        type Writer = Self;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    /// What is logged for a statement that ran for `elapsed`.
    fn log_of_statement(threshold: Option<Duration>, elapsed: Duration) -> String {
        let logs = CapturedLog::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(logs.clone())
            .with_ansi(false)
            .with_env_filter(EnvFilter::new(DEFAULT_LOG_FILTER))
            .finish();

        tracing::subscriber::with_default(subscriber, || {
            report_slow_statement(threshold, elapsed, "Query", "SELECT 1");
        });

        logs.contents()
    }

    #[test]
    fn slow_query_threshold_is_disabled_without_a_value() {
        assert_eq!(parse_slow_query_threshold(None), None);
    }

    #[test]
    fn slow_query_threshold_parses_milliseconds() {
        assert_eq!(
            parse_slow_query_threshold(Some("250")),
            Some(Duration::from_millis(250))
        );
        assert_eq!(
            parse_slow_query_threshold(Some(" 40 ")),
            Some(Duration::from_millis(40))
        );
    }

    #[test]
    fn slow_query_threshold_treats_zero_and_garbage_as_disabled() {
        assert_eq!(parse_slow_query_threshold(Some("0")), None);
        assert_eq!(parse_slow_query_threshold(Some("fast")), None);
        assert_eq!(parse_slow_query_threshold(Some("-5")), None);
        assert_eq!(parse_slow_query_threshold(Some("")), None);
    }

    #[test]
    fn filter_prefers_nautilus_log_over_rust_log() {
        let filter = resolve_filter(Some("nautilus_engine=debug"), Some("trace"));
        assert_eq!(filter.to_string(), "nautilus_engine=debug");
    }

    #[test]
    fn filter_falls_back_to_rust_log_then_to_the_default() {
        assert_eq!(
            resolve_filter(None, Some("nautilus_engine=trace")).to_string(),
            "nautilus_engine=trace"
        );
        assert_eq!(resolve_filter(None, None).to_string(), DEFAULT_LOG_FILTER);
    }

    #[test]
    fn slow_statements_are_logged_with_their_sql_and_duration() {
        let logged = log_of_statement(Some(Duration::from_millis(1)), Duration::from_millis(20));
        assert!(logged.contains("slow statement"), "{logged}");
        assert!(logged.contains(SLOW_QUERY_TARGET), "{logged}");
        assert!(logged.contains("SELECT 1"), "{logged}");
        assert!(logged.contains("context=\"Query\""), "{logged}");
        assert!(logged.contains("elapsed_ms=20"), "{logged}");
    }

    #[test]
    fn fast_statements_and_disabled_thresholds_log_nothing() {
        assert!(log_of_statement(Some(Duration::from_secs(60)), Duration::ZERO).is_empty());
        assert!(log_of_statement(None, Duration::from_millis(20)).is_empty());
    }

    #[test]
    fn filter_falls_back_when_directives_are_invalid() {
        assert_eq!(
            resolve_filter(Some("=?!not a directive"), None).to_string(),
            DEFAULT_LOG_FILTER
        );
    }

    #[test]
    fn the_keyword_of_a_statement_is_its_first_word() {
        assert_eq!(sql_keyword("SELECT \"id\" FROM \"User\""), "SELECT");
        assert_eq!(sql_keyword("  \n insert into t values (1)"), "insert");
        assert_eq!(sql_keyword("(SELECT 1) UNION (SELECT 2)"), "SELECT");
        assert_eq!(sql_keyword("WITH x AS (SELECT 1) SELECT * FROM x"), "WITH");
        assert_eq!(sql_keyword(""), "");
    }

    #[test]
    fn instants_are_written_in_utc_to_the_microsecond() {
        let at = SystemTime::UNIX_EPOCH + Duration::from_micros(1_795_000_000_123_456);
        assert_eq!(rfc3339_utc(at), "2026-11-18T11:06:40.123456Z");
        assert_eq!(
            rfc3339_utc(SystemTime::UNIX_EPOCH),
            "1970-01-01T00:00:00.000000Z"
        );
    }

    #[tokio::test]
    async fn a_query_event_names_its_request_and_writes_the_values_as_results_do() {
        let params = [
            Value::I64(7),
            Value::String("a\"b".to_string()),
            Value::Bytes(vec![1, 2, 3]),
            Value::Null,
        ];
        let line = with_request_id(Some(RpcId::Number(42)), async {
            query_event_line(
                Some("tx-1"),
                "Query",
                "SELECT 1 WHERE ? = ?",
                &params,
                SystemTime::UNIX_EPOCH,
                Duration::from_micros(1500),
                true,
            )
        })
        .await
        .unwrap();

        assert_eq!(line.last(), Some(&b'\n'));
        let value: serde_json::Value = serde_json::from_slice(&line).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "jsonrpc": "2.0",
                "method": "engine.queryEvent",
                "params": {
                    "requestId": 42,
                    "transactionId": "tx-1",
                    "operation": "Query",
                    "sql": "SELECT 1 WHERE ? = ?",
                    "params": [7, "a\"b", "AQID", null],
                    "startedAt": "1970-01-01T00:00:00.000000Z",
                    "durationMs": 1.5,
                    "success": true
                }
            })
        );

        let outside = query_event_line(
            None,
            "Count",
            "SELECT COUNT(*)",
            &[],
            SystemTime::UNIX_EPOCH,
            Duration::ZERO,
            false,
        )
        .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&outside).unwrap();
        assert_eq!(value["params"]["requestId"], serde_json::Value::Null);
        assert!(value["params"].get("transactionId").is_none());
        assert_eq!(value["params"]["success"], false);
    }

    #[test]
    fn statement_spans_carry_the_database_conventions() {
        let logs = CapturedLog::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(logs.clone())
            .with_ansi(false)
            .with_env_filter(EnvFilter::new("nautilus::query=info"))
            .with_span_events(tracing_subscriber::fmt::format::FmtSpan::CLOSE)
            .finish();

        tracing::subscriber::with_default(subscriber, || {
            let span = statement_span("sqlite", "DELETE FROM \"User\"", "Delete");
            record_span_error(&span, &"constraint failed");
            drop(span);
        });

        let logged = logs.contents();
        assert!(logged.contains("db.query"), "{logged}");
        assert!(logged.contains("db.system.name=\"sqlite\""), "{logged}");
        assert!(
            logged.contains("db.query.text=\"DELETE FROM \\\"User\\\"\""),
            "{logged}"
        );
        assert!(logged.contains("db.operation.name=\"DELETE\""), "{logged}");
        assert!(logged.contains("nautilus.operation=\"Delete\""), "{logged}");
        assert!(logged.contains("otel.status_code=\"error\""), "{logged}");
        assert!(
            logged.contains("otel.status_description=constraint failed"),
            "{logged}"
        );
    }

    #[test]
    fn the_default_log_filter_builds_no_statement_span() {
        let subscriber = tracing_subscriber::fmt()
            .with_writer(CapturedLog::default())
            .with_env_filter(EnvFilter::new(DEFAULT_LOG_FILTER))
            .finish();

        tracing::subscriber::with_default(subscriber, || {
            assert!(statement_span("sqlite", "SELECT 1", "Query").is_disabled());
        });
    }

    #[cfg(feature = "otel")]
    mod otel_settings {
        use super::super::otel::{
            ExportSetting, default_service_name, export_setting, export_timeout,
        };
        use std::time::Duration;

        fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
            move |name| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| value.to_string())
            }
        }

        #[test]
        fn spans_are_exported_only_to_an_otlp_endpoint() {
            assert_eq!(export_setting(env(&[])), ExportSetting::Off);
            assert_eq!(
                export_setting(env(&[("OTEL_EXPORTER_OTLP_ENDPOINT", " ")])),
                ExportSetting::Off
            );
            assert_eq!(
                export_setting(env(&[(
                    "OTEL_EXPORTER_OTLP_ENDPOINT",
                    "http://127.0.0.1:4318"
                )])),
                ExportSetting::Export
            );
            assert_eq!(
                export_setting(env(&[(
                    "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
                    "http://127.0.0.1:4318/v1/traces"
                )])),
                ExportSetting::Export
            );
        }

        #[test]
        fn the_sdk_switches_turn_the_export_off() {
            let endpoint = ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://127.0.0.1:4318");
            assert_eq!(
                export_setting(env(&[endpoint, ("OTEL_SDK_DISABLED", "TRUE")])),
                ExportSetting::Off
            );
            assert_eq!(
                export_setting(env(&[endpoint, ("OTEL_TRACES_EXPORTER", "none")])),
                ExportSetting::Off
            );
            assert_eq!(
                export_setting(env(&[endpoint, ("OTEL_TRACES_EXPORTER", "otlp")])),
                ExportSetting::Export
            );
            assert!(matches!(
                export_setting(env(&[endpoint, ("OTEL_TRACES_EXPORTER", "zipkin")])),
                ExportSetting::Unsupported(_)
            ));
        }

        #[test]
        fn only_http_protobuf_is_spoken() {
            let endpoint = ("OTEL_EXPORTER_OTLP_ENDPOINT", "http://127.0.0.1:4318");
            assert_eq!(
                export_setting(env(&[
                    endpoint,
                    ("OTEL_EXPORTER_OTLP_PROTOCOL", "http/protobuf")
                ])),
                ExportSetting::Export
            );
            assert!(matches!(
                export_setting(env(&[endpoint, ("OTEL_EXPORTER_OTLP_PROTOCOL", "grpc")])),
                ExportSetting::Unsupported(_)
            ));
            assert!(matches!(
                export_setting(env(&[
                    endpoint,
                    ("OTEL_EXPORTER_OTLP_PROTOCOL", "http/protobuf"),
                    ("OTEL_EXPORTER_OTLP_TRACES_PROTOCOL", "http/json"),
                ])),
                ExportSetting::Unsupported(_)
            ));
        }

        #[test]
        fn the_timeout_and_service_name_come_from_the_environment() {
            assert_eq!(export_timeout(env(&[])), Duration::from_secs(10));
            assert_eq!(
                export_timeout(env(&[
                    ("OTEL_EXPORTER_OTLP_TIMEOUT", "2500"),
                    ("OTEL_EXPORTER_OTLP_TRACES_TIMEOUT", "750"),
                ])),
                Duration::from_millis(750)
            );
            assert_eq!(default_service_name(env(&[])), Some("nautilus-engine"));
            assert_eq!(
                default_service_name(env(&[("OTEL_SERVICE_NAME", "checkout")])),
                None
            );
            assert_eq!(
                default_service_name(env(&[(
                    "OTEL_RESOURCE_ATTRIBUTES",
                    "deployment.environment=prod, service.name=checkout"
                )])),
                None
            );
        }
    }
}
