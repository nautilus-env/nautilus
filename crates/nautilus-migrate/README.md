# nautilus-migrate

Schema migrations for Nautilus ORM — DDL generation, schema diffing, and migration execution.

---

## How migrations work

Nautilus-migrate supports two workflows that share the same underlying engine.

**`nautilus db push`** — computes the diff between the live database and your schema, then applies the changes immediately. No migration files are written. Good for development.

**`nautilus migrate generate` + `nautilus migrate apply`** — same diff, but writes versioned `<timestamp>_<label>/up.sql` and `down.sql` files to disk first. You review and commit the files, then apply them. Good for production.

`MigrationExecutor` serializes migration writes on the same database. If you
build a plan from the live schema, acquire `MigrationExecutor::lock()` before
introspection and execute the plan through that `MigrationSession`.

Both paths go through the same four stages:

```mermaid
graph TD
  schemaIr[SchemaIr] --> ddlGen[DdlGenerator]
  ddlGen --> createSql[CREATE TABLE SQL]

  liveSchema[LiveSchema] --> schemaDiff[SchemaDiff]
  schemaIr --> schemaDiff
  schemaDiff --> changes["Vec&lt;Change&gt;"]

  changes --> diffApplier[DiffApplier]
  diffApplier --> plan[ApplyPlan: SQL, phases, change origin, reversal]
  plan --> push[db push]
  push --> liveDb[(DB)]
  plan --> files[up.sql / down.sql]
  files --> adapter[ApplyPlan::from_sql]
  adapter --> executor[MigrationExecutor]
  executor --> db[(DB + _nautilus_migrations)]
```

---

### Stage 1 — DDL generation (initial migration)

Starting from the schema IR, `DdlGenerator` emits SQL to create every table from scratch. Models are topologically sorted so that tables with foreign keys are created after the tables they reference.

**Schema:**

```prisma
datasource db {
  provider            = "postgresql"
  url                 = env("DATABASE_URL")
  extensions          = [citext, hstore, vector]
  preserve_extensions = true
}

model User {
  id        Uuid     @id @default(uuid())
  email     String   @unique
  role      Role     @default(USER)
  createdAt DateTime @default(now()) @map("created_at")
  embedding Vector(1536)?
  posts     Post[]
  @@map("users")
}

model Post {
  id        BigInt         @id @default(autoincrement())
  userId    Uuid           @map("user_id")
  title     String
  rating    Decimal(10, 2)
  createdAt DateTime       @default(now()) @map("created_at")
  user      User           @relation(fields: [userId], references: [id], onDelete: Cascade)
  @@map("posts")
}

enum Role {
  USER
  ADMIN
}
```

**Generated DDL (PostgreSQL):**

```sql
-- 1. Extensions (Postgres-only, emitted before types and tables)
CREATE EXTENSION IF NOT EXISTS "citext";
CREATE EXTENSION IF NOT EXISTS "hstore";

-- 2. Enum type (Postgres-only - wrapped in DO block for idempotency)
DO $$ BEGIN
  CREATE TYPE "role" AS ENUM ('USER', 'ADMIN');
EXCEPTION WHEN duplicate_object THEN NULL;
END $$;

-- 3. users table (no FK dependencies - created first)
CREATE TABLE IF NOT EXISTS "users" (
  "id"         UUID                     NOT NULL DEFAULT gen_random_uuid(),
  "email"      TEXT                     NOT NULL,
  "role"       "role"                   NOT NULL DEFAULT 'USER',
  "created_at" TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT CURRENT_TIMESTAMP,
  PRIMARY KEY ("id"),
  UNIQUE ("email")
);

-- 3. posts table (depends on users via FK — created after)
CREATE TABLE IF NOT EXISTS "posts" (
  "id"         BIGSERIAL,
  "user_id"    UUID                     NOT NULL,
  "title"      TEXT                     NOT NULL,
  "rating"     DECIMAL(10, 2)           NOT NULL,
  "created_at" TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT CURRENT_TIMESTAMP,
  PRIMARY KEY ("id"),
  FOREIGN KEY ("user_id") REFERENCES "users" ("id") ON DELETE CASCADE
);
```

