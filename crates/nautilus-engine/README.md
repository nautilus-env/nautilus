# nautilus-engine

`nautilus-engine` is the JSON-RPC runtime used by generated multi-language clients.

It loads a validated schema, connects to a database, and serves requests on stdin/stdout.

## Supported RPC methods

| Category | Methods |
| --- | --- |
| Engine | `engine.handshake`, `engine.metrics`, `engine.queryEvents`, `request.cancel` |
| Reads | `query.findMany`, `query.findFirst`, `query.findUnique`, `query.findFirstOrThrow`, `query.findUniqueOrThrow`, `query.explain` |
| Writes | `query.create`, `query.createMany`, `query.update`, `query.updateMany`, `query.upsert`, `query.delete`, `query.deleteMany` |
| Aggregation | `query.count`, `query.groupBy`, `query.aggregate` |
| Raw SQL | `query.queryRaw`, `query.executeRaw` |
| Routines (PostgreSQL) | `query.callFunction`, `query.callProcedure`; a function as the `source` of a read |
| Transactions | `transaction.start`, `transaction.commit`, `transaction.rollback`, `transaction.batch` |
| Schema | `schema.validate` |

## Running it

Via the main CLI, which is how generated clients start it:

```bash
nautilus engine serve --migrate
```

Via the crate's own binary, which takes the same options but is not part of the
release downloads (`cargo install nautilus-orm-engine` still builds it):

```bash
cargo run -p nautilus-orm-engine -- --migrate
```

If `--schema` is omitted, the engine auto-detects the first `.nautilus` file
in the current directory.

### What `--migrate` does

`--migrate` is a convenience for development and tests, not a migration tool.
Before serving, it creates whatever the schema declares and the database does
not have yet: schemas, extensions, enum and composite types, tables and their
`@@index`es. It is safe to pass on every start: objects that already exist are
skipped, including MySQL indexes, which have no `CREATE INDEX IF NOT EXISTS`.

It never changes an existing object. A new column, a changed type, a dropped
field or a changed index definition under the same name are left as they are,
and the queries that rely on them fail at runtime. Use `nautilus migrate` (or
`nautilus db push` during development) for those.

## Embedding it from Rust

The generated Rust client runs the engine in-process through this surface:

- `EngineState::new`, `new_with_pool_options` and `new_with_engine_pool_options`
  connect to the database; `schema()`, `dialect()`, `client()`, `models()` and
  `provider()` read what the state was built from.
- Starting the engine (`EngineState::new*`, `run_engine*`,
  `transport::run_request_loop`) fails with an `EngineError`, an enum that says
  what went wrong: a missing or invalid schema, no usable datasource or URL, or
  the connector error behind a failed connection. A failure inside a request
  is a JSON-RPC error on that request instead, and the engine keeps serving.
- `handlers::handle_request`, `handle_request_inline` and
  `handle_request_embedded` answer a JSON-RPC request, with the result as the
  JSON text the engine would write (`ResultJson::as_bytes`); the
  `handlers::*_typed` functions take typed parameters and return rows without a
  JSON round trip. `handle_request` sends the partial chunks of a streamed
  `findMany` to a `Sender<transport::Outgoing>`, the lines the transport
  writes, notifications included.
- `observability::statement_span` and `observability::run_statement` give a
  statement the caller runs itself the span the engine gives its own; the Rust
  client's direct path uses them.
- `begin_transaction`, `commit_transaction` and `rollback_transaction` manage
  an interactive transaction; `register_external_transaction` and
  `unregister_external_transaction` lend the engine one the caller opened.

The remaining public modules stay public for compatibility, and `bench` exists
only for the criterion benchmarks.

## Runtime notes

