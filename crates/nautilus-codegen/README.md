# nautilus-codegen

`nautilus-codegen` turns a validated `SchemaIr` into generated clients.

It is used both by the standalone `nautilus-codegen` binary and by the main `nautilus generate` command.

## Supported generator providers

| Provider | Output | Install behavior |
| --- | --- | --- |
| `nautilus-client-rs` | Rust crate (`nautilus-client`) with model files, delegates, runtime helpers | The crate is added to the members of the Cargo workspace that contains `output`, unless `--no-install` is given; a crate no workspace contains is left on its own (an error with `--install`). `--standalone` makes it a workspace root of its own instead. See [The Rust crate](#the-rust-crate) |
| `nautilus-client-py` | Python package with generated models and runtime files | Default workflow: import the generated `output` package directly. `install = true` copies the same generated files into Python `site-packages/nautilus`; it is a local install convenience, not a PyPI publish step |
| `nautilus-client-js` | JavaScript runtime plus TypeScript declaration files | Default workflow: import from the generated `output` directory. `install = true` copies the same generated files into the nearest `node_modules/nautilus`; it is a local install convenience, not an npm publish step |
| `nautilus-client-java` | Java Maven module with generated client, models, DSL, and runtime helpers | Default workflow: import the generated `output` Maven module from your build. Set `mode = "jar"` to also build a plain Java bundle under `output/dist/`. `install = true` is ignored for Java v1 |

The provider string in the schema selects which generator runs. The runtime
package/module name comes from the generated output location, or from the local
install target above when `install = true`.

## Finding the engine binary

The Python, JavaScript and Java clients start `nautilus engine serve` as a
subprocess. They look for the binary in this order and never download one:

1. in Java, `NautilusOptions.enginePath(...)`;
2. `NAUTILUS_ENGINE_PATH`;
3. `nautilus` on `PATH` — what `pip install nautilus-orm`,
   `npm install @y0gm4/nautilus-orm` and `cargo install nautilus-orm` provide;
4. only with `NAUTILUS_DEV_ENGINE=1`, a `target/{debug,release}` build in the
   schema's directory, its ancestors or the working directory.

A path given through 1 or 2 is started as `<path> engine serve`, so it has to
name the `nautilus` CLI, not the standalone `nautilus-engine` binary.

The startup handshake and the wait for each RPC response or stream chunk have
independent 30-second defaults. A timed-out RPC is cancelled.

| Client | Startup | RPC response or stream chunk | Wait indefinitely |
| --- | --- | --- | --- |
| Python | `connect_timeout` | `rpc_timeout` | `None` |
| JavaScript | `connectTimeoutMs` | `rpcTimeoutMs` | `null` |
| Java | `NautilusOptions.connectTimeoutMs(...)` | `NautilusOptions.rpcTimeoutMs(...)` | `0` |

After a subprocess exits unexpectedly, the next operation outside an existing
transaction starts a new engine, repeats the handshake and restores query
listeners. Operations interrupted by the exit fail. If a write lost its reply,
it may already have committed. Open transactions and streams belong to the
engine that started them. Set `auto_restart=False` in Python or
`autoRestart` to `false` in JavaScript or Java to disable recovery. After
explicit disconnection, Python and JavaScript require another `connect()`.
In Java, create a new client after closing it.

## Public entry points

| Symbol | Purpose |
| --- | --- |
| `resolve_schema_path` | Auto-detects the first `.nautilus` file in the current directory unless one is passed explicitly |
| `generate_command` | Read -> parse -> validate -> generate -> write |
| `validate_command` | Read -> parse -> validate without writing output |
| `GenerateOptions` | Controls install, verbosity, and Rust standalone generation |

## The output directory

A relative `output` is read from the directory of the schema file that declares
the generator block, not from the working directory; without an `output`, the
Rust crate goes to `generated` beside that file.

The generator owns the configured `output` path outright. Every generation
writes the complete tree into a staging directory beside it, adds a
`.nautilus-generated` marker file, and then swaps the two, so:

- a template that fails to render, or a write that fails part-way, leaves the
  previously generated client exactly as it was;
- files a previous generation produced but the current one does not are gone
  after the swap, and so is anything else placed in that directory by hand —
  keep hand-written code outside `output`;
- two generations running at once never share a staging directory, including
  the temporary one used when no `output` is configured and the package is only
  built to be installed.

An `output` path that is empty, names a filesystem root, or names an existing
file is refused rather than replaced. So is an existing directory that is not
empty and has no `.nautilus-generated` marker: it was not written by a
generation, and replacing it would delete files the generator does not own.
That includes a client generated before 2.0, whose directory has to be deleted
once.

## The Rust crate

The Rust client is always a complete crate: `Cargo.toml` plus `src/`. Its
manifest depends on `nautilus-orm-core`, `-connector`, `-dialect`, `-engine`,
`-protocol`, `-schema` and `nautilus-events-macros` from crates.io, at the
version of the generator that wrote it (for example `"2.0.0"`, which Cargo
reads as `^2.0.0`). Regenerate after upgrading the CLI so the two stay in step.

Where the crate goes:

| Mode | `[workspace]` in the generated manifest | Workspace `Cargo.toml` |
| --- | --- | --- |
| default | no | the output directory is added to `members` of the nearest workspace above it, as a relative path; with none, the crate stands alone (`--install` makes that an error) |
| `--no-install` | no | left untouched |
| `--standalone` | yes | left untouched; the crate builds on its own and cannot be a member of another workspace |

To build a generated client against a Nautilus checkout instead of crates.io,
add a `[patch.crates-io]` entry for each of those crates to the `Cargo.toml` at
the root of the build, pointing at `crates/<name>` in the checkout. The
repository's own tests do this (`tests/common/mod.rs`).

## Current target notes

- The generator target is chosen entirely from the schema's `generator` block.
- Python supports `interface = "sync"` and `interface = "async"`.
- `recursive_type_depth` is currently validated only for the Python target.
- JS generation writes both runtime files and `.d.ts` declarations so the generated package works in plain JS and TS projects.
- The Python, JavaScript and Java runtimes speak protocol version 2, whose results name their columns once and send each row as an array. JavaScript and Java key every row set back into rows by column name as the reply is read (`keyedRows` in `_internal/_protocol.js`, `JsonSupport.keyedRows`), so the generated decoders read rows as before. Python keeps the row sets and builds each model straight from its row by position, without Pydantic validation (see [Template layout](#template-layout)); it keys rows by column name (`result_rows` in `_internal/protocol.py`) only for raw queries, `select` projections, `group_by`, `aggregate` and `transaction_batch`. They need the engine of Nautilus 2.0 or later; an older one refuses the handshake.
- Java generation writes a Maven module rooted at the configured `output` path and requires Java-specific generator fields: `package`, `group_id`, and `artifact_id`. Java also supports `mode = "jar"`, which compiles the generated sources, writes `output/dist/{artifact_id}.jar` plus `output/dist/lib/*.jar` for plain `javac` / `java` workflows, and removes its temporary `.nautilus-build` directory before returning.
- The checked-in examples show the intended consumption pattern today: JS imports from `./generated/...`, Python imports from the generated output package on `sys.path`, Java imports from the generated Maven module or from the generated jar bundle, and `install = true` is optional.

## Choosing `findMany` vs streaming APIs

Generated clients expose both buffered and streaming read paths where the
runtime can benefit from it:

| Runtime | Buffered API | Streaming API | Recommended use |
| --- | --- | --- | --- |
| Rust async | `find_many` | `stream_many` | Use `find_many` for small/medium result sets you want as a final `Vec`; use `stream_many` for exports and long forward scans |
| Python async | `find_many` | `stream_many` | Same tradeoff as Rust; sync Python clients only expose `find_many` |
| JS / TS | `findMany` | `streamMany` | Prefer `streamMany` for `for await` pipelines and large result sets |
| Java sync + async | `findMany` | `streamMany` | Prefer `streamMany` when you want pull-based iteration; close early with `try`-with-resources |

As a rule of thumb, prefer the buffered APIs when you need the full collection
in memory anyway, especially for small pages, relation-heavy includes, or code
that naturally works on `Vec` / `List`. Prefer the streaming APIs when you want
to process rows incrementally, reduce client-side memory growth, or stop
consuming early once you have enough rows. Streaming keeps one pooled
connection occupied until iteration finishes, so it should be chosen
intentionally rather than used as the default for every `findMany`.

## Java bundle mode

Use `mode = "jar"` when you want `nautilus generate` to leave behind a bundle
that can be consumed without Maven or Gradle:

```prisma
generator client {
  provider    = "nautilus-client-java"
  output      = "db"
  package     = "com.example.db"
  group_id    = "com.example"
  artifact_id = "nautilus-client"
  mode        = "jar"
}
```

After generation you can compile and run plain Java code directly against the
bundle:

```powershell
javac --release 21 -cp "db\dist\nautilus-client.jar;db\dist\lib\*" Main.java
java -cp ".;db\dist\nautilus-client.jar;db\dist\lib\*" Main
```

## Template layout

The [contributor guide](../../CONTRIBUTING.md) follows new scalar types, query
operations and schema attributes from their semantic owner to these backends.
The generator itself depends on schema and protocol; runtime dependencies in
an emitted client manifest are separate.

Generation starts in `src/load.rs` with schema preparation. `src/client/`
assembles a `GeneratedPackage` in memory using the language backend and the
layout in `src/writer/`; `src/package.rs` owns relative paths and deterministic
file order. `src/publish.rs` stages and replaces the output tree. `src/install/`
coordinates publication and optional installation, `src/java/bundle.rs` owns
Java compilation/downloads, and `src/report.rs` presents the outcome.

| Area | Location |
| --- | --- |
| Rust templates | `templates/rust/` |
| Python templates | `templates/python/` |
| JS / TS templates | `templates/js/` |
| Java templates | `templates/java/` |
| In-memory output layout | `src/writer/` |
| Rust generator contexts | `src/generator/` |
| Python generator contexts | `src/python/generator/` |
| JS generator contexts | `src/js/generator/` |
| Java generator contexts | `src/java/generator/` |

Each generator's `mod.rs` assembles the output and preserves the existing public
entry points. Its private `templates.rs` registers embedded templates. Contexts
stay with the code that constructs them:

- Rust separates scalar fields and read hints (`fields`), cursor/unique/vector
  metadata (`keys`), composite ordering (`ordering`), and relation hydration and
  nested writes (`relations`).
- Python and JS separate field/input/filter contexts (`fields`), relation and
  include contexts (`relations`), language type expressions and enum/composite
  declarations (`types`), client imports (`client`), and embedded runtime files
  (`runtime`). JS produces runtime code and declarations from the same contexts.
- Java separates package settings (`config`), enum/model/composite records
  (`records`), partial records (`projections`), JSON decoding expressions
  (`readers`), query and input builders (`dsl`), model operations (`delegate`),
  client/Maven output (`client`), and runtime/event files (`runtime`).

To add a semantic field property, define it in `src/model_view.rs` and consume it
from the relevant language contexts. It owns shared facts about required create
values, generated defaults, numeric aggregates, arithmetic updates, relations
and vector fields. Extension availability and wire representation belong to
`src/extension_types.rs` and its `ExtensionRegistry`. Names, imports, type
expressions, defaults rendered as literals, and template syntax belong to each
backend.

Input exposure remains a backend decision: Rust permits overriding `now()`;
Python exposes all create fields with requiredness metadata; JS omits generated
create fields; Java also excludes `updatedAt` fields. These distinctions must be
preserved when sharing a new field classification. Update the relevant context
and template, then verify `snapshot_tests` and a compiled/runtime consumer from
`writer_tests`, `path_equivalence_tests`, or `stream_runtime_e2e_tests`.

Rust's `templates/rust/delegate.tera` assembles partials under `delegate/` for
nested and scalar input, aggregate types, filters, reads, projections, streaming,
and individual write operations. `model/` separates imports and row decoding;
`read/` separates ordering, builder configuration, and execution. A write names
its operation, event args and payload and hands its body to
`events::run_with_crud_events`, which owns the before/after/error sequence, the
state carried between phases, and a before handler that stops propagation.

Command-based Rust generation uses `src/generator/files.rs` to render these
partials into `src/<model>/` alongside a short `src/<model>.rs` facade. Model
types and columns, input, decoding, aggregate types, delegate operations, and
query builders have separate files. The facade uses `include!` so these items
still belong to the original Rust module: public paths and private access
between builders and delegates stay compatible. Views omit write files, and
sync clients omit the streaming delegate file. To add an operation, update its
partial, the `delegate.tera` assembly, and the file layout in `files.rs`.

The public `generate_model` / `generate_all_models` and `write_rust_code` APIs
retain their complete-model strings and existing layout. Both output forms use
the same template partials; neither writer parses generated Rust to split it.

Python's `templates/python/model_file.py.tera` assembles `model/`, `input/`, and
`delegate/` partials. Command-based generation uses
`src/python/generator/files.rs` and the `files/` templates to keep
`models/<model>.py` as the public facade and emit private sibling modules for
inputs, event types, wire conversion, reads, writes, and aggregates. The facade
still defines the Pydantic model and public delegate, explicitly re-exports
input/event types and compatibility helpers, and retains its existing
`__all__`. Private operation classes supply inherited methods; the write class
inherits reads because deleting one row first looks it up. Views only inherit
reads and aggregates. Model-independent codec rules — wire serialization,
filter and select preparation, include nodes, row reading — live in the
runtime's `_internal/codec.py`; a model keeps only its own maps and serializers
and binds them through `ModelInputCodec`.

Import order is deliberate: the facade defines the model before loading event
types, codecs, and delegates that reference it. Relation codecs continue to
import other public model modules lazily, and `models/__init__.py` rebuilds
Pydantic forward references once every model has loaded. Keep these contracts
when adding a relation or a new input type. `generate_python_model`,
`generate_all_python_models`, and `write_python_code` keep their source-only
behavior, sharing the same operation bodies with the modular output.

A Python model's codec has a reader, `_<model>_reader(columns)`, built once per row
set from its `columns`: it finds each scalar field by its `table__column` name
(a model's own rows) or its logical name (an include's child rows), and each
include column by `<relation>_json`, with the reader of the related model for
its children. The function it returns turns a row into a model with
`built_model`: the cells become the fields as they are, decoded only where
JSON cannot carry the type (the `_<table>_scalar_coercers`: enums, dates,
decimals, UUIDs, bytes, intervals, network addresses, extension types), and the
instance is set up the way Pydantic's `model_construct` would, without
validation. The engine already sends every value with its declared type;
`model_construct` itself is not used because it walks every field in Python
and costs more than validating. The dict a reader builds holds every field in
declaration order, defaults included, so a new kind of field needs its default
in `decode.py.tera` as well as in `record.py.tera`. `_<model>_models(result)` and `_<model>_first(result)`
are what the delegates call; the runtime merges the chunks of a reply into one
row set (`merge_row_sets`). Replies are parsed with `orjson` when it is
installed, otherwise with `json` (`parse_message`).

Java's `templates/java/delegate.java.tera` and `dsl.java.tera` are assemblies of
partials. `delegate/` splits the class into its constructor, the async and sync
public surfaces, streaming, and the read, write and aggregate implementations
behind them; `dsl/` splits the nested builders into filters, selection, vector
search, nested writes, create/update input, operation arguments, and aggregates,
with `serializable_tail.java.tera` carrying the accessor every node-backed
builder ends with.

A Java class cannot be split across files, so the generated delegate stays one
class and gets shorter instead: `internal/AbstractDelegate` owns the request
envelope, the raw-statement envelope, the select guards, the stream chunk size,
projection decoding, and the three shapes a write follows around its CRUD events
— one record, many records, a count. Each shape takes the operation name, the
wire method, the event arguments, the request, and a decoder, so a delegate
declares what it writes instead of repeating the event plumbing six times.
`JsonSupport.entries` and `JsonSupport.batchEntries` do the same for the arrays
a nested write appends to. Adding an operation means updating its partial, the
`delegate.java.tera` assembly, and the base class when the new step is one every
model spells the same way.

JavaScript's `model.js.tera` and `model.d.ts.tera` assemble partials under
`templates/js/model/`. Runtime row/input codecs and delegate operations have
separate owners; declarations separate model/input types, events, and query
arguments/delegates. Both outputs consume the same field and relation contexts.
Only JavaScript and declarations are rendered: the unused parallel TypeScript
templates have been removed.

The static runtime in `templates/js/runtime/` has one TypeScript source per
module. Its JavaScript and declaration artifacts are generated during
development with the pinned compiler in [tools/js-runtime](../../tools/js-runtime/README.md)
and checked for drift in CI. Change runtime logic and signatures in the `.ts`
source, regenerate, and review both artifacts. Cargo embeds the results, so
building and using the Rust generator needs no Node toolchain. Output paths,
ES module imports, protocol substitution and the public client APIs remain the
same.

## Testing

```bash
cargo test -p nautilus-orm-codegen
```

`snapshot_tests` compares representative Rust, Python, Java and JS output
(including JS declarations) with the checked-in files in `tests/snapshots/` on
every run. Line endings are normalized to LF, file selection uses logical names,
and fixtures use fixed paths. The suite also checks individual API contracts;
`writer_tests` compiles a generated Rust client and an events macro consumer,
and `rust_workspace_tests` builds a generated crate as a member of a user
workspace; they build against this checkout through `tests/common/mod.rs`.

The `snapshot_tests` target loads feature modules from `tests/snapshot/`:
models, clients, inputs, queries, relations, writes, streaming, runtime options,
events, filters, extensions, vector search and imports. Cases for different
languages share a feature module. Run one group with, for example:

```bash
cargo test --locked -p nautilus-orm-codegen --test snapshot_tests snapshot::relations::
```

Test function names are unchanged; fully qualified names now start with
`snapshot::<feature>::`. Explicit snapshot names keep the existing baseline
filenames independent of the module layout. The snapshot macro scopes its
settings to each assertion, preserving parallel execution. Reusable schemas
live in `tests/fixtures/schemas/`; Rust and Java nested-write cases share
`nested_writes.nautilus`, with Java's generator configuration added by its test.
The [workspace test map](../../TESTING.md) locates related schema, SQL and engine
cases and explains which runtime consumers to run alongside source assertions.

`path_equivalence_tests` generates an async Rust client, compiles its consumer,
and runs it against isolated SQLite databases using the engine's existing
`tests/common` fixture. It compares RPC, embedded dispatch, typed handlers and
generated client calls on the same schema. Run it without external toolchains:

```bash
cargo test --locked -p nautilus-orm-codegen --test path_equivalence_tests
```

The schema and consumer cases live in `tests/fixtures/path_equivalence/`.
The consumer uses command-based generation, exercising publication and the
included model files. The source-only writer remains covered by its compiled
consumer. A small layout snapshot protects the Rust facade and emitted paths;
the existing complete-model snapshots protect the shared partial contents.
The generated consumer inherits the workspace lockfile and builds offline;
its build cache lives in `target/path-equivalence/`.

| Contract | Runtime coverage |
| --- | --- |
| Mapped names, null, enum, decimal, datetime and JSON | RPC, embedded, typed and Rust Auto/Always/Never reads |
| Upsert insert/update, `returnData`, affected counts | Engine adapters and generated Rust client modes |
| Includes with ordering and pagination | Engine adapters, Rust Auto/Always; Never rejects includes |
| Error code, message and details | RPC, embedded and typed mutation adapters |
| Before/after events, priorities and stopped writes | Rust modes plus Python/JS/Java runtime E2E |
| Transaction rollback and reads on the transaction | Rust Auto/Always/Never |
| Streaming early break, follow-up read and cleanup | Python/JS/Java runtime E2E |

`Auto` remains the default. `Never` rejects count and include operations;
event hooks belong to generated clients and are tested at that boundary.
Typed and embedded mutation adapters return rows and require `returnData: true`;
the generated client also checks its `return_data: false` result (`None`).
Upserts can consume sequence values on conflict, so tests check generated keys
by reading the inserted record back, without requiring contiguous identifiers.
The equivalence fixture covers SQLite; provider-specific SQL and transaction
behavior remain covered by the connector and engine integration suites.

Verify baselines without writing files (also used in CI):

```bash
INSTA_UPDATE=no cargo test --locked -p nautilus-orm-codegen --test snapshot_tests
```

For an intentional output change, run the affected test with `INSTA_UPDATE=always`,
review the `.snap` diff, then rerun with `INSTA_UPDATE=no`. On PowerShell, set
`$env:INSTA_UPDATE = 'always'` or `'no'` before running Cargo. Without an explicit
update mode, mismatches fail and leave ignored `.snap.new` candidates for review;
accepted baselines are never updated by CI.

Runtime E2E tests exercise generated Python, JS and Java clients against SQLite.
Python's fixtures use command-based generation to cover the private module
imports, publication, streaming, and event dispatch together.
The import compatibility case compares the source-only and modular clients at
runtime: symbols, `__all__`, model annotations, and delegate signatures match
for relations, views, enums, composites, and extensions. It uses the existing
Pydantic stub and does not need a database; real Pydantic integration is also
exercised by the generated-client examples.
`generated_python_models_are_the_models_validation_builds` needs real Pydantic
(it fails under `NAUTILUS_REQUIRE_E2E` without it): every model the client
builds without validation, for each scalar type SQLite has, must equal the
model Pydantic validates from its dump, with values of the same types. It runs
with `json`, and again with `orjson` when the interpreter has it.
They require `sqlite3`, Python 3 (`python3` or `python`), Node, Java 21 or newer,
and the Jackson jars listed by `java_test_classpath` in
`tests/stream_runtime_e2e_tests.rs`. Put those jars in
`target/test-jars/jackson-<version>/` or set `NAUTILUS_JAVA_TEST_CLASSPATH`.
The TypeScript consumer test also requires `npm ci` in `tools/js-runtime`;
it uses that pinned compiler and Node type definitions rather than a global
installation. It checks the generated declarations in strict mode, including
event contexts, selected fields, streaming, transactions and metrics, and
ensures invalid field access and inputs are rejected.

```bash
NAUTILUS_REQUIRE_E2E=1 cargo test --locked -p nautilus-orm-codegen \
  --test stream_runtime_e2e_tests -- --nocapture
```

CI supplies these prerequisites and sets `NAUTILUS_REQUIRE_E2E=1`, so missing
tools or jars fail the job. When the variable is unset, missing prerequisites
skip the affected tests; `--nocapture` shows each reason. On PowerShell, set
`$env:NAUTILUS_REQUIRE_E2E = '1'` before running Cargo.

`python_typecheck_tests` checks the complete generated async and sync Python
packages with `mypy --strict`, with and without the Pydantic plugin. It covers a
minimal schema and all scalar types, extensions, enums, arrays, composites,
relations and a view. Typed consumers assert read, projection, write, event,
transaction and client context-manager types, including async subclasses;
invalid calls must still fail inside a context manager too. Consumers also pass
with silent imports in regular and strict modes. The packages are imported with
real Pydantic, and context-manager lifecycle checks cover success and exceptions.
These tests need Python with `pydantic` and `mypy` installed,
but no database or SQLite CLI. CI uses mypy 2.4.0 and requires these prerequisites.
Set `NAUTILUS_PYTHON` to an interpreter path to use a particular virtual environment;
otherwise the tests try `python3` and `python`.

```bash
NAUTILUS_REQUIRE_E2E=1 cargo test --locked -p nautilus-orm-codegen \
  --test python_typecheck_tests -- --nocapture
```
