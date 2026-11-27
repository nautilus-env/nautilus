//! The exact line the engine writes on stdout when each RPC method succeeds.
//!
//! These tests drive the `nautilus-engine` binary over stdin and stdout and
//! compare the raw text of every reply, the JSON-RPC envelope included.
//! Parsing a reply back would hide changes a client sees: `serde_json` unwraps
//! on its own the `$serde_json::private::RawValue` object that another
//! serializer writes around a raw value, which is how `transaction.batch` once
//! sent every result wrapped. A change to how responses are built has to leave
//! these lines as they are, or change them here on purpose.
//!
//! Only values that differ from run to run are masked (`_`): transaction ids,
//! timings, pool sizes and the bytecode addresses of SQLite's query plan.
//!
//! Requests speak the current protocol version, whose rows are compact row
//! sets, except in the test for clients of version 1, which still get rows as
//! keyed objects.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use nautilus_protocol::{
    ENGINE_HANDSHAKE, ENGINE_METRICS, ENGINE_QUERY_EVENTS, EXECUTE_RAW, MIN_PROTOCOL_VERSION,
    PROTOCOL_VERSION, QUERY_AGGREGATE, QUERY_COUNT, QUERY_CREATE, QUERY_CREATE_MANY, QUERY_DELETE,
    QUERY_DELETE_MANY, QUERY_EXPLAIN, QUERY_FIND_FIRST, QUERY_FIND_FIRST_OR_THROW, QUERY_FIND_MANY,
    QUERY_FIND_UNIQUE, QUERY_FIND_UNIQUE_OR_THROW, QUERY_GROUP_BY, QUERY_RAW, QUERY_UPDATE,
    QUERY_UPDATE_MANY, QUERY_UPSERT, REQUEST_CANCEL, SCHEMA_VALIDATE, TRANSACTION_BATCH,
    TRANSACTION_COMMIT, TRANSACTION_ROLLBACK, TRANSACTION_START,
};
use serde_json::{Value, json};
use tempfile::TempDir;

const SCHEMA: &str = r#"
datasource db {
  provider = "sqlite"
  url      = "sqlite::memory:"
}

enum Role {
  ADMIN
  MEMBER
}

model Sample {
  id     Int            @id @default(autoincrement())
  label  String
  note   String?
  role   Role           @default(MEMBER)
  ratio  Float
  single Float4
  small  SmallInt
  amount Decimal(10, 2)
  big    BigInt
  flag   Boolean
  blob   Bytes?
  doc    Json?
  at     DateTime       @map("at_time")
  stamp  DateTimeTz
  day    Date
  clock  Time
  ref    Uuid
  tags   String[]       @store(json)

  @@map("samples")
}

model User {
  id    Int     @id @default(autoincrement())
  email String  @unique
  name  String?
  posts Post[]
}

model Post {
  id       Int    @id @default(autoincrement())
  title    String
  views    Int    @map("view_count")
  authorId Int    @map("author_id")
  author   User   @relation(fields: [authorId], references: [id])

  @@map("posts")
}
"#;

const REPLY_TIMEOUT: Duration = Duration::from_secs(30);

/// A running engine with a fresh SQLite database holding [`SCHEMA`].
struct Engine {
    child: Child,
    stdin: Option<ChildStdin>,
    replies: mpsc::Receiver<String>,
    stderr: Arc<Mutex<String>>,
    last_id: i64,
    protocol_version: u32,
    _dir: TempDir,
}

