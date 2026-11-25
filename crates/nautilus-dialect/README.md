# nautilus-dialect

SQL dialect renderers for the Nautilus ORM.

This crate translates query ASTs produced by `nautilus-core` into dialect-specific
SQL strings with bound parameters ready for execution via `nautilus-connector`.

## Supported dialects

| Dialect | Struct | Placeholders | Quoting | `RETURNING` |
|---------|--------|--------------|---------|-------------|
| PostgreSQL | `PostgresDialect` | `$1, $2, ...` | `"name"` | yes |
| MySQL | `MysqlDialect` | `?` | `` `name` `` | no (emulated) |
| SQLite | `SqliteDialect` | `?` | `"name"` | yes (3.35+) |

## Usage

```rust
use nautilus_dialect::{Dialect, PostgresDialect};
use nautilus_core::{Select, Value};

let select = Select::from_table("users")
    .filter(
        nautilus_core::Expr::column("email")
            .eq(nautilus_core::Expr::param(Value::String("alice@example.com".into())))
    )
    .build()?;

let sql = PostgresDialect.render_select(&select)?;
// sql.text   => SELECT * FROM "users" WHERE ("email" = $1)
// sql.params => [Value::String("alice@example.com")]
```

## Architecture

The [contributor guide](../../CONTRIBUTING.md#add-a-query-operation) follows a
query operation from its protocol contract through the core AST to rendering
and execution. Schema DDL belongs to migrate; identifier escaping is shared
through `nautilus_core::ident`. The [test map](../../TESTING.md) links SQL,
provider and generated-client checks.

The crate is organized as follows:

- **`lib.rs`** — Facade: the modules below and the public `Dialect`, `Sql`,
  `PostgresDialect`, `MysqlDialect` and `SqliteDialect`.

- **`dialect.rs`** — The `Dialect` trait and the `Sql` struct it returns, which
  says whether the statement may stay prepared.

- **`macros/`** — The shared rendering macros, grouped by what they render:
  `write.rs` for INSERT, UPDATE and DELETE with their assignment and ON
  CONFLICT clauses, `select.rs` for SELECT with its ORDER BY, and
  `expressions.rs` for the expression forms every dialect spells the same way.
  A macro is used where the code needs a dialect's own render context: bound
  parameters and the expression renderer.

- **`clauses.rs`** — The clause fragments that bind nothing and render no
  expression, as plain functions over the SQL buffer: column lists, `DISTINCT`,
  `GROUP BY`, `ORDER BY` directions, `RETURNING`, `LIMIT` and the `OFFSET`
  keyword (each dialect writes the offset itself) and the partition-window
  projection and bounds.

- **`ident.rs`** — Text written straight into a statement rather than bound:
  identifiers, column aliases, JSON path keys, string literals and integers.

- **`expr.rs`** — Operator spellings and the default parameter cast.

- **`render_estimate.rs`** — Conservative SQL/params capacity estimation used
  by the dialect renderers to preallocate `String` and `Vec<Value>` buffers.

- **`postgres.rs`** — PostgreSQL renderer. Handles `$N` placeholders,
  `DISTINCT ON`, `FILTER (WHERE ...)` on aggregates, and `@>` / `<@` / `&&`
  array operators.

- **`mysql.rs`** — MySQL renderer. Uses `?` placeholders and backtick quoting.
  Emits `LIMIT 18446744073709551615` when only `OFFSET` is requested (MySQL
  requires `LIMIT` before `OFFSET`). `RETURNING` is silently omitted.

- **`sqlite.rs`** — SQLite renderer. Uses `?` placeholders and ANSI double-quote
  quoting. Supports `RETURNING` (SQLite 3.35+) and native `FILTER (WHERE ...)`
  on aggregates.

## `LIMIT` and `OFFSET`

`LIMIT` is written into the text and `OFFSET` is bound, so the pages of a
listing share one statement: one plan in the engine's plan cache and one
prepared statement per connection, instead of one for every page.

- The limit stays a literal. PostgreSQL would plan a statement with a bound
  `LIMIT` on every execution (its generic plan assumes the limit keeps a tenth
  of the rows, so it always looks dearer than the custom one), and SQLite only
  uses a constant limit when it plans a query. Page sizes are few.
- PostgreSQL binds an offset up to 1,000 (`Dialect::binds_offset`). A prepared
  statement may switch to a generic plan after five executions, built as if the
  offset skipped a tenth of the rows, and keep it for every later offset: after
  a few deep pages, a first page that reads 20 index entries can become a scan
  and a sort of the whole table (0.05 ms to 63 ms on a million rows the planner
  does not expect to find in cache). Offsets up
  to 1,000 allow that only on results under about 10,000 rows. A deeper offset
  is written into the text and the statement has `Sql::persistent = false`, so
  it runs unnamed, planned for its own offset, without filling the statement
  cache.
- MySQL optimizes a prepared statement again on every execution and SQLite does
  not use the offset when it plans one, so both bind every offset.

`Sql::persistent` tells the connector whether it may keep a statement prepared;
everything but those deep PostgreSQL pages is `true`, and `Sql::new` builds one.

## `IN` lists

MySQL and SQLite render `IN (?, ?, …)` with one parameter per value. PostgreSQL
binds a list of ten values or more as one array, `"col" = ANY($1)` (`NOT IN`:
`"col" <> ALL($1)`), when every value has the same array element type: then
lists of every length share one statement, and a list may hold more values
than the 65,535 parameters of a statement. `Dialect::binds_list_as_array` says
whether a list of values binds that way; the engine loads an include's
children in one query when it does.

- A shorter list stays an `IN` list. PostgreSQL plans a prepared
  `= ANY($1)` generically as if the array held ten elements, so for a shorter
  array the plan for its own values always looks cheaper and the statement is
  planned again on every execution (about 0.03 ms each time), where an `IN`
  list of a fixed length moves to its generic plan after five executions.
- A list holding a `NULL` stays an `IN` list, and so does one whose values have
  no array element type: `Json`, `Bytes`, vectors, composites, or values of
  different variants (enum labels or extension values of two named types
  count as different). Enum labels and extension values bind as `text[]` with
  a cast to the array of their type, like any other array parameter.

## Array operators

PostgreSQL natively supports `@>` (contains), `<@` (contained by), and `&&`
(overlaps) array operators via `BinaryOp::ArrayContains`,
`BinaryOp::ArrayContainedBy`, and `BinaryOp::ArrayOverlaps`.

MySQL emulates contains / contained-by via `JSON_CONTAINS(target, candidate)`.
Overlaps against a bound array becomes one `JSON_CONTAINS` per element, each
bound as a one-element array, joined by `OR`: the workspace-wide `"mysql"`
provider also covers MySQL-family backends where `JSON_OVERLAPS` is missing
(MySQL before 8.0.17, MariaDB before 10.9). Against anything else it is still
refused. SQLite uses `json_each` + correlated `EXISTS` predicates so JSON
`null` elements are preserved instead of being lost to `IN` / `NOT IN` null
semantics. Arrays are bound as JSON strings by the connector layer, so no
special client-side handling is needed.

The list filters add two function markers. `LIST_LENGTH_FUNCTION` is
`COALESCE(cardinality(list), 0)` on PostgreSQL (`array_length(list, 1)` is
NULL for an empty array), `COALESCE(JSON_LENGTH(list), 0)` on MySQL and
`COALESCE(json_array_length(list), 0)` on SQLite. `LIST_APPEND_FUNCTION`, the
`SET` of a `push`, is `(list || $1)` on PostgreSQL,
`JSON_MERGE_PRESERVE(COALESCE(list, JSON_ARRAY()), ?)` on MySQL, and
`json_insert(COALESCE(list, '[]'), '$[#]', (? -> '$[0]'), …)` on SQLite, which
has no function that joins two arrays: each element is bound as a one-element
array, so the connector writes it as it writes a whole list, and `->` takes it
out as JSON (bound alone, `true` would be stored as `1`).
