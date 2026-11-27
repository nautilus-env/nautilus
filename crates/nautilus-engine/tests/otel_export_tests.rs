//! The spans an `otel` engine exports: the binary runs against a collector
//! this test serves on a local port, which records each OTLP/HTTP request.
//! The engine flushes its spans when stdin closes, so each test reads them
//! after the engine exits.

#![cfg(feature = "otel")]

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nautilus_protocol::PROTOCOL_VERSION;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::any_value::Value as AnyValue;
use opentelemetry_proto::tonic::trace::v1::Span;
use opentelemetry_proto::tonic::trace::v1::span::SpanKind;
use opentelemetry_proto::tonic::trace::v1::status::StatusCode;
use prost::Message;
use serde_json::{Value, json};
use tempfile::TempDir;

const SCHEMA: &str = r#"
datasource db {
  provider = "sqlite"
  url      = "sqlite::memory:"
}

model User {
  id    Int    @id @default(autoincrement())
  email String @unique
}
"#;

const TRACE_ID: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
const PARENT_SPAN_ID: &str = "00f067aa0ba902b7";
const EXIT_TIMEOUT: Duration = Duration::from_secs(30);

/// The path and body of one request the collector received.
type Request = (String, Vec<u8>);

/// A collector on a local port: every request body sent to `/v1/traces`.
struct Collector {
    port: u16,
    bodies: Arc<Mutex<Vec<Request>>>,
}

impl Collector {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind the collector");
        let port = listener.local_addr().expect("collector address").port();
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&bodies);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let sink = Arc::clone(&sink);
                std::thread::spawn(move || serve(stream, &sink));
            }
        });
        Collector { port, bodies }
    }

    fn spans(&self) -> Vec<Span> {
        let bodies = self.bodies.lock().expect("collector bodies");
        bodies
            .iter()
            .flat_map(|(path, body)| {
                assert_eq!(path, "/v1/traces");
                let request =
                    ExportTraceServiceRequest::decode(body.as_slice()).expect("an OTLP request");
                request
                    .resource_spans
                    .into_iter()
                    .inspect(|resource| {
                        let resource = resource.resource.as_ref().expect("a resource");
                        assert_eq!(
                            attribute(&resource.attributes, "service.name"),
                            Some("nautilus-engine".to_string())
                        );
                    })
                    .flat_map(|resource| resource.scope_spans)
                    .flat_map(|scope| scope.spans)
            })
            .collect()
    }
}

/// Answer each HTTP request on `stream` with an empty 200, keeping its body.
fn serve(stream: TcpStream, sink: &Mutex<Vec<Request>>) {
    let mut reader = BufReader::new(stream.try_clone().expect("clone the stream"));
    let mut stream = stream;
    loop {
        let mut request_line = String::new();
        if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
            return;
        }
        let path = request_line
            .split_whitespace()
            .nth(1)
            .unwrap_or_default()
            .to_string();
        let mut length = 0;
        loop {
            let mut header = String::new();
            reader.read_line(&mut header).expect("a header line");
            let header = header.trim_end();
            if header.is_empty() {
                break;
            }
            if let Some((name, value)) = header.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse().expect("a content length");
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).expect("the request body");
        sink.lock().expect("collector bodies").push((path, body));
        stream
            .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: application/x-protobuf\r\ncontent-length: 0\r\n\r\n")
            .expect("answer the exporter");
    }
}