impl Engine {
    fn start(extra_args: &[&str]) -> Self {
        let dir = tempfile::Builder::new()
            .prefix("rpc-success-payload")
            .tempdir()
            .expect("failed to create the test directory");
        let schema = dir.path().join("schema.nautilus");
        std::fs::write(&schema, SCHEMA).expect("failed to write the schema");
        let database = dir.path().join("test.db");
        std::fs::File::create(&database).expect("failed to create the database file");
        let url = format!(
            "sqlite:///{}",
            database.to_string_lossy().replace('\\', "/")
        );

        let mut child = Command::new(env!("CARGO_BIN_EXE_nautilus-engine"))
            .arg("--schema")
            .arg(&schema)
            .args(["--database-url", &url, "--migrate"])
            .args(extra_args)
            .env_remove("DATABASE_URL")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("failed to start the engine binary");

        let stdout = child.stdout.take().expect("piped stdout");
        let (sender, replies) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if sender.send(line).is_err() {
                    break;
                }
            }
        });

        let stderr = Arc::new(Mutex::new(String::new()));
        let stderr_pipe = child.stderr.take().expect("piped stderr");
        let sink = Arc::clone(&stderr);
        std::thread::spawn(move || {
            for line in BufReader::new(stderr_pipe).lines() {
                let Ok(line) = line else { break };
                let mut text = sink.lock().expect("stderr buffer");
                text.push_str(&line);
                text.push('\n');
            }
        });

        let stdin = child.stdin.take();
        Engine {
            child,
            stdin,
            replies,
            stderr,
            last_id: 0,
            protocol_version: PROTOCOL_VERSION,
            _dir: dir,
        }
    }

    fn stderr(&self) -> String {
        self.stderr.lock().expect("stderr buffer").clone()
    }

    /// Write one request with the next id and, unless `params` names one, the
    /// engine's protocol version, without waiting for its reply.
    fn send(&mut self, method: &str, mut params: Value) -> i64 {
        self.last_id += 1;
        if params.get("protocolVersion").is_none() {
            params["protocolVersion"] = json!(self.protocol_version);
        }
        let request = json!({
            "jsonrpc": "2.0",
            "id": self.last_id,
            "method": method,
            "params": params,
        });
        let stdin = self.stdin.as_mut().expect("stdin is open");
        writeln!(stdin, "{request}")
            .and_then(|()| stdin.flush())
            .expect("failed to write the request");
        self.last_id
    }

    /// Write a notification: a request without an id, which gets no reply.
    fn notify(&mut self, method: &str, mut params: Value) {
        if params.get("protocolVersion").is_none() {
            params["protocolVersion"] = json!(self.protocol_version);
        }
        let request = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        let stdin = self.stdin.as_mut().expect("stdin is open");
        writeln!(stdin, "{request}")
            .and_then(|()| stdin.flush())
            .expect("failed to write the notification");
    }

    fn reply(&self) -> String {
        self.replies
            .recv_timeout(REPLY_TIMEOUT)
            .unwrap_or_else(|error| {
                panic!(
                    "no reply from the engine ({error}); stderr:\n{}",
                    self.stderr()
                )
            })
    }

    /// Send a request and compare its replies with `payloads`: every one but
    /// the last is a `partial` chunk.
    fn expect(&mut self, method: &str, params: Value, payloads: &[&str]) {
        let id = self.send(method, params);
        for (index, payload) in payloads.iter().enumerate() {
            let partial = if index + 1 < payloads.len() {
                r#","partial":true"#
            } else {
                ""
            };
            assert_eq!(
                self.reply(),
                format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{payload}{partial}}}"#),
                "reply {index} to {method}"
            );
        }
    }

    /// Like [`Engine::expect`] for a single reply whose `masked_keys` hold
    /// values that change from run to run; returns the unmasked result.
    fn expect_masked(
        &mut self,
        method: &str,
        params: Value,
        masked_keys: &[&str],
        payload: &str,
    ) -> Value {
        let id = self.send(method, params);
        let line = self.reply();
        assert_eq!(
            masked(&line, masked_keys),
            format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{payload}}}"#),
            "reply to {method}"
        );
        let mut reply: Value = serde_json::from_str(&line).expect("the reply is JSON");
        reply["result"].take()
    }

    /// Close stdin and check that the engine exits cleanly with nothing left
    /// to say.
    fn finish(mut self) {
        drop(self.stdin.take());
        let deadline = Instant::now() + REPLY_TIMEOUT;
        let status = loop {
            if let Some(status) = self.child.try_wait().expect("failed to poll the engine") {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "the engine did not exit after stdin closed; stderr:\n{}",
                self.stderr()
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        let unexpected: Vec<String> = self.replies.iter().collect();
        assert!(unexpected.is_empty(), "unexpected replies: {unexpected:#?}");
        assert!(
            status.success(),
            "the engine exited with {status}; stderr:\n{}",
            self.stderr()
        );
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

/// Replace with `_` the value of every `"key":` among `keys` inside the result
/// of a reply. Values are numbers or strings without escapes.
fn masked(line: &str, keys: &[&str]) -> String {
    let marker = r#""result":"#;
    let start = line.find(marker).expect("a success reply") + marker.len();
    let patterns: Vec<String> = keys.iter().map(|key| format!(r#""{key}":"#)).collect();
    let mut out = String::from(&line[..start]);
    let mut rest = &line[start..];
    'scan: while let Some(next) = rest.chars().next() {
        for pattern in &patterns {
            if let Some(value) = rest.strip_prefix(pattern.as_str()) {
                let end = match value.strip_prefix('"') {
                    Some(text) => text.find('"').expect("a closed string") + 2,
                    None => value
                        .find([',', '}', ']'])
                        .expect("a value inside an object"),
                };
                out.push_str(pattern);
                out.push('_');
                rest = &value[end..];
                continue 'scan;
            }
        }
        out.push(next);
        rest = &rest[next.len_utf8()..];
    }
    out
}

/// A query event line with its timing masked (`_`): the instant the statement
/// started and how long it took.
fn masked_event(line: &str) -> String {
    let mut out = line.to_string();
    for (key, closed_by) in [(r#""startedAt":""#, '"'), (r#""durationMs":"#, ',')] {
        let start = out.find(key).expect("a query event") + key.len();
        let end = start + out[start..].find(closed_by).expect("a closed value");
        let key_start = start - key.len();
        out.replace_range(
            key_start..end + usize::from(closed_by == '"'),
            &format!("{}_", key.trim_end_matches('"')),
        );
    }
    out
}

const USERS: &str = concat!(
    r#"{"count":2,"columns":["User__id","User__email","User__name"],"#,
    r#""rows":[[1,"alice@example.com","Alice"],[2,"bob@example.com",null]]}"#,
);

const USERS_KEYED: &str = concat!(
    r#"{"count":2,"data":["#,
    r#"{"User__id":1,"User__email":"alice@example.com","User__name":"Alice"},"#,
    r#"{"User__id":2,"User__email":"bob@example.com","User__name":null}]}"#,
);

const USER_COLUMNS: &str = r#"["User__id","User__email","User__name"]"#;
const POST_COLUMNS: &str = r#"["posts__id","posts__title","posts__view_count","posts__author_id"]"#;

/// The columns of a post with its author and the author's posts included.
const POST_AUTHOR_COLUMNS: &str = concat!(
    r#"["posts__id","posts__title","posts__view_count","posts__author_id","#,
    r#"{"name":"author_json","many":false,"columns":["id","email","name","#,
    r#"{"name":"posts_json","many":true,"columns":["id","title","views","authorId"]}]}]"#,
);

/// Two users and five posts: First (10 views) and Second (25) by Alice, Third
/// (5), Fourth (40) and Fifth (0) by Bob.
fn seed_users_and_posts(engine: &mut Engine) {
    let users = if engine.protocol_version == PROTOCOL_VERSION {
        USERS
    } else {
        USERS_KEYED
    };
    engine.expect(
        QUERY_CREATE_MANY,
        json!({
            "model": "User",
            "data": [
                { "email": "alice@example.com", "name": "Alice" },
                { "email": "bob@example.com", "name": null }
            ]
        }),
        &[users],
    );
    engine.expect(
        QUERY_CREATE_MANY,
        json!({
            "model": "Post",
            "data": [
                { "title": "First", "views": 10, "authorId": 1 },
                { "title": "Second", "views": 25, "authorId": 1 },
                { "title": "Third", "views": 5, "authorId": 2 },
                { "title": "Fourth", "views": 40, "authorId": 2 },
                { "title": "Fifth", "views": 0, "authorId": 2 }
            ],
            "returnData": false
        }),
        &[r#"{"count":5}"#],
    );
}

#[test]
fn engine_methods_answer_with_their_exact_payload() {
    let mut engine = Engine::start(&[]);

    engine.expect(
        ENGINE_HANDSHAKE,
        json!({ "clientName": "payload-tests", "clientVersion": "0.0.0" }),
        &[&format!(
            r#"{{"engineVersion":"{}","protocolVersion":{PROTOCOL_VERSION}}}"#,
            env!("CARGO_PKG_VERSION")
        )],
    );

    let timings = ["uptimeSeconds", "size", "idle", "totalMs", "maxMs"];
    engine.expect_masked(
        ENGINE_METRICS,
        json!({}),
        &timings,
        concat!(
            r#"{"uptimeSeconds":_,"planCache":{"capacity":1024,"#,
            r#""findUnique":{"entries":0,"hits":0,"misses":0,"evictions":0},"#,
            r#""findMany":{"entries":0,"hits":0,"misses":0,"evictions":0}},"#,
            r#""pool":{"size":_,"idle":_},"activeTransactions":0,"#,
            r#""methods":[{"method":"engine.handshake","calls":1,"errors":0,"totalMs":_,"maxMs":_}]}"#,
        ),
    );

    engine.expect(
        SCHEMA_VALIDATE,
        json!({ "schema": "model A {\n  id Int @id\n}\n" }),
        &[r#"{"valid":true}"#],
    );
    engine.expect(
        SCHEMA_VALIDATE,
        json!({ "schema": "model A {\n  id Nope @id\n}\n" }),
        &[concat!(
            r#"{"valid":false,"errors":["#,
            r#""Validation error: Unknown type 'Nope' for field 'id' in model 'A'"]}"#,
        )],
    );

    engine.expect_masked(
        ENGINE_METRICS,
        json!({ "reset": true }),
        &timings,
        concat!(
            r#"{"uptimeSeconds":_,"planCache":{"capacity":1024,"#,
            r#""findUnique":{"entries":0,"hits":0,"misses":0,"evictions":0},"#,
            r#""findMany":{"entries":0,"hits":0,"misses":0,"evictions":0}},"#,
            r#""pool":{"size":_,"idle":_},"activeTransactions":0,"methods":["#,
            r#"{"method":"engine.handshake","calls":1,"errors":0,"totalMs":_,"maxMs":_},"#,
            r#"{"method":"engine.metrics","calls":1,"errors":0,"totalMs":_,"maxMs":_},"#,
            r#"{"method":"schema.validate","calls":2,"errors":0,"totalMs":_,"maxMs":_}]}"#,
        ),
    );

    engine.finish();
}

const SAMPLE_COLUMNS: &str = concat!(
    r#"["samples__id","samples__label","samples__note","samples__role","samples__ratio","#,
    r#""samples__single","samples__small","samples__amount","samples__big","samples__flag","#,
    r#""samples__blob","samples__doc","samples__at_time","samples__stamp","samples__day","#,
    r#""samples__clock","samples__ref","samples__tags"]"#,
);

const FULL_SAMPLE: &str = concat!(
    r#"[1,"full","a \"quoted\" note\n","ADMIN",1.5,0.1,-7,"12.34",9007199254740993,true,"#,
    r#""AP8=",{"theme":"dark","n":[1,2.5,null]},"2026-01-02T03:04:05.006Z","#,
    r#""2026-01-02T01:04:05Z","2026-01-02","03:04:05.500","#,
    r#""550e8400-e29b-41d4-a716-446655440000",["a","b"]]"#,
);

const EMPTY_SAMPLE: &str = concat!(
    r#"[2,"empty",null,"MEMBER",-0.25,2.0,0,"0",0,false,null,null,"#,
    r#""2026-02-03T04:05:06Z","2026-02-03T04:05:06Z","2026-02-03","00:00:00","#,
    r#""00000000-0000-0000-0000-000000000001",[]]"#,
);

#[test]
fn rows_carry_every_scalar_in_its_wire_spelling() {
    let mut engine = Engine::start(&[]);

    engine.expect(
        QUERY_CREATE,
        json!({
            "model": "Sample",
            "data": {
                "label": "full",
                "note": "a \"quoted\" note\n",
                "role": "ADMIN",
                "ratio": 1.5,
                "single": 0.1,
                "small": -7,
                "amount": "12.34",
                "big": 9007199254740993_i64,
                "flag": true,
                "blob": "AP8=",
                "doc": { "theme": "dark", "n": [1, 2.5, null] },
                "at": "2026-01-02T03:04:05.006Z",
                "stamp": "2026-01-02T03:04:05+02:00",
                "day": "2026-01-02",
                "clock": "03:04:05.5",
                "ref": "550e8400-e29b-41d4-a716-446655440000",
                "tags": ["a", "b"]
            }
        }),
        &[&format!(
            r#"{{"count":1,"columns":{SAMPLE_COLUMNS},"rows":[{FULL_SAMPLE}]}}"#
        )],
    );
    engine.expect(
        QUERY_CREATE,
        json!({
            "model": "Sample",
            "data": {
                "label": "empty",
                "ratio": -0.25,
                "single": 2,
                "small": 0,
                "amount": "0",
                "big": 0,
                "flag": false,
                "at": "2026-02-03T04:05:06Z",
                "stamp": "2026-02-03T04:05:06Z",
                "day": "2026-02-03",
                "clock": "00:00",
                "ref": "00000000-0000-0000-0000-000000000001",
                "tags": []
            },
            "returnData": false
        }),
        &[r#"{"count":1}"#],
    );

    engine.expect(
        QUERY_FIND_MANY,
        json!({ "model": "Sample", "args": { "orderBy": [{ "id": "asc" }] } }),
        &[&format!(
            r#"{{"columns":{SAMPLE_COLUMNS},"rows":[{FULL_SAMPLE},{EMPTY_SAMPLE}]}}"#
        )],
    );

    engine.expect(
        QUERY_AGGREGATE,
        json!({
            "model": "Sample",
            "args": {
                "count": { "_all": true, "note": true },
                "min": { "ratio": true, "at": true },
                "max": { "amount": true, "single": true },
                "sum": { "big": true },
                "avg": { "small": true }
            }
        }),
        &[concat!(
            r#"{"columns":["_count","_avg","_sum","_min","_max"],"rows":[["#,
            r#"{"_all":2,"note":1},{"small":-3.5},{"big":9007199254740993},"#,
            r#"{"ratio":-0.25,"at":"2026-01-02T03:04:05.006Z"},{"amount":"12.34","single":2.0}]]}"#,
        )],
    );

    engine.finish();
}

#[test]
fn reads_answer_with_their_rows_counts_and_plans() {
    let mut engine = Engine::start(&[]);
    seed_users_and_posts(&mut engine);

    engine.expect(
        QUERY_FIND_MANY,
        json!({
            "model": "User",
            "args": {
                "orderBy": [{ "id": "asc" }],
                "include": { "posts": { "orderBy": [{ "id": "asc" }] } }
            }
        }),
        &[concat!(
            r#"{"columns":["User__id","User__email","User__name","#,
            r#"{"name":"posts_json","many":true,"columns":["id","title","views","authorId"]}],"#,
            r#""rows":["#,
            r#"[1,"alice@example.com","Alice",[[1,"First",10,1],[2,"Second",25,1]]],"#,
            r#"[2,"bob@example.com",null,[[3,"Third",5,2],[4,"Fourth",40,2],[5,"Fifth",0,2]]]]}"#,
        )],
    );

    engine.expect(
        QUERY_FIND_MANY,
        json!({
            "model": "Post",
            "args": { "orderBy": [{ "id": "asc" }], "select": { "id": true, "title": true } },
            "chunkSize": 2
        }),
        &[
            r#"{"columns":["posts__id","posts__title"],"rows":[[1,"First"],[2,"Second"]]}"#,
            r#"{"columns":["posts__id","posts__title"],"rows":[[3,"Third"],[4,"Fourth"]]}"#,
            r#"{"columns":["posts__id","posts__title"],"rows":[[5,"Fifth"]]}"#,
        ],
    );

    engine.expect(
        QUERY_FIND_MANY,
        json!({
            "model": "Post",
            "args": {
                "where": { "id": { "lte": 3 } },
                "orderBy": [{ "id": "asc" }],
                "include": {
                    "author": {
                        "include": { "posts": { "orderBy": [{ "id": "desc" }], "take": 1 } }
                    }
                }
            },
            "chunkSize": 2
        }),
        &[
            &format!(
                concat!(
                    r#"{{"columns":{POST_AUTHOR_COLUMNS},"rows":["#,
                    r#"[1,"First",10,1,[1,"alice@example.com","Alice",[[2,"Second",25,1]]]],"#,
                    r#"[2,"Second",25,1,[1,"alice@example.com","Alice",[[2,"Second",25,1]]]]]}}"#,
                ),
                POST_AUTHOR_COLUMNS = POST_AUTHOR_COLUMNS,
            ),
            &format!(
                concat!(
                    r#"{{"columns":{POST_AUTHOR_COLUMNS},"rows":["#,
                    r#"[3,"Third",5,2,[2,"bob@example.com",null,[[5,"Fifth",0,2]]]]]}}"#,
                ),
                POST_AUTHOR_COLUMNS = POST_AUTHOR_COLUMNS,
            ),
        ],
    );

    engine.expect(
        QUERY_FIND_FIRST,
        json!({
            "model": "Post",
            "args": { "where": { "views": { "gt": 5 } }, "orderBy": [{ "views": "desc" }] }
        }),
        &[&format!(
            r#"{{"columns":{POST_COLUMNS},"rows":[[4,"Fourth",40,2]]}}"#
        )],
    );
    engine.expect(
        QUERY_FIND_FIRST_OR_THROW,
        json!({ "model": "Post", "args": { "where": { "title": "Third" } } }),
        &[&format!(
            r#"{{"columns":{POST_COLUMNS},"rows":[[3,"Third",5,2]]}}"#
        )],
    );

    engine.expect(
        QUERY_FIND_UNIQUE,
        json!({ "model": "User", "filter": { "email": "bob@example.com" } }),
        &[&format!(
            r#"{{"columns":{USER_COLUMNS},"rows":[[2,"bob@example.com",null]]}}"#
        )],
    );
    engine.expect(
        QUERY_FIND_UNIQUE,
        json!({ "model": "User", "filter": { "email": "nobody@example.com" } }),
        &[r#"{"columns":[],"rows":[]}"#],
    );
    engine.expect(
        QUERY_FIND_UNIQUE_OR_THROW,
        json!({ "model": "Post", "filter": { "id": 2 } }),
        &[&format!(
            r#"{{"columns":{POST_COLUMNS},"rows":[[2,"Second",25,1]]}}"#
        )],
    );

    engine.expect(QUERY_COUNT, json!({ "model": "User" }), &[r#"{"count":2}"#]);
    engine.expect(
        QUERY_COUNT,
        json!({ "model": "Post", "args": { "where": { "authorId": 1 } } }),
        &[r#"{"count":2}"#],
    );

    engine.expect(
        QUERY_GROUP_BY,
        json!({
            "model": "Post",
            "args": {
                "by": ["authorId"],
                "count": { "_all": true },
                "sum": { "views": true },
                "avg": { "views": true },
                "orderBy": [{ "authorId": "asc" }]
            }
        }),
        &[concat!(
            r#"{"columns":["authorId","_count","_avg","_sum"],"rows":["#,
            r#"[1,{"_all":2},{"views":17.5},{"views":35}],"#,
            r#"[2,{"_all":3},{"views":15.0},{"views":45}]]}"#,
        )],
    );

    engine.expect_masked(
        QUERY_EXPLAIN,
        json!({ "model": "Post", "args": { "where": { "title": "Second" } } }),
        &["id", "parent", "notused"],
        concat!(
            r#"{"sql":"SELECT \"posts\".\"id\" AS \"posts__id\", "#,
            r#"\"posts\".\"title\" AS \"posts__title\", "#,
            r#"\"posts\".\"view_count\" AS \"posts__view_count\", "#,
            r#"\"posts\".\"author_id\" AS \"posts__author_id\" "#,
            r#"FROM \"posts\" WHERE (\"posts\".\"title\" = ?)","#,
            r#""params":["Second"],"#,
            r#""plan":[{"id":_,"parent":_,"notused":_,"detail":"SCAN posts"}]}"#,
        ),
    );

    engine.expect(
        QUERY_RAW,
        json!({ "sql": "SELECT 1 AS one, 'x' AS label, NULL AS missing, 2.5 AS half" }),
        &[r#"{"columns":["one","label","missing","half"],"rows":[[1,"x",null,2.5]]}"#],
    );
    engine.expect(
        QUERY_RAW,
        json!({
            "sql": "SELECT title, view_count FROM posts WHERE view_count > ? ORDER BY id",
            "params": [20]
        }),
        &[r#"{"columns":["title","view_count"],"rows":[["Second",25],["Fourth",40]]}"#],
    );
    engine.expect(
        QUERY_RAW,
        json!({
            "sql": ["SELECT title FROM posts WHERE view_count > ", " AND title <> ", " ORDER BY id"],
            "params": [20, "Fourth"]
        }),
        &[r#"{"columns":["title"],"rows":[["Second"]]}"#],
    );
    engine.expect(
        EXECUTE_RAW,
        json!({
            "sql": ["UPDATE posts SET view_count = view_count + 1 WHERE view_count > ", ""],
            "params": [20]
        }),
        &[r#"{"count":2}"#],
    );

    engine.finish();
}

#[test]
fn writes_answer_with_the_count_and_the_rows_they_touched() {
    let mut engine = Engine::start(&[]);
    seed_users_and_posts(&mut engine);

    engine.expect(
        QUERY_UPDATE,
        json!({
            "model": "Post",
            "filter": { "id": 1 },
            "data": { "title": "First (edited)", "views": { "increment": 1 } }
        }),
        &[&format!(
            r#"{{"count":1,"columns":{POST_COLUMNS},"rows":[[1,"First (edited)",11,1]]}}"#
        )],
    );
    engine.expect(
        QUERY_UPDATE,
        json!({ "model": "Post", "filter": { "id": 2 }, "data": { "views": 26 }, "returnData": false }),
        &[r#"{"count":1}"#],
    );
    engine.expect(
        QUERY_UPDATE_MANY,
        json!({
            "model": "Post",
            "filter": { "where": { "authorId": 2 } },
            "data": { "views": { "increment": 100 } }
        }),
        &[r#"{"count":3}"#],
    );

    let carol = json!({
        "model": "User",
        "filter": { "email": "carol@example.com" },
        "create": { "email": "carol@example.com" },
        "update": { "name": "Carol" }
    });
    engine.expect(
        QUERY_UPSERT,
        carol.clone(),
        &[&format!(
            r#"{{"count":1,"columns":{USER_COLUMNS},"rows":[[3,"carol@example.com",null]]}}"#
        )],
    );
    engine.expect(
        QUERY_UPSERT,
        carol,
        &[&format!(
            r#"{{"count":1,"columns":{USER_COLUMNS},"rows":[[3,"carol@example.com","Carol"]]}}"#
        )],
    );

    engine.expect(
        QUERY_CREATE_MANY,
        json!({
            "model": "User",
            "skipDuplicates": true,
            "data": [
                { "email": "alice@example.com" },
                { "email": "dave@example.com", "name": "Dave" },
                { "email": "eve@example.com" }
            ]
        }),
        &[&format!(
            r#"{{"count":2,"columns":{USER_COLUMNS},"rows":[[6,"dave@example.com","Dave"],[7,"eve@example.com",null]]}}"#
        )],
    );
    engine.expect(
        QUERY_CREATE_MANY,
        json!({
            "model": "User",
            "skipDuplicates": true,
            "returnData": false,
            "data": [{ "email": "bob@example.com" }, { "email": "frank@example.com" }]
        }),
        &[r#"{"count":1}"#],
    );

    engine.expect(
        QUERY_DELETE,
        json!({ "model": "Post", "filter": { "id": 5 } }),
        &[&format!(
            r#"{{"count":1,"columns":{POST_COLUMNS},"rows":[[5,"Fifth",100,2]]}}"#
        )],
    );
    engine.expect(
        QUERY_DELETE,
        json!({ "model": "Post", "filter": { "id": 4 }, "returnData": false }),
        &[r#"{"count":1}"#],
    );
    engine.expect(
        QUERY_DELETE_MANY,
        json!({ "model": "Post", "filter": { "where": { "authorId": 1 } } }),
        &[r#"{"count":2}"#],
    );
    engine.expect(
        QUERY_DELETE_MANY,
        json!({ "model": "Post", "filter": { "where": { "views": { "lt": 0 } } } }),
        &[r#"{"count":0}"#],
    );

    engine.finish();
}

#[test]
fn transactions_and_cancellation_answer_with_their_exact_payload() {
    let mut engine = Engine::start(&["--max-connections", "1"]);
    seed_users_and_posts(&mut engine);

    let started = engine.expect_masked(
        TRANSACTION_START,
        json!({ "timeoutMs": 10000 }),
        &["id"],
        r#"{"id":_}"#,
    );
    let transaction = started["id"]
        .as_str()
        .expect("a transaction id")
        .to_string();

    engine.expect(
        QUERY_CREATE,
        json!({
            "model": "Post",
            "data": { "title": "In a transaction", "views": 1, "authorId": 1 },
            "transactionId": transaction
        }),
        &[&format!(
            r#"{{"count":1,"columns":{POST_COLUMNS},"rows":[[6,"In a transaction",1,1]]}}"#
        )],
    );

    engine.expect(
        REQUEST_CANCEL,
        json!({ "requestId": 999 }),
        &[r#"{"cancelled":false}"#],
    );
    // The open transaction holds the only connection, so this count is still
    // waiting for one when the cancellation arrives.
    let waiting = engine.send(QUERY_COUNT, json!({ "model": "Post" }));
    engine.expect(
        REQUEST_CANCEL,
        json!({ "requestId": waiting }),
        &[r#"{"cancelled":true}"#],
    );

    engine.expect(TRANSACTION_COMMIT, json!({ "id": transaction }), &[r#"{}"#]);

    let started = engine.expect_masked(TRANSACTION_START, json!({}), &["id"], r#"{"id":_}"#);
    engine.expect(
        TRANSACTION_ROLLBACK,
        json!({ "id": started["id"] }),
        &[r#"{}"#],
    );

    engine.expect(
        TRANSACTION_BATCH,
        json!({
            "operations": [
                {
                    "method": QUERY_CREATE,
                    "params": {
                        "protocolVersion": PROTOCOL_VERSION,
                        "model": "Post",
                        "data": { "title": "Batched", "views": 7, "authorId": 2 }
                    }
                },
                {
                    "method": QUERY_COUNT,
                    "params": { "protocolVersion": PROTOCOL_VERSION, "model": "Post" }
                },
                {
                    "method": QUERY_FIND_MANY,
                    "params": {
                        "protocolVersion": PROTOCOL_VERSION,
                        "model": "Post",
                        "args": { "where": { "views": 7 }, "select": { "title": true } }
                    }
                }
            ]
        }),
        &[&format!(
            concat!(
                r#"{{"results":["#,
                r#"{{"count":1,"columns":{POST_COLUMNS},"rows":[[7,"Batched",7,2]]}},"#,
                r#"{{"count":7}},"#,
                r#"{{"columns":["posts__id","posts__title"],"rows":[[7,"Batched"]]}}]}}"#,
            ),
            POST_COLUMNS = POST_COLUMNS,
        )],
    );

    engine.finish();
}

/// A client generated by Nautilus 1.x speaks version 1: the handshake answers
/// with that version and every row comes back as an object keyed by column
/// name, include children too. The version is the request's own, so a
/// version 2 request in the same session gets a row set.
#[test]
fn version_1_requests_get_rows_as_keyed_objects() {
    let mut engine = Engine::start(&[]);
    engine.protocol_version = MIN_PROTOCOL_VERSION;

    engine.expect(
        ENGINE_HANDSHAKE,
        json!({ "clientName": "nautilus-py", "clientVersion": "1.4.2" }),
        &[&format!(
            r#"{{"engineVersion":"{}","protocolVersion":1}}"#,
            env!("CARGO_PKG_VERSION")
        )],
    );
    seed_users_and_posts(&mut engine);

    engine.expect(
        QUERY_FIND_MANY,
        json!({
            "model": "Post",
            "args": {
                "where": { "id": { "lte": 3 } },
                "orderBy": [{ "id": "asc" }],
                "include": {
                    "author": {
                        "include": { "posts": { "orderBy": [{ "id": "desc" }], "take": 1 } }
                    }
                }
            },
            "chunkSize": 2
        }),
        &[
            concat!(
                r#"{"data":["#,
                r#"{"posts__id":1,"posts__title":"First","posts__view_count":10,"posts__author_id":1,"#,
                r#""author_json":{"id":1,"email":"alice@example.com","name":"Alice","#,
                r#""posts_json":[{"id":2,"title":"Second","views":25,"authorId":1}]}},"#,
                r#"{"posts__id":2,"posts__title":"Second","posts__view_count":25,"posts__author_id":1,"#,
                r#""author_json":{"id":1,"email":"alice@example.com","name":"Alice","#,
                r#""posts_json":[{"id":2,"title":"Second","views":25,"authorId":1}]}}]}"#,
            ),
            concat!(
                r#"{"data":["#,
                r#"{"posts__id":3,"posts__title":"Third","posts__view_count":5,"posts__author_id":2,"#,
                r#""author_json":{"id":2,"email":"bob@example.com","name":null,"#,
                r#""posts_json":[{"id":5,"title":"Fifth","views":0,"authorId":2}]}}]}"#,
            ),
        ],
    );

    engine.expect(
        QUERY_FIND_MANY,
        json!({
            "model": "Post",
            "args": { "orderBy": [{ "id": "asc" }], "select": { "id": true, "title": true } },
            "chunkSize": 3
        }),
        &[
            concat!(
                r#"{"data":[{"posts__id":1,"posts__title":"First"},"#,
                r#"{"posts__id":2,"posts__title":"Second"},{"posts__id":3,"posts__title":"Third"}]}"#,
            ),
            r#"{"data":[{"posts__id":4,"posts__title":"Fourth"},{"posts__id":5,"posts__title":"Fifth"}]}"#,
        ],
    );

    engine.expect(
        QUERY_FIND_UNIQUE,
        json!({ "model": "User", "filter": { "email": "nobody@example.com" } }),
        &[r#"{"data":[]}"#],
    );
    engine.expect(
        QUERY_GROUP_BY,
        json!({
            "model": "Post",
            "args": { "by": ["authorId"], "count": { "_all": true }, "orderBy": [{ "authorId": "asc" }] }
        }),
        &[concat!(
            r#"{"data":[{"authorId":1,"_count":{"_all":2}},"#,
            r#"{"authorId":2,"_count":{"_all":3}}]}"#,
        )],
    );
    engine.expect(
        QUERY_UPDATE,
        json!({ "model": "Post", "filter": { "id": 1 }, "data": { "views": 11 } }),
        &[concat!(
            r#"{"count":1,"data":[{"posts__id":1,"posts__title":"First","#,
            r#""posts__view_count":11,"posts__author_id":1}]}"#,
        )],
    );
    engine.expect(
        TRANSACTION_BATCH,
        json!({
            "operations": [
                {
                    "method": QUERY_DELETE,
                    "params": {
                        "protocolVersion": MIN_PROTOCOL_VERSION,
                        "model": "Post",
                        "filter": { "id": 5 }
                    }
                },
                {
                    "method": QUERY_RAW,
                    "params": {
                        "protocolVersion": MIN_PROTOCOL_VERSION,
                        "sql": "SELECT COUNT(*) AS n FROM posts"
                    }
                }
            ]
        }),
        &[concat!(
            r#"{"results":["#,
            r#"{"count":1,"data":[{"posts__id":5,"posts__title":"Fifth","#,
            r#""posts__view_count":0,"posts__author_id":2}]},"#,
            r#"{"data":[{"n":4}]}]}"#,
        )],
    );

    engine.expect(
        QUERY_FIND_UNIQUE,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "User",
            "filter": { "email": "bob@example.com" }
        }),
        &[&format!(
            r#"{{"columns":{USER_COLUMNS},"rows":[[2,"bob@example.com",null]]}}"#
        )],
    );

    engine.finish();
}

/// While a client has the query events on, each statement a request runs comes
/// as an `engine.queryEvent` notification, before that request's reply. The
/// switch applies before the next line is read: sent as a notification it gets
/// no reply and is already in force for the request written right after it.
#[test]
fn query_events_come_before_the_reply_of_the_request_that_ran_them() {
    let mut engine = Engine::start(&[]);
    seed_users_and_posts(&mut engine);

    engine.notify(ENGINE_QUERY_EVENTS, json!({ "enabled": true }));
    let id = engine.send(
        QUERY_COUNT,
        json!({ "model": "Post", "args": { "where": { "views": { "gt": 5 } } } }),
    );
    assert_eq!(
        masked_event(&engine.reply()),
        format!(
            concat!(
                r#"{{"jsonrpc":"2.0","method":"engine.queryEvent","params":{{"#,
                r#""requestId":{id},"operation":"Count","#,
                r#""sql":"SELECT (COUNT(*)) AS \"count\" FROM \"posts\" WHERE (\"posts\".\"view_count\" > ?)","#,
                r#""params":[5],"startedAt":_,"durationMs":_,"success":true}}}}"#,
            ),
            id = id
        )
    );
    assert_eq!(
        engine.reply(),
        format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{"count":3}}}}"#)
    );

    let id = engine.send(QUERY_RAW, json!({ "sql": "SELECT * FROM missing" }));
    assert_eq!(
        masked_event(&engine.reply()),
        format!(
            concat!(
                r#"{{"jsonrpc":"2.0","method":"engine.queryEvent","params":{{"#,
                r#""requestId":{id},"operation":"queryRaw","sql":"SELECT * FROM missing","#,
                r#""params":[],"startedAt":_,"durationMs":_,"success":false}}}}"#,
            ),
            id = id
        )
    );
    assert!(engine.reply().contains(r#""error":"#));

    engine.expect(
        ENGINE_QUERY_EVENTS,
        json!({ "enabled": false }),
        &[r#"{"enabled":false}"#],
    );
    engine.expect(QUERY_COUNT, json!({ "model": "User" }), &[r#"{"count":2}"#]);

    let id = engine.send(ENGINE_QUERY_EVENTS, json!({ "enabled": "yes" }));
    let reply = engine.reply();
    assert!(
        reply.starts_with(&format!(
            r#"{{"jsonrpc":"2.0","id":{id},"error":{{"code":-32602,"message":"Invalid params: "#
        )),
        "{reply}"
    );
    engine.notify(ENGINE_QUERY_EVENTS, json!({ "enabled": true, "level": 1 }));
    engine.expect(QUERY_COUNT, json!({ "model": "User" }), &[r#"{"count":2}"#]);

    engine.finish();
}