- `transactionId` is supported on request types that can run inside an open transaction.
- MySQL isolation overrides apply only to the requested transaction. The engine
  uses the connector's shared transaction opener to set isolation before `BEGIN`
  and discard connections whose preparation fails or is cancelled. See the
  [connector integration tests](../nautilus-connector/README.md#integration-test-strategy)
  for the real MySQL isolation and connection reuse checks.
- `query.findMany` also supports protocol-level chunking via `chunkSize`; partial responses are emitted before the final response when the client opts in.
- `query.upsert` runs atomically. Its `where` must give a non-null equality for each column of one unique constraint (or the primary key), and `create` must supply the same values for those columns. MySQL locks the selected row before updating it and inserts normally when the selector has no match.
- `query.update`, `query.updateMany` and the update half of `query.upsert`
  accept **atomic operators** in place of a value: `{"views": {"increment": 1}}`
  renders as `SET "views" = ("views" + $1)`, so the database derives the new
  value from the row's current one and two concurrent updates both land.
  `decrement`, `multiply` and `divide` work the same way and take `Int`,
  `BigInt`, `SmallInt`, `Float`, `Float4` and `Decimal` columns. `set` writes its operand as given and
  is accepted on `create` too. An arithmetic operator is refused on `create`
  (there is no current value), on a primary-key column (the new key is unknown
  until the statement has run, and the read-back on a backend without
  `RETURNING` looks for the key captured before it), and on a field whose type
  cannot take arithmetic. A field that holds structured JSON — `Json`, `Bytes`,
  a composite, any list — is never read this way: there the object is the value.
  All four generated clients express them: JavaScript and Python pass the
  operator object, Java gains a setter per operator (`viewsIncrement(5)`), and
  Rust carries the operator in the update input's type.
- `query.create` and `query.update` accept **nested writes**: a relation field in
  `data` carries an object of operations instead of a column value. The side of
  the relation that holds the foreign key takes `create`, `connect` and
  `connectOrCreate`, plus `update`, `disconnect` and `delete` on an update; the
  side pointed at takes `create`, `createMany`, `connect` and `connectOrCreate`,
  plus `disconnect`, `set`, `update`, `updateMany`, `delete` and `deleteMany` on
  an update. Operation names are accepted in the wire spelling and in
  snake_case. Every operation is scoped to the parent row, so a `where` inside
  one can only narrow the rows reached through the relation. A request without a
  `transactionId` gets a transaction for the whole call; one with a
  `transactionId` runs on it and leaves the commit to its owner. On
  `query.update` the filter must match exactly one row. All four generated
  clients expose them: JavaScript and Python forward `data` unchanged, Rust and
  Java carry a typed nested-write input per relation.
- On a backend without `RETURNING` (MySQL), `returnData: true` reads the written
  rows back on the same connection: `LAST_INSERT_ID()` for a generated key, the
  supplied key otherwise, and the primary keys captured before the statement for
  an update or a delete. A `query.createMany` reads its rows back by the keys
  they write, or by the block of `AUTO_INCREMENT` values its insert took
  (consecutive from `LAST_INSERT_ID()`, `@@auto_increment_increment` apart)
  when none writes one; rows that mix the two, and any with `skipDuplicates`,
  are inserted and read back one at a time.
- `query.createMany` rows may write different fields; a field a row leaves out
  takes the column's default (`DEFAULT` inside the row on PostgreSQL and MySQL,
  a statement per run of consecutive rows that leave the same fields out on
  SQLite). `skipDuplicates` is `ON CONFLICT DO NOTHING` on PostgreSQL and
  SQLite and `INSERT IGNORE` on MySQL, where `SHOW WARNINGS` after each
  statement has to show a duplicate key for every row left out and nothing
  else, or the call is undone. A `createMany` of several statements runs in a
  transaction, or in a savepoint of the caller's.
- `request.cancel` aborts the engine-side task only; the statement keeps running on the database. Use `--statement-timeout-ms` to bound it server-side.
- The engine owns schema-aware field mapping, relation hydration for includes, mutation-side `@updatedAt`, transaction timeout handling, and aggregate/raw-query execution.

The engine maps protocol isolation levels to connector levels through the
exhaustive `connector_isolation_level` function in `state/transactions.rs`.
Adding a level requires updating that boundary, the protocol's wire contract,
and the connector's SQL handling. The connector stays independent of the
protocol; `tests/mysql_transaction_tests.rs` checks every protocol level against
the server's effective isolation.

## Diagnostics

Diagnostics are emitted on stderr through `tracing`; stdout is reserved for the
JSON-RPC stream.

| Variable | Effect |
| --- | --- |
| `NAUTILUS_LOG` | `tracing` filter directives, e.g. `nautilus_engine=debug`. Falls back to `RUST_LOG`; defaults to `nautilus_engine=info` |
| `NAUTILUS_SLOW_QUERY_MS` | Logs every statement running past this many milliseconds, with its SQL text and duration, on target `nautilus_engine::slow_query`. Unset or `0` disables it |

While `NAUTILUS_SLOW_QUERY_MS` is set, each request read from stdin runs in a
`request` span carrying its JSON-RPC `id` and `method`, so a slow-statement
record names the request that ran it:
`request{id=7 method=query.findMany}: nautilus_engine::slow_query: slow statement ...`.
Requests are answered concurrently and many of them share a statement text, so
the SQL alone does not say which one was slow. The span is not built while the
variable is unset, which keeps its cost, about half a microsecond per request,
off the default path.