**Generated DDL (SQLite):**

```sql
-- No native enums — Role becomes TEXT
-- now() writes the time as the engine binds a DateTime: 2026-01-02T03:04:05.120
CREATE TABLE IF NOT EXISTS "users" (
  "id"         CHAR(36)  NOT NULL,
  "email"      TEXT      NOT NULL,
  "role"       TEXT      NOT NULL DEFAULT 'USER',
  "created_at" DATETIME  NOT NULL DEFAULT (replace(strftime('%Y-%m-%dT%H:%M:%f', 'now'), '.000', '')),
  PRIMARY KEY ("id"),
  UNIQUE ("email")
);

CREATE TABLE IF NOT EXISTS "posts" (
  "id"         INTEGER PRIMARY KEY AUTOINCREMENT,
  "user_id"    CHAR(36)      NOT NULL,
  "title"      TEXT          NOT NULL,
  "rating"     DECIMAL(10,2) NOT NULL,
  "created_at" DATETIME      NOT NULL DEFAULT (replace(strftime('%Y-%m-%dT%H:%M:%f', 'now'), '.000', '')),
  FOREIGN KEY ("user_id") REFERENCES "users" ("id") ON DELETE CASCADE
);
```

---

### Stage 2 — Live schema introspection

Before computing a diff, `SchemaInspector` queries the live database and builds a `LiveSchema` snapshot — a normalized in-memory representation of what is actually in the database right now.

For PostgreSQL it queries `information_schema`, `pg_catalog`, and
`pg_extension`; for SQLite it uses `PRAGMA table_info()` and
`PRAGMA index_list()`; for MySQL it queries `information_schema.columns` and
`information_schema.statistics`. PostgreSQL's built-in `plpgsql` extension is
excluded from snapshots because it is present by default and should not be
declared by users.

Every value in the snapshot is **normalized** (lower-cased, casts stripped, display widths removed) so that cosmetic differences — like `'USER'::text` vs `'USER'` — are ignored during comparison.

PostgreSQL extensions are treated declaratively. If the target datasource lists
an extension that is missing from the live database, the diff emits
`CreateExtension`. If the live database has an extension that is not listed in
the target datasource, the diff emits a destructive `DropExtension`. Drops are
generated without `CASCADE`, which lets PostgreSQL fail loudly when tables,
indexes, or types still depend on the extension. Set
`preserve_extensions = true` in the datasource to continue creating declared
missing extensions while ignoring extra live extensions that are managed by
another tool.

**Example snapshot** for a database that has `users` but is missing `posts`:

```
LiveSchema {
  tables: {
    "users": LiveTable {
      name:        "users",
      primary_key: ["id"],
      columns: [
        LiveColumn { name: "id",         col_type: "uuid",      nullable: false, default: "gen_random_uuid()" },
        LiveColumn { name: "email",      col_type: "text",      nullable: false, default: None },
        LiveColumn { name: "role",       col_type: "role",      nullable: false, default: "'USER'" },
        LiveColumn { name: "created_at", col_type: "timestamp", nullable: false, default: "CURRENT_TIMESTAMP" },
      ],
      indexes: [
        LiveIndex { columns: ["email"], unique: true },
      ],
    },
    // "posts" is absent — the table does not exist yet
  }
}
```

---

### Stage 3 — Schema diff

`SchemaDiff::compute(&live, &schema_ir, provider)` compares the live snapshot against the target `SchemaIr` and returns a `Vec<Change>`.

The diff runs in three passes:

**Pass 1 — New tables** (topo-sorted by FK dependency order):
For every model in the target that has no matching table in the live DB.

**Pass 2 — Dropped tables:**
For every table in the live DB that has no matching model in the target.

