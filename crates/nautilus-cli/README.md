# nautilus-cli

`nautilus-cli` builds the `nautilus` binary: the main entry point for schema validation, code generation, live-database workflows, migrations, engine startup, a small Python shim installer, and Nautilus Studio lifecycle management.

## Current command surface

| Command | Notes |
| --- | --- |
| `nautilus generate [--schema <path>] [--standalone]` | Validates the schema and generates the client selected by the generator block |
| `nautilus validate [--schema <path>]` | Parse + validate only |
| `nautilus format [--schema <path>]` | Rewrites a schema file in canonical formatting |
| `nautilus db push [--schema <path>] [--accept-data-loss] [--rename-enum-label <Enum.old=new>] [--no-generate]` | Diffs the live database against the schema and applies the change set |
| `nautilus db status [--schema <path>]` | Shows the pending diff without applying it |
| `nautilus db pull [--schema <path>] [--output <path>]` | Introspects a live database and writes a `.nautilus` schema |
| `nautilus db drop [--schema <path>] [--force] [--allow-remote]` | Drops all live tables without recreating them |
| `nautilus db reset [--schema <path>] [--force] [--allow-remote] [--only-data]` | Drops and recreates schema state, or truncates only data when `--only-data` is set |
| `nautilus db seed <file>` | Executes a SQL seed script |
| `nautilus migrate generate [label] [--baseline] [--rename-enum-label <Enum.old=new>]` | Writes versioned `up.sql` and `down.sql` files from the live diff or an empty schema |
| `nautilus migrate apply` | Applies pending migrations |
| `nautilus migrate rollback [--steps N]` | Rolls back the last applied migrations |
| `nautilus migrate resolve --applied <migration>` or `--rolled-back <migration>` | Reconciles migration history after confirming the database state |
| `nautilus migrate status` | Shows pending and applied migrations and flags changed or missing migration files |
| `nautilus engine serve [--schema <path>]` | Starts the JSON-RPC engine on stdin/stdout |
| `nautilus python install` / `uninstall` | Installs or removes a `.pth` shim so `python -m nautilus` resolves to the CLI binary |
| `nautilus studio [--update] [--uninstall] [--host <addr>] [--port <port>]` | Downloads the latest built Studio release on first run, optionally refreshes or removes it, installs runtime dependencies, and starts it on `127.0.0.1` unless `--host` says otherwise |
| `nautilus update [VERSION] [--check] [--yes]` | Updates the binary with the channel that installed it, to the latest release or to `VERSION`; see [Updating](#updating) |

## Day-to-day workflows

### Schema-first development

```bash
nautilus validate --schema schema.nautilus
nautilus db status --schema schema.nautilus
nautilus db push --schema schema.nautilus
```

`db push` regenerates the client automatically after a successful diff/apply unless you pass `--no-generate`.

`db drop` and `db reset` (including `--only-data`) require `--allow-remote`
before connecting to a non-local PostgreSQL or MySQL endpoint. SQLite files,
Unix sockets, `localhost`, and loopback IP addresses count as local. PostgreSQL
host and address overrides are taken into account. The command still prompts
for confirmation unless `--force` is also set.

### Enum labels

The database stores an enum value as its label: the variant's `@map`, or its
name. When a variant's `@map` changes, the rows keep the old label, and the
database cannot tell a renamed label from a removed one. `db push` and
`migrate generate` stop when rows hold a label the schema no longer declares,
and name the column and the label. Pass the rename to rewrite those rows:

```bash
nautilus db push --schema schema.nautilus --rename-enum-label Status.active=is_active
```

The option takes the enum, the stored label and the new one, and can be
repeated. A rename with nothing left to rename does nothing, so a script can
keep passing it. `migrate generate` writes the rename into the migration; for
SQLite columns and MySQL lists stored as JSON it rewrites the rows whatever the
development database holds, because the migration runs on other databases.
Enum fields of composite types stored as JSON are not checked. To remove a
variant instead, update or delete its rows first.

### PostgreSQL extensions

For PostgreSQL, datasource-level extensions are applied as part of `db push`
before table/type DDL:

```prisma
datasource db {
  provider            = "postgresql"
  url                 = env("DATABASE_URL")
  extensions          = [citext, hstore, ltree, postgis, vector]
  preserve_extensions = true
}
```

Use `Geometry`/`Geography` fields with the `postgis` extension for PostGIS
columns, and `Vector(dim)` fields with the `vector` extension for pgvector
embeddings.

`db pull` reconstructs the schema from what the database records, so a
client-side concept the database cannot represent does not survive the round
trip. `@updatedAt` is the one to know about, and it depends on the provider.
MySQL gives the column an `ON UPDATE CURRENT_TIMESTAMP` attribute and reports it
in `information_schema`, so a pulled MySQL schema keeps `@updatedAt`. On
PostgreSQL and SQLite the column is an ordinary `DateTime` whose default is the
one `now()` writes, indistinguishable from `@default(now())`: a pulled schema
spells it that way and the column stops refreshing itself on write, so re-add
`@updatedAt` by hand after pulling a schema that had it.

`db pull` writes installed PostgreSQL extensions back to the datasource block.
The extension list is declarative: an extension that exists in the live database
but is absent from the schema is shown as a destructive drop. Nautilus emits the
drop without `CASCADE`, so PostgreSQL will reject it while dependent objects
still exist. Set `preserve_extensions = true` to keep extra live extensions
that are managed outside Nautilus.

### Versioned migrations

```bash
nautilus migrate generate add_users --schema schema.nautilus
nautilus migrate apply --schema schema.nautilus
nautilus migrate status --schema schema.nautilus
```

`migrate generate` compares the schema with the database, so it stops while a
migration file is still pending: apply it first.

`migrate apply`, `migrate rollback`, `migrate resolve`, `migrate generate`, and `db push` share a per-database lock.
Each command waits up to 10 seconds for the lock.
For PostgreSQL and MySQL, use a direct connection or a session-mode pooler.
Set `direct_url` if application traffic goes through a transaction-mode pooler.
SQLite uses a `-nautilus.lock` file beside the database. Leave the file in
place so every process locks the same file.

`migrate apply` and `migrate rollback` stop if an applied migration's checksum
changed or its directory is missing. See the [baseline and repair workflow](../nautilus-migrate/README.md#baseline-and-repair-migration-history).

### Local engine debugging

```bash
nautilus engine serve --migrate
```

`--migrate` only creates the tables, indexes and types the database is missing;
it never alters an existing one. Use `migrate` or `db push` for schema changes.

### Plain Java bundle generation

```bash
nautilus generate --schema schema.nautilus
```

When the schema uses `provider = "nautilus-client-java"` and `mode = "jar"`,
the same command writes the normal Maven module to `output/` and also leaves a
plain Java bundle at `output/dist/{artifact_id}.jar` plus `output/dist/lib/*.jar`.

## Notes

- If `--schema` is omitted, schema-based commands auto-detect a `.nautilus` root in the current directory, preferring one that declares a datasource.
- `db seed <file> [--schema <path>]` loads the project's `.env`. It tries `--database-url`, the datasource's `direct_url` and `url`, then `DATABASE_URL` when there is no datasource URL.
- The generator provider inside the schema decides the client target: `nautilus-client-rs`, `nautilus-client-py`, `nautilus-client-js`, or `nautilus-client-java`.
- For JS and Python, `nautilus generate` produces local source packages first. The normal workflow is to import the generated `output` directory; `install = true` only copies the same files into local `site-packages/nautilus` or `node_modules/nautilus` for convenience.
- For Java, `nautilus generate` writes a Maven module to the configured `output` directory by default. When the schema sets `mode = "jar"`, generation also builds `output/dist/{artifact_id}.jar` plus `output/dist/lib/*.jar` for plain `java` / `javac` usage, then removes the temporary `.nautilus-build` directory. `install = true` is currently ignored for the Java generator.
- For Rust, `nautilus generate` writes a crate whose `Cargo.toml` depends on the Nautilus crates on crates.io at the CLI's version, and adds it to the members of the Cargo workspace that contains `output`. `--no-install` leaves the workspace manifest alone; `--standalone` (Rust only) makes the crate a workspace of its own instead.
- User-facing commands perform a best-effort GitHub release check before running and cache the result for 24 hours in the local Nautilus data directory. The internal `engine serve` command is excluded so JSON-RPC clients never receive extra output or startup latency. Use the global `--no-update-check` flag or `NAUTILUS_NO_UPDATE_CHECK=1` to disable the check. `nautilus update` does not run it either.
- The Python shim command is intentionally separate from code generation. It exists to make the installed CLI reachable from Python as `python -m nautilus`; it does not install or publish generated ORM clients.
- `nautilus studio` looks up the latest GitHub Release for `STUDIO_GITHUB_REPO`, downloads the ZIP asset for the current platform named `nautilus-orm-studio-${tag}-${os}.zip` (`windows`, `linux`, or `macos`), extracts it into the local Nautilus data directory, installs runtime dependencies from the packaged `package-lock.json`, and launches Next from the project directory where `nautilus studio` was invoked while pointing it at the cached Studio app.

## Updating

`nautilus update` finds the channel that installed the running binary from its
path and the files the channel leaves, takes the version from the GitHub
releases (the latest one, or `VERSION`, older ones included) and names it
exactly in the command it runs:

| Installed with | Recognised by | Runs |
| --- | --- | --- |
| pip, pipx | `site-packages/nautilus/nautilus` beside a `nautilus_orm*.dist-info` | `<python> -m pip install nautilus-orm==<v>` with the environment's interpreter |
| uv (`uv venv`, `uv tool`) | the same, in an environment without pip | `uv pip install --python <python> nautilus-orm==<v>` |
| npm, globally | `node_modules/@y0gm4/nautilus-orm/node_modules/.bin_real/` with no `package.json` above `node_modules` | `npm install --global --prefix <prefix> @y0gm4/nautilus-orm@<v>` |
| `cargo install` | `<root>/bin` and `nautilus-orm` in `<root>/.crates2.json` | `cargo install --root <root> --locked --version <v> nautilus-orm`, with the recorded features |
| the installer scripts | the receipt `nautilus-orm/nautilus-orm-receipt.json` in `$XDG_CONFIG_HOME`, `%LOCALAPPDATA%` or `~/.config` | the release's `nautilus-orm-installer.ps1` / `.sh`, checked against its SHA-256, for the same directory |
| Homebrew | `Cellar/nautilus-orm/<v>/bin` | `brew upgrade nautilus-orm` (no `VERSION`) |

`nautilus-lsp` is updated in the same run when the same channel installed it
(`nautilus-orm-lsp` in `.crates2.json`, its own receipt, its formula). An
install that belongs to a project (a dependency in `package.json`, or in a
`pyproject.toml` managed by uv, Poetry or PDM) gets the project's command
printed, because it has to change the lock file; so does the MSI, which installs
for every user and needs an administrator. A binary no channel claims, such as a
copied one or a `target/debug` build, is left alone with the update command of
each channel.

The command shows the channel, the versions and what it runs, then asks for
confirmation: `--yes` skips it and is needed without a terminal, `--check` stops
before it. It fails before changing anything when PyPI, npm or crates.io does
not have the version yet (the release workflow publishes there after the GitHub
release). After the update it runs the binary to check its version, and it
reminds you to regenerate your clients after a new major version.

On Windows a running executable cannot be overwritten, and pip fails half-way
when it meets one, so before the package manager runs, the binaries it replaces
(`nautilus.exe`, the `Scripts\nautilus.exe` launcher of a Python environment,
`nautilus-lsp.exe`) move to `%LOCALAPPDATA%\nautilus\old` and a copy of each
takes its place. The package manager replaces the copies, which nothing runs;
if the update fails or is interrupted, even by killing `nautilus`, the install
keeps a working binary. The moved ones are deleted once nothing runs them, at
the latest by the next `nautilus` command. Ctrl+C stops the package manager,
not `nautilus`, which then reports the failure.

The Python wrapper passes its interpreter to the binary as
`NAUTILUS_PYTHON_EXECUTABLE`; for wrappers older than 2.0 the interpreter is
found from the environment's layout.

## Command configuration

Commands coordinate schema, migration, generation and engine services. The
[contributor guide](../../CONTRIBUTING.md) identifies the owners for new types,
query operations and schema attributes. Put reusable semantics in those crates
and keep CLI argument handling and presentation here; use the
[test map](../../TESTING.md) for coverage beyond the command boundary.

`context/environment.rs` holds `CommandEnv`: the working directory and the
environment variables a command was invoked with. Each command entry point
builds one from the process, and everything downstream — schema auto-detection,
`env("NAME")` expansion and database URL resolution — reads it instead of the
process.

The `.env` is the one write. `main` exports its entries into the process before
it starts the tokio runtime, because `std::env::set_var` is sound only while no
other thread runs; anything the command starts inherits them, and a shell
export always wins over the file. Which commands read a `.env` is decided by
`dotenv_schema` in `main.rs` and `commands/db/mod.rs`.

| Step | Owner |
| --- | --- |
| Working directory, variable reads | `context/environment.rs` |
| Schema path, `.env` discovery and parsing, validation | `context/schema.rs` |
| `.env` export, before the runtime starts | `main.rs` |
| Admin URL precedence (flag, `direct_url`, `DATABASE_URL`, `url`) and connections | `context/database.rs` |

To add a configuration value read from the environment, add it to `CommandEnv`
rather than calling `std::env` from a command: the resolvers stay testable
against a fixed environment, and the tests need no process-global locks.

## Studio implementation

`commands/studio/mod.rs` validates the arguments and coordinates the workflow.
Its private modules own the following steps:

| Module | Responsibility |
| --- | --- |
| `release.rs` | GitHub release lookup through `github_release`, platform asset naming and selection, ZIP download |
| `install.rs` | Cache location through `local_paths`, ZIP extraction, app root discovery, installed version, npm dependency installation and uninstall |
| `process.rs` | Node/npm availability, Next launch from the project directory, command status and Ctrl+C termination |

To change release packaging, update asset selection in `release.rs` and archive
layout discovery in `install.rs`. To change how Studio starts or stops, update
`process.rs`; npm installation uses the same command runner.

`cargo test --locked -p nautilus-orm commands::studio::` checks platform selection,
argument validation, local package discovery and child-process lifecycle without
network, Node or npm. CI also runs these tests on Windows and macOS.

## Main dependencies

- `nautilus-schema` for parsing, validation, and formatting
- `nautilus-codegen` for generation and validation subcommands
- `nautilus-migrate` for schema diffing and migration execution
- `nautilus-engine` for `engine serve`