fn attribute(
    attributes: &[opentelemetry_proto::tonic::common::v1::KeyValue],
    key: &str,
) -> Option<String> {
    attributes
        .iter()
        .find(|attribute| attribute.key == key)
        .and_then(|attribute| attribute.value.as_ref()?.value.as_ref())
        .map(|value| match value {
            AnyValue::StringValue(text) => text.clone(),
            other => format!("{other:?}"),
        })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Start the engine on a fresh database with `env` set, send `requests` one
/// line each, close stdin and return the replies once it has exited.
fn run_engine(env: &[(&str, String)], requests: &[Value]) -> Vec<Value> {
    let dir = TempDir::new().expect("test directory");
    let schema = dir.path().join("schema.nautilus");
    std::fs::write(&schema, SCHEMA).expect("write the schema");
    let database = dir.path().join("test.db");
    std::fs::File::create(&database).expect("create the database");
    let url = format!(
        "sqlite:///{}",
        database.to_string_lossy().replace('\\', "/")
    );

    let mut command = Command::new(env!("CARGO_BIN_EXE_nautilus-engine"));
    command
        .arg("--schema")
        .arg(&schema)
        .args(["--database-url", &url, "--migrate"])
        .env_remove("DATABASE_URL")
        .env_remove("OTEL_SERVICE_NAME")
        .env_remove("OTEL_RESOURCE_ATTRIBUTES")
        .env_remove("OTEL_TRACES_EXPORTER")
        .env_remove("OTEL_EXPORTER_OTLP_PROTOCOL")
        .env_remove("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT")
        .env_remove("OTEL_SDK_DISABLED")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in env {
        command.env(key, value);
    }
    let mut child: Child = command.spawn().expect("start the engine");

    let mut stdin = child.stdin.take().expect("piped stdin");
    for request in requests {
        writeln!(stdin, "{request}").expect("write a request");
    }
    drop(stdin);

    let stdout = child.stdout.take().expect("piped stdout");
    let replies: Vec<Value> = BufReader::new(stdout)
        .lines()
        .map(|line| serde_json::from_str(&line.expect("a line")).expect("a JSON line"))
        .collect();
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .expect("piped stderr")
        .read_to_string(&mut stderr)
        .expect("read stderr");

    let deadline = Instant::now() + EXIT_TIMEOUT;
    let status = loop {
        if let Some(status) = child.try_wait().expect("poll the engine") {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "the engine did not exit; stderr:\n{stderr}"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(
        status.success(),
        "the engine exited with {status}; stderr:\n{stderr}"
    );
    replies
}

fn request(id: i64, method: &str, params: Value, trace: Option<Value>) -> Value {
    let mut request = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
    if let Some(trace) = trace {
        request["traceContext"] = trace;
    }
    request
}

#[test]
fn requests_and_their_statements_are_exported_under_the_callers_trace() {
    let collector = Collector::start();
    let traceparent = format!("00-{TRACE_ID}-{PARENT_SPAN_ID}-01");
    let replies = run_engine(
        &[(
            "OTEL_EXPORTER_OTLP_ENDPOINT",
            format!("http://127.0.0.1:{}", collector.port),
        )],
        &[
            request(
                1,
                "query.create",
                json!({ "protocolVersion": PROTOCOL_VERSION, "model": "User", "data": { "email": "a@b.c" } }),
                Some(json!({ "traceparent": traceparent, "tracestate": "vendor=1" })),
            ),
            request(
                2,
                "query.queryRaw",
                json!({ "protocolVersion": PROTOCOL_VERSION, "sql": "SELECT * FROM missing" }),
                None,
            ),
        ],
    );
    assert_eq!(replies.len(), 2, "{replies:?}");
    let reply = |id: i64| {
        replies
            .iter()
            .find(|reply| reply["id"] == id)
            .expect("a reply")
    };
    assert!(reply(1).get("result").is_some(), "{replies:?}");
    assert!(reply(2).get("error").is_some(), "{replies:?}");

    let spans = collector.spans();
    let by_name: HashMap<&str, Vec<&Span>> = spans.iter().fold(HashMap::new(), |mut map, span| {
        map.entry(span.name.as_str()).or_default().push(span);
        map
    });

    let create = by_name["query.create"][0];
    assert_eq!(hex(&create.trace_id), TRACE_ID);
    assert_eq!(hex(&create.parent_span_id), PARENT_SPAN_ID);
    assert_eq!(create.kind, SpanKind::Server as i32);
    assert_eq!(create.trace_state, "vendor=1");
    assert_eq!(
        attribute(&create.attributes, "rpc.system"),
        Some("jsonrpc".into())
    );
    assert_eq!(
        attribute(&create.attributes, "rpc.method"),
        Some("query.create".into())
    );

    let insert = by_name["INSERT"][0];
    assert_eq!(insert.trace_id, create.trace_id);
    assert_eq!(insert.parent_span_id, create.span_id);
    assert_eq!(insert.kind, SpanKind::Client as i32);
    assert_eq!(
        attribute(&insert.attributes, "db.system.name"),
        Some("sqlite".into())
    );
    assert_eq!(
        attribute(&insert.attributes, "db.operation.name"),
        Some("INSERT".into())
    );
    assert_eq!(
        attribute(&insert.attributes, "nautilus.operation"),
        Some("Insert".into())
    );
    let text = attribute(&insert.attributes, "db.query.text").expect("the statement text");
    assert!(text.starts_with("INSERT INTO \"User\""), "{text}");
    assert!(
        !text.contains("a@b.c"),
        "values never reach the span: {text}"
    );

    let raw = by_name["query.queryRaw"][0];
    assert_ne!(
        hex(&raw.trace_id),
        TRACE_ID,
        "a request without context starts a trace"
    );
    assert!(raw.parent_span_id.is_empty());
    let select = by_name["SELECT"]
        .iter()
        .find(|span| span.parent_span_id == raw.span_id)
        .expect("the raw statement's span");
    let status = select.status.as_ref().expect("a status");
    assert_eq!(status.code, StatusCode::Error as i32);
    assert!(status.message.contains("missing"), "{}", status.message);

    let request_status = raw.status.as_ref().expect("the request's status");
    assert_eq!(request_status.code, StatusCode::Error as i32);
    assert!(
        request_status.message.contains("missing"),
        "{}",
        request_status.message
    );
    assert_eq!(
        attribute(&raw.attributes, "rpc.jsonrpc.error_code"),
        Some("IntValue(3000)".to_string())
    );
    assert!(
        create
            .status
            .as_ref()
            .is_none_or(|status| status.code != StatusCode::Error as i32),
        "a request that succeeded is not marked failed"
    );
}

#[test]
fn nothing_is_exported_without_an_endpoint_or_when_the_sdk_is_off() {
    let collector = Collector::start();
    let count = request(
        1,
        "query.count",
        json!({ "protocolVersion": PROTOCOL_VERSION, "model": "User" }),
        None,
    );

    let replies = run_engine(&[], std::slice::from_ref(&count));
    assert_eq!(replies.len(), 1);

    let replies = run_engine(
        &[
            (
                "OTEL_EXPORTER_OTLP_ENDPOINT",
                format!("http://127.0.0.1:{}", collector.port),
            ),
            ("OTEL_SDK_DISABLED", "true".to_string()),
        ],
        &[count],
    );
    assert_eq!(replies.len(), 1);
    assert!(collector.spans().is_empty());
}