**Pass 3 — Per-table column and constraint diffs** (for tables that exist in both):
- **Added columns**: fields in the target model not present in the live table
- **Dropped columns**: columns in the live table not present in the target model
- **Type changes**: `gen.column_type_sql(field)` vs `live_col.col_type` after normalization
- **Nullability changes**: `field.is_required` vs `live_col.nullable`
- **Default changes**: normalized default expressions compared
- **Primary key changes**: PK columns compared in key order
- **Index additions / drops**: target `@@index` and `@unique` sets vs live indexes, with columns and the direction of each (`@@index([createdAt(sort: Desc)])`) compared in key order
- **Row-level security** (PostgreSQL): a model's `@@rls` vs `pg_class.relrowsecurity` / `relforcerowsecurity`; a model without `@@rls` is never compared
- **Policies** (PostgreSQL): on a model with `@@rls`, its `@@policy` set vs `pg_policy` by name; the declared expressions are compared as PostgreSQL rewrites them (`SchemaInspector::with_target_policies`), and a model without `@@rls` is never compared
- **Privileges** (PostgreSQL): with the datasource's `roles`, what those roles hold on every managed table, its columns and its `autoincrement()` sequences (`aclexplode` of `relacl` / `attacl`) vs what the model's `@@grant`s give them, as effective privileges; also the schema `USAGE` they lack (`SchemaInspector::with_roles`)
- **Functions and procedures** (PostgreSQL): the declared `function` and `procedure` blocks vs `pg_proc` outside extensions, matched by schema, name and argument types. Before the comparison, `SchemaInspector::with_target_functions` creates each declared signature as a temporary routine in a rolled-back transaction, to read back how PostgreSQL spells its types and defaults. A difference in the body (compared without layout), the defaults or the attributes gives `FunctionReplaced` (`CREATE OR REPLACE`). A different kind, return type or argument name, or a default that goes, gives `FunctionReplaced { recreate: true }` (`DROP` + `CREATE`). Another overload of a declared name gives a safe `FunctionDropped`. With `manage_functions`, any undeclared routine gives a destructive `FunctionDropped`. With `roles`, the listed roles' `EXECUTE` is compared to `#[execute]` (`FunctionPrivilegesChanged`).
- **Triggers** (PostgreSQL): a model's `@@trigger` set vs `pg_trigger` by name, internal triggers of foreign keys left out. A missing trigger gives `TriggerAdded`. A different timing, event, `UPDATE OF` column, level, function, argument or `WHEN` condition gives `TriggerChanged { recreate: true }` (`DROP` + `CREATE`), and a different state alone `TriggerChanged { recreate: false }` (`ENABLE|DISABLE TRIGGER`). The declared conditions are compared as PostgreSQL rewrites them (`SchemaInspector::with_target_triggers`), and a function named without a schema is matched by name. With `manage_triggers`, any undeclared trigger of a managed table gives a destructive `TriggerDropped`. The triggers of an `@@external` model are compared the same way, but the inspector keeps only those of its table that run a function of a managed schema or that the model declares by name, so `TriggerDropped` never reaches the owner's triggers. Their SQL needs only the `TRIGGER` privilege (`SchemaInspector::with_target_triggers` records whether the role holds it in `LiveSchema::external_tables`, and planning fails when it does not): `CREATE OR REPLACE TRIGGER` to create and change, and a drop through a temporary function dropped with `CASCADE`.
- **Default privileges** (PostgreSQL): with `manage_default_privileges`, what `pg_default_acl` gives the datasource's `roles` on the tables, sequences and functions the connection's role creates in each inspected schema gives a safe `DefaultPrivilegesRevoked` (`ALTER DEFAULT PRIVILEGES IN SCHEMA … REVOKE ALL`), reversed by the matching `GRANT`s.
- **pg_cron jobs** (PostgreSQL with `pg_cron`): the declared `job` blocks vs the role's named jobs in `cron.job` that run in the inspected database, by name. A missing job gives `JobAdded` (`cron.schedule`). A different schedule (as pg_cron stores it), command (compared without layout) or `active` gives `JobChanged` (`cron.schedule`, wrapped in `cron.alter_job` when `active` changes). With `manage_jobs`, any undeclared named job gives a destructive `JobDropped` (`cron.unschedule`); unnamed jobs and jobs of other databases are never compared, and a declared name the role uses in another database is an error (`check_pg_cron_jobs`).

**Continuing the example** — the live DB has `users` but not `posts`, and `users` is missing the `role` column:

