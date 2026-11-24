# `nautilus-connector`

## Purpose

Database executor layer for Nautilus ORM. Provides the runtime bridge between the SQL rendered by `nautilus-dialect` and real database connections, handling connection-pool management, parameter binding, buffered row streaming, and type conversion.

Supported backends: PostgreSQL, MySQL, SQLite (all via `sqlx`).

## Public API overview

| Type / Trait | Description |
|---|---|
| `Executor` trait | Core abstraction: takes a rendered `Sql` value and returns a `RowStream` |
| `execute_all(executor, sql)` | Convenience helper that collects all rows into a `Vec<Row>` |
| `Row` | Single database row with positional (`get_by_pos`) and named (`get`) access |
| `RowAccess<'row>` trait | Re-exported from `nautilus-core`; the generic access interface used by codegen |
| `RowStream<'conn>` | Type-erased async `Stream<Item = Result<Row>>` shared by all backends |
| `PgRowStream` / `MysqlRowStream` / `SqliteRowStream` | Per-backend type aliases for `RowStream` |
| `PgExecutor` / `MysqlExecutor` / `SqliteExecutor` | Concrete executors wrapping a `sqlx` connection pool |
| `Client<E>` | Combines a `Dialect` and an `Executor`; the entry point for application code |
| `Client::postgres` / `::mysql` / `::sqlite` | Convenience constructors creating both dialect and executor |
| `FromRow` trait | Decode a `Row` into a Rust type (tuple or struct) |
| `ConnectorError` / `ConnectorResult<T>` | Crate-level error type and result alias |

## Usage within the project

- **`nautilus-engine`** depends on this crate and uses `Client<E>` plus `execute_all` to run queries built by the engine.
- **`nautilus-codegen`** generates `FromRow` implementations for user-defined model structs based on the schema.

Typical flow:
```rust
let client = Client::postgres("postgres://…").await?;
let sql = client.dialect().render_select(&select)?;
let rows = execute_all(client.executor(), &sql).await?;
let users: Vec<User> = rows.iter().map(User::from_row).collect::<Result<_>>()?;
```

## Implementation owners

Paths below are relative to `src/`. The connector depends on core and dialect;
schema-aware field metadata and protocol errors belong to the engine.

| Responsibility | Owner |
| --- | --- |
| Executor contract, row access and stream type | `executor.rs`, `row.rs`, `row_stream.rs`, `from_row.rs` |
| Dialect/executor pairing and client transactions | `client.rs` |
| PostgreSQL binding and executor | `postgres/bind.rs`, `postgres/mod.rs` |
| PostgreSQL classification and decoding | `postgres/decode_plan.rs`, `decode.rs`, `arrays.rs`, `composite.rs`, `binary.rs`, `vector.rs`; streaming in `postgres/stream.rs` |
| MySQL and SQLite binding/decoding | `mysql.rs`, `mysql_stream.rs`, `sqlite.rs`, `sqlite_stream.rs` |
| Shared scalar coercions and row hints | `value_hint/scalar.rs`, `value_hint/mod.rs` |
| Transaction opening, handle lifetime and execution | `transaction/mod.rs`, `transaction/handle.rs`, `transaction/execute.rs` |
| MySQL isolation preparation and cancellation cleanup | `transaction/mysql.rs` |