Per-request transaction lifecycle events are logged at `debug`, so
`NAUTILUS_LOG=nautilus_engine=debug` traces transaction start, commit and
rollback.

### Query events

While a client has them on (`engine.queryEvents`), every statement a request
runs is written to stdout as an `engine.queryEvent` notification before the
request's reply. The transport applies the switch inline, before it reads the
next line, the way it answers `request.cancel`. The execution entry points in
`state/execution.rs` read the clock only while the events or the slow-statement
log need it; the request id comes from a task-local set by `handle_request`. An
engine embedded in-process has no transport, and reports nothing.

### Spans and OpenTelemetry

Every statement runs in a `db.query` span on target `nautilus::query` at
`info`, with `db.system.name`, `db.query.text`, `db.operation.name` (which
names the span) and `nautilus.operation`; a failed one carries
`otel.status_code = "error"`. The target is outside the default log filter, so
the engine does not build these spans unless something reads them: an
application that embeds the engine and admits the target, or the exporter.

With the `otel` feature (on in the `nautilus` CLI, off by default in this
crate), `observability::init` also installs an OTLP/HTTP protobuf exporter when
`OTEL_EXPORTER_OTLP_ENDPOINT` or `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` is set,
unless `OTEL_SDK_DISABLED=true` or `OTEL_TRACES_EXPORTER` names another
exporter. Each request then runs in a `request` span named after its method,
`otel.kind = server` and `rpc.*` attributes, continuing the trace of the
request's `traceContext`; statement spans are its children. A request answered
with an error has an error status and `rpc.jsonrpc.error_code`. The exporter's own
filter takes the `nautilus_engine` and `nautilus::query` targets at `info`,
whatever `NAUTILUS_LOG` says. Spans go out in batches through the workspace's
blocking reqwest client; `run_engine` exports the ones still buffered before it
returns. Endpoint, headers, timeout, sampler and resource attributes come from
the standard `OTEL_*` variables, and `service.name` defaults to
`nautilus-engine`.

## Main modules

Paths below are relative to `src/`.

| Module | Responsibility |
| --- | --- |
| `args.rs`, `pool_options.rs` | Standalone arguments and pool/runtime options |
| `handlers/mod.rs`, `handlers/request.rs`, `handlers/embedded.rs` | Wire dispatch, request/model resolution and Rust in-process adapters |
| `handlers/service.rs`, `handlers/transactions.rs` | Handshake, metrics, schema validation and transaction request handlers |
| `handlers/crud/read/` | Shared planning and ordering, relation counts, buffered reads, streaming, count and explain |
| `handlers/crud/write/` | Per-operation writes, shared input rules and same-connection read-back |
| `handlers/crud/nested/` | Operation parsing, relation binding and execution for owning, inverse and many-to-many relations |
| `handlers/crud/include.rs`, `handlers/crud/aggregation.rs`, `handlers/crud/raw.rs` | Relation hydration, aggregate/group queries and raw execution |
| `filter/` | JSON and typed argument adapters, shared checks, predicates, ordering and includes |
| `metadata/` | Cached field hints, logical/physical names and relation maps |
| `conversion/` | Request values, row normalization/serialization, include children kept with their rows, extensions and composite literals |
| `state/` | State construction, database clients, statement execution and transaction lifetime |
| `plan_cache.rs`, `metrics.rs`, `observability.rs` | Cached read plans, measurements, log and span setup, statement spans, query events and the OTLP exporter |
| `transport.rs` | Stdin/stdout concurrency, response and notification delivery, request cancellation and the query-event switch |

The [query-operation route](../../CONTRIBUTING.md#add-a-query-operation) connects
these owners to protocol types, SQL rendering and generated client APIs. Shared
scalar coercions live in the connector; the engine maps their errors to its
protocol contract. Metadata construction does not depend on request handlers.

Runtime equivalence with generated Rust clients is tested by codegen's
[`path_equivalence_tests`](../nautilus-codegen/tests/path_equivalence_tests.rs),
which reuses this crate's SQLite fixture. The
[coverage matrix](../nautilus-codegen/README.md#testing) identifies the adapters
and client modes compared for each contract.

## Dependencies in the workspace

- `nautilus-schema` for parsing and validated schema metadata
- `nautilus-core` for query AST types
- `nautilus-dialect` for SQL rendering
- `nautilus-connector` for execution
- `nautilus-migrate` for optional startup DDL application
- `nautilus-protocol` for wire-format types