```
Vec<Change> [
  Change::NewTable(
    ModelIr { logical_name: "Post", db_name: "posts", ... }
  ),
  Change::AddedColumn {
    table: "users",
    field: FieldIr { logical_name: "role", db_name: "role", field_type: Enum("Role"), is_required: true, has_default: true },
  },
]
```

**Enum labels.** The database knows an enum only by its labels, so a variant
whose `@map` changed reads as one label removed and another added. Before
diffing, the CLI asks `MigrationSession::stray_enum_labels` for the labels rows
hold that the schema no longer declares, and stops if any is left. The
`--rename-enum-label` declarations account for them: `plan_enum_label_renames`
returns `RenameEnumLabels` (PostgreSQL, `ALTER TYPE … RENAME VALUE`) and
`RelabelEnumColumn` (an `UPDATE` of a SQLite column, a MySQL `ENUM` or a JSON
list) changes, plus the live schema with the new labels in place, which the
rest of the diff and the applier then use.

Each `Change` also carries a `ChangeRisk`:
- `Safe` — `NewTable`, `AddedColumn` (nullable or with default), `IndexAdded`
- `Destructive` — `DroppedTable`, `DroppedColumn`, `TypeChanged`, `NullabilityChanged`

---

### Stage 4 — SQL generation from diff

`DiffApplier::sql_for(change)` translates each `Change` into one or more SQL statements, using provider-specific syntax.

**`Change::NewTable`** -> full `CREATE TABLE` (same as initial DDL):

```sql
CREATE TABLE IF NOT EXISTS "posts" (
  "id"         BIGSERIAL,
  "user_id"    UUID                     NOT NULL,
  "title"      TEXT                     NOT NULL,
  "rating"     DECIMAL(10, 2)           NOT NULL,
  "created_at" TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT CURRENT_TIMESTAMP,
  PRIMARY KEY ("id"),
  FOREIGN KEY ("user_id") REFERENCES "users" ("id") ON DELETE CASCADE
);
```

**`Change::AddedColumn`** -> `ALTER TABLE ... ADD COLUMN`:

```sql
ALTER TABLE "users" ADD COLUMN "role" "role" NOT NULL DEFAULT 'USER';
```

**`Change::DroppedColumn`** (Postgres/MySQL) -> `ALTER TABLE ... DROP COLUMN`:

```sql
ALTER TABLE "users" DROP COLUMN "rating";
```

**`Change::TypeChanged`** (Postgres) -> `ALTER TABLE ... ALTER COLUMN ... TYPE`:

```sql
ALTER TABLE "users" ALTER COLUMN "rating" TYPE NUMERIC(12, 4);
```

**`Change::NullabilityChanged`** (Postgres, making a column NOT NULL) -> three statements:

```sql
ALTER TABLE "users" ALTER COLUMN "rating" SET DEFAULT 0;
UPDATE "users" SET "rating" = 0 WHERE "rating" IS NULL;
ALTER TABLE "users" ALTER COLUMN "rating" SET NOT NULL;
```

**`Change::IndexAdded`** -> `CREATE [UNIQUE] INDEX`:

```sql
CREATE INDEX "users_role_idx" ON "users" ("role");
```

> SQLite does not support `ALTER TABLE ... DROP COLUMN` or `ALTER TABLE ... ALTER COLUMN TYPE`. For those cases `DiffApplier` falls back to a five-step table rebuild: create a temp table, copy data, drop the original, rename the temp.

---

### Migration files

When using the versioned workflow (`nautilus migrate generate`), the diff SQL is written to disk as a pair of files:

```
migrations/
  20260301120000_add_posts/
    up.sql
    down.sql
```

**`up.sql`** — applies the change:

```sql
CREATE TABLE IF NOT EXISTS "posts" (
  "id"         BIGSERIAL,
  "user_id"    UUID           NOT NULL,
  "title"      TEXT           NOT NULL,
  "rating"     DECIMAL(10, 2) NOT NULL,
  "created_at" TIMESTAMP WITH TIME ZONE NOT NULL DEFAULT CURRENT_TIMESTAMP,
  PRIMARY KEY ("id"),
  FOREIGN KEY ("user_id") REFERENCES "users" ("id") ON DELETE CASCADE
);

ALTER TABLE "users" ADD COLUMN "role" "role" NOT NULL DEFAULT 'USER';
```