For a new database type, follow the
[scalar route](../../CONTRIBUTING.md#add-a-scalar-type) through binding, decoding,
engine hints and client output. Preserve per-statement PostgreSQL classification
and shared column names when extending a codec. The [test map](../../TESTING.md)
links provider round-trips and the consumers of normalized values.

## Design notes

### Single `RowStream` type
All three backends share one `RowStream<'conn>` struct (`src/row_stream.rs`), a thin `Pin<Box<dyn Stream>>` newtype. The per-backend names (`PgRowStream`, `MysqlRowStream`, `SqliteRowStream`) are type aliases in `postgres/stream.rs`, `mysql_stream.rs` and `sqlite_stream.rs`. The lifetime parameter lets pool-backed executors borrow the rendered `Sql` instead of cloning it before wrapping the buffered rows in the uniform stream API.

### Value binding
`bind_value` in `postgres/bind.rs`, `mysql.rs` and `sqlite.rs` maps every `nautilus_core::Value` variant to the appropriate `sqlx` parameter type. Common notes:
- `DateTime` is bound natively on PostgreSQL and as ISO 8601 (`%Y-%m-%dT%H:%M:%S%.f`) on MySQL and SQLite, preserving sub-second precision. `DateTimeTz` is bound as an instant on PostgreSQL and as its UTC date and time elsewhere; `Date` and `Time` are bound natively on PostgreSQL and as their ISO text elsewhere.
- `F32` is bound as a 32-bit float, so it compares equal to the `real` or `FLOAT` value it was written as; `Interval` is bound as a PostgreSQL `interval`.
- PostgreSQL `inet` and `cidr` columns decode to the text the server prints (`postgres/inet.rs`); they are written as `Value::Extension` text with a `::inet` / `::cidr` cast.
- `Decimal` is bound as its canonical string representation; all three databases accept it for numeric columns.
- `Array` and `Array2D` are serialised to JSON via the shared `utils::value_to_json` helper. PostgreSQL's `Array` arm additionally handles homogeneous typed arrays natively (e.g., `Vec<i64>`), and now rejects typed arrays that contain `NULL` or mixed element variants instead of silently dropping them.

### Prepared statements
Every executor, pooled or in a transaction, runs a statement the way its
`Sql::persistent` says: kept prepared in SQLx's per-connection statement cache
(the default), or as an unnamed statement that leaves nothing behind. The
dialect decides; PostgreSQL renders a page deeper than 1,000 rows unnamed (see
the [dialect README](../nautilus-dialect/README.md#limit-and-offset)). Raw
queries take `execute_collect_unprepared`, which never prepares, so they work
behind PgBouncer's transaction pooling.

### FromRow macro
Tuple `FromRow` implementations for sizes 1–8 are generated by a single `impl_from_row!` macro that delegates to `SelectColumns::decode` (positional access). Custom struct impls are generated by `nautilus-codegen`.

### Error types
`ConnectorError` wraps the four failure modes (`Connection`, `Database`, `RowDecode`, `Core`). It implements `From<nautilus_core::Error>` for ergonomic use within the engine layer.

### MySQL transaction isolation
`Client::transaction` and the engine share `TransactionExecutor::begin_mysql`.
It applies a transaction's isolation override before `BEGIN` on the same pooled
connection. If preparation fails or is cancelled, that connection is discarded
so a pending override cannot reach another caller. Once open, transactions use
SQLx's commit/rollback handling and return the connection to the pool; the next
transaction uses the session's default isolation unless it requests an override.

### Integration test strategy
SQLite tests run without any external infrastructure and cover the full read/write/stream cycle.  
PostgreSQL and MySQL integration tests mirror the SQLite suite but are marked `#[ignore]` because they require `docker-compose up -d`. Run them explicitly with:
```sh
cargo test --locked -p nautilus-orm-connector --test integration_pg --test integration_mysql -- --ignored --test-threads=1
```

Isolation tests require a dedicated MySQL 8 instance with the default
`REPEATABLE READ` isolation and a privileged `MYSQL_URL` (the CI job uses root).
They enable transaction instrumentation in `performance_schema` and inspect the
active transaction's effective isolation, which `@@session.transaction_isolation`
does not expose for an override. Run the connector and engine cases with:

```sh
cargo test --locked -p nautilus-orm-connector --lib --test transaction_mysql -- --ignored --test-threads=1
cargo test --locked -p nautilus-orm-engine --test mysql_transaction_tests -- --ignored --test-threads=1
```