**`down.sql`** — best-effort reversal (auto-generated):

```sql
DROP TABLE IF EXISTS "posts";

ALTER TABLE "users" DROP COLUMN "role";
```

Statements are terminated with `;`; blank lines are optional and may appear
inside a statement. The reader accepts LF and CRLF, and ignores terminators
inside quoted strings, identifiers, comments, parentheses, PostgreSQL
dollar-quoted bodies and the `BEGIN … END` body of a trigger, procedure,
function or event, PostgreSQL's `BEGIN ATOMIC` included. Write such a body as
the database reads it, without the `mysql` client's `DELIMITER` command:

```sql
CREATE TRIGGER note_audit AFTER INSERT ON `Note` FOR EACH ROW
BEGIN
  INSERT INTO audit (body) VALUES (NEW.body);
  IF NEW.body = '' THEN SET @empty_notes = @empty_notes + 1; END IF;
END;
```

The down file may contain `-- Cannot auto-reverse` comments for changes
that cannot be safely reversed (e.g., type changes on MySQL, column drops on SQLite).

Adding a required column without a default generates `ADD COLUMN ... NOT NULL`
and a warning: the database may reject it if the table already contains rows.
For a populated table, edit the migration to add a nullable column, backfill it,
then make it required. The generator does not invent a default.

Migration directories are sorted lexicographically — the timestamp prefix guarantees chronological order.

---

### Migration tracking

When a migration is applied, `MigrationExecutor` runs its statements in order, grouping them into as few transactions as the provider allows, and records the result in the `_nautilus_migrations` tracking table once every statement succeeded:

```sql
CREATE TABLE IF NOT EXISTS _nautilus_migrations (
  id               SERIAL PRIMARY KEY,
  name             TEXT   NOT NULL UNIQUE,
  checksum         TEXT   NOT NULL,       -- SHA-256 of up + down SQL
  applied_at       TEXT   NOT NULL,       -- RFC 3339 timestamp
  execution_time_ms BIGINT NOT NULL
);
```

On SQLite and PostgreSQL, a migration that fits in one transaction commits its SQL
and migration history together. PostgreSQL enum additions can require a separate
commit before subsequent statements use the value. MySQL commits implicitly around
most DDL. For runs that can commit SQL separately, Nautilus records that the migration
is in progress before running its SQL and clears that record when it updates history.

After an interruption or failure in such a run, `migrate status` shows the interrupted
migration and subsequent apply or rollback commands wait for it to be resolved.
Inspect the database and complete any manual repairs first. Run
`nautilus migrate resolve --applied <name>` if the database reflects the applied
migration, or `nautilus migrate resolve --rolled-back <name>` if it is ready to apply again.

`apply_migration` returns a `MigrationError::Database` naming the failing statement, whose
message says how many statements are durable and asks to reconcile the database before
retrying. A failure that kept nothing, such as one inside the only transaction of a PostgreSQL
or SQLite migration, leaves the database as it was, and the message says no statement was
committed. `rollback_migration` reports the same way, with the migration still recorded.
Callers that need to tell the two apart in code use `apply_migration_reporting`, which returns
the run as an `ApplyOutcome` with the counts and `left_partial_state()`.

After applying the example migration above the table contains:

```
 id │ name                      │ checksum   │ applied_at               │ execution_time_ms
────┼───────────────────────────┼────────────┼──────────────────────────┼──────────────────
  1 │ 20260301120000_add_posts   │ a3f9bc...  │ 2026-03-01T12:00:05Z     │ 42
```

On subsequent runs `MigrationTracker::is_applied(name)` checks this table. If the recorded checksum does not match the file on disk, Nautilus raises a `ChecksumMismatch` error before running anything.

---

## `db push` vs `migrate generate` + `migrate apply`

| | `db push` | `migrate generate` + `migrate apply` |
|---|---|---|
| Writes migration files | No | Yes |
| Immediately modifies the DB | Yes | Only after explicit `apply` |
| Good for | Local development | CI / production |
| Rollback support | No (no down file) | Yes (via down.sql) |
| Audit trail | No | Yes (files can be committed to git) |

Both paths call the same `SchemaDiff::compute` + `DiffApplier::sql_for` logic internally.

---

## CLI reference

```bash
# Apply diff directly to the DB (no files written)
nautilus db push

# Generate versioned migration files from current diff
# (stops while a migration file is pending: apply it first)
nautilus migrate generate <label> [--schema schema.nautilus]

# Either command, when a variant's @map changed from "active" to "is_active"
# and rows still hold the old label
nautilus db push --rename-enum-label Status.active=is_active

# Show applied / pending status of all migration files
nautilus migrate status

# Apply all pending migrations in order
nautilus migrate apply

# Roll back the last applied migration
nautilus migrate rollback

# Roll back the last N migrations
nautilus migrate rollback --steps 3
```

### Baseline and repair migration history

To adopt an existing database, first capture its managed schema in a
`.nautilus` file. Use `db pull` if you need to create the schema file. Generate
the first migration in an empty migrations directory and review its SQL.
`--baseline` uses the datasource provider and works offline. Add any database
objects the schema does not represent to the SQL if new databases need them.

```bash
nautilus migrate generate --baseline --schema schema.nautilus
```

Once the existing database matches the reviewed `up.sql`, use the migration
directory name printed by `generate` to record it as applied. Commit the SQL
files so `migrate apply` can build the same schema on a new database.

```bash
nautilus migrate resolve --applied <migration> --schema schema.nautilus
nautilus migrate status --schema schema.nautilus
```

`resolve --applied` records the current checksum. For an existing history
entry it updates the checksum and preserves the original application time.
After a partial failure, use it once you have completed and verified the
remaining changes manually. After manually undoing a migration, use
`migrate resolve --rolled-back <migration>` to clear its history entry and
make it eligible for `migrate apply` again. Both operations update history
without executing `up.sql` or `down.sql`.

`migrate apply` and `migrate rollback` stop before running migration SQL if an
applied migration's checksum changed or its directory is missing. Restore the
original files, or verify the database state and use `migrate resolve`. This
also covers checksum differences left by older versions of Nautilus.
Ordinary `migrate rollback` runs `down.sql` for a baseline too, so review the
down migration before rolling back across the baseline.

---

## Rollback coverage

| Change | PostgreSQL | MySQL | SQLite | Notes |
|---|:---:|:---:|:---:|---|
| **Create table** (`NewTable`) | ✅ | ✅ | ✅ | `DROP TABLE IF EXISTS` |
| **Drop table** (`DroppedTable`) | ✅ | ✅ | ✅ | `CREATE TABLE` reconstructed from live snapshot |
| **Add column** (`AddedColumn`) | ✅ | ✅ | ❌ | `ALTER TABLE … DROP COLUMN`; not supported on all SQLite versions |
| **Drop column** (`DroppedColumn`) | ✅ | ✅ | ❌ | `ALTER TABLE … ADD COLUMN` reconstructed from live snapshot |
| **Type change** (`TypeChanged`) | ✅ | ❌ | ❌ | Postgres: `ALTER COLUMN … TYPE <old_type>`; others require a full column rebuild |
| **Nullability change** (`NullabilityChanged`) | ✅ | ❌ | ❌ | Postgres: `SET / DROP NOT NULL` |
| **Default change** (`DefaultChanged`) | ✅ | ❌ | ❌ | Postgres: `SET DEFAULT / DROP DEFAULT` |
| **Primary key change** (`PrimaryKeyChanged`) | ✅ | ✅ | ❌ | Reconstructs old PK from live snapshot |
| **Add index** (`IndexAdded`) | ✅ | ✅ | ✅ | `DROP INDEX IF EXISTS` |
| **Drop index** (`IndexDropped`) | ✅ | ✅ | ✅ | `CREATE [UNIQUE] INDEX` reconstructed from live snapshot |
| **Enum label rename** (`RenameEnumLabels`, `RelabelEnumColumn`) | ✅ | ✅ | ✅ | Renames the labels back; MySQL restores the old `ENUM` |
| **Functions and procedures** (`FunctionCreated`, `FunctionReplaced`, `FunctionDropped`, `FunctionPrivilegesChanged`) | ✅ | — | — | `DROP` of a new routine; the `pg_get_functiondef` definition and the old `EXECUTE` grants of a replaced or dropped one |
| **Triggers** (`TriggerAdded`, `TriggerDropped`, `TriggerChanged`) | ✅ | — | — | `DROP TRIGGER` of a new trigger; the `pg_get_triggerdef` definition and the old state of a dropped or recreated one; the old state of one turned on or off |
| **pg_cron jobs** (`JobAdded`, `JobDropped`, `JobChanged`) | ✅ | — | — | `cron.unschedule` of a new job; `cron.schedule` of a dropped or changed one with its old schedule, command and `active` |

Changes marked ❌ emit a `-- Cannot auto-reverse` comment in the down file so you can identify exactly what needs to be filled in manually.

---

## PostgreSQL extension tests

`tests/postgres_extensions_e2e.rs` covers extension DDL, introspection, pull/diff
round trips, HNSW indexes and destructive drops. Use a dedicated fresh database:
the tests create and drop database-wide extensions (`citext`, `hstore`, `ltree`,
`btree_gist`, `vector`) and run sequentially.

CI uses the [pgvector PostgreSQL image](https://github.com/pgvector/pgvector#docker).
To reproduce that job locally:

```bash
docker run --rm -d --name nautilus-extensions-test \
  -e POSTGRES_USER=nautilus -e POSTGRES_PASSWORD=nautilus \
  -e POSTGRES_DB=nautilus_extensions_test \
  -p 127.0.0.1:55432:5432 pgvector/pgvector:0.8.6-pg16-bookworm

# Once pg_isready reports that the container accepts connections:
NAUTILUS_REQUIRE_E2E=1 \
NAUTILUS_TEST_POSTGRES_URL=postgres://nautilus:nautilus@localhost:55432/nautilus_extensions_test \
  cargo test --locked -p nautilus-orm-migrate --test postgres_extensions_e2e \
  -- --ignored --test-threads=1 --nocapture

docker stop nautilus-extensions-test
```

With `NAUTILUS_REQUIRE_E2E` set, missing extensions or an already installed
`btree_gist` fail the tests. Without it, optional prerequisites produce a skip
message visible with `--nocapture`. On PowerShell, set the variables through
`$env:NAUTILUS_REQUIRE_E2E` and `$env:NAUTILUS_TEST_POSTGRES_URL` before Cargo.

## Architecture

The [contributor guide](../../CONTRIBUTING.md) connects scalar and attribute
changes to the schema, runtime and generated clients. Use the
[test map](../../TESTING.md) to locate coverage across those boundaries; the
table below identifies the migration-specific modification routes.

```
nautilus-migrate
├── ddl/          # SchemaIr rendering: tables, columns, types, defaults, indexes
│   ├── mod.rs    # DdlGenerator facade, managed objects and dependency order
│   ├── reset.rs  # Drop/truncate from the target schema or live snapshot
│   └── user_types.rs # Enum, composite and extension declarations
├── change.rs     # Change variants, risk and descriptions
├── diff/         # Comparison passes by domain; ordering.rs owns plan ordering
├── normalize/    # Provider SQL, schema expressions and comparison forms
├── applier/      # Forward changes by domain; mod.rs dispatches Change
│   └── sqlite.rs # Table rebuild using the target schema and live columns
├── reverse/      # Best-effort down SQL by domain; mod.rs dispatches Change
│   └── snapshot.rs # Reconstruction of dropped tables and indexes
├── provider.rs   # ProviderStrategy, column alterations and provider capabilities
├── provider/     # Shared index, constraint and user-type SQL; DatabaseProvider
├── plan/         # ApplyPlan, phase contracts, change provenance and reversal metadata
│   └── legacy.rs # SQL-file adapter and compatibility transaction classification
├── apply.rs      # Partial-application outcomes and SQL-only compatibility types
├── executor.rs   # Migration generation, execution, tracking and rollback
├── inspector/   # Live-schema introspection (Postgres / SQLite / MySQL)
├── live.rs       # LiveSchema / LiveTable / LiveColumn snapshot types
├── serializer/  # Naming, relation reconstruction and db-pull rendering
├── file_store.rs # Migration file I/O (up.sql / down.sql pairs)
├── tracker.rs    # _nautilus_migrations tracking table
├── migration.rs  # Migration struct, SHA-256 checksum, status types
└── error.rs      # MigrationError enum
```

`DdlGenerator` renders the target IR. `DiffApplier` uses that renderer for new
tables, complete column definitions and SQLite rebuilds. `ChangeReverser` works
from the previous live snapshot and reports unsupported reversals as SQL
comments. Both directions use `ProviderStrategy` for common SQL fragments,
including index creation/removal, constraint removal and user-type DDL.
`DiffApplier::plan_for` adds transaction requirements to the materialized provider
SQL and obtains typed reversal metadata from `ChangeReverser`. After dependency
ordering, `ApplyPlan::from_changes` groups the statements into phases and records
each source change's range. PostgreSQL enum additions commit individually;
ordinary operations share a transaction, including the full SQLite rebuild.
Each phase also records whether rollback can undo its DDL, so MySQL's implicit
commits remain visible in `ApplyPlan::stopped` and `ApplyOutcome`.

Both `db push` and migration generation consume this plan. Automatic/manual reversal status
is decided where down SQL is rendered, including missing snapshots and schemas
deliberately retained because they may contain unmanaged objects. It describes
schema reconstruction, not recovery of dropped rows. `into_migration` exports
the existing up/down SQL with reverse dependency order and manual placeholders.

Files remain editable SQL, with unchanged checksums and no new required metadata.
On loading, `ApplyPlan::from_sql` is the explicit compatibility boundary: it keeps
the historical textual enum-addition rule and provider DDL rollback policy, with
statement indices but no reconstructed change origins or reversal guarantees.
`requires_own_transaction` and `plan_apply_phases` remain SQL-only adapters;
generated changes never use them to rediscover their transaction requirements.

The internal modules are private. The public `DdlGenerator`, `DatabaseProvider`,
`DiffApplier` and `MigrationExecutor` names and methods remain available from the
crate root. The plan types are exported for CLI and library consumers; their
fields and the implementation modules remain private. `MigrationExecutor::apply_plan`
executes a prepared plan without recording a named migration.

`nautilus_schema::ir::DatabaseProvider` owns canonical datasource names and their
parsing. The migration `DatabaseProvider` keeps its existing public type and SQL
capabilities; exhaustive `From` implementations in `provider/database.rs` convert
in both directions. Use those conversions for typed values. The string adapter
`from_schema_provider` additionally accepts the legacy `postgres` alias, which
`schema_provider_name` normalizes to `postgresql`. Schema validation still accepts
only the canonical names. Adding a provider requires updating both enums and their
conversions; quoting and DDL capabilities stay in migrate and the dialects.

| Change being added | Implementation route | Existing checks |
| --- | --- | --- |
| Column type or default | `ddl/types.rs` or `ddl/defaults.rs`; comparison in `normalize/`; forward handling in `applier/columns.rs`, reversal in `reverse/columns.rs` | `ddl_tests`, `diff_tests`, `applier_tests`, `serializer_tests` |
| Index kind or SQL option | `provider/indexes.rs` and `provider/pgvector.rs`; target metadata in `ddl/indexes.rs`, live metadata in `reverse/snapshot.rs` | `provider/tests.rs`, `ddl_tests`, `applier_tests`, snapshot reversal tests, `postgres_extensions_e2e` |
| Structural migration operation | A `Change` variant, its `diff/` pass and ordering, then the corresponding `applier/` and `reverse/` domains; execution requirements in `DiffApplier::plan_for` | `applier_tests`, `plan_tests`, `multi_schema_tests`, executor tests; `apply_phases_e2e` covers both generated plans and SQL-only migrations |

For database execution checks, `examples/bugfix-migrations` exercises repeated
pushes, defaults and pull; `examples/views` and `examples/many-to-many` cover
managed-object boundaries and foreign-key dependencies. Run them against
dedicated databases. PostgreSQL/MySQL integration tests remain separate from
the ordinary no-service test run.
