# Changelog

## Version 2.1.1

### Added

- **Triggers on `@@external` models.** An external model can declare
  `@@trigger`, such as the `AFTER INSERT` trigger on Supabase's `auth.users`
  that creates the app's row for each new user. The table stays external:
  `db push` manages the declared triggers and nothing else, and needs only the
  `TRIGGER` privilege on the table, not to own it. It creates and changes them
  with `CREATE OR REPLACE TRIGGER` (PostgreSQL 14 or later), and drops one
  through a temporary function dropped with `CASCADE`. With `manage_triggers`
  it drops the undeclared triggers of such a table only when they run a
  function of a managed schema, so the owner's own triggers are never touched.
  When the role lacks `TRIGGER` on the table, or the table does not exist,
  `db push` stops before applying anything and names the table. `db status`
  lists these changes, and `db pull` writes the triggers back on the external
  models it writes. A schema that already sets `manage_triggers` and has an
  external model may now see destructive drops for hand-made triggers on that
  table that run a function of a managed schema; declare them to keep them.
- **`manage_default_privileges`.** With `manage_default_privileges = true` in
  the datasource, the `roles` receive no default privileges on the tables,
  sequences and functions that the role `db push` connects with creates in the
  managed schemas: `db push` revokes them with `ALTER DEFAULT PRIVILEGES`, so a
  table created outside Nautilus starts closed to `anon` and `authenticated`.
  Other roles' defaults, and defaults given in every schema at once, are left
  alone. For crates that read the IR: `DatasourceIr` has a new
  `manage_default_privileges` field, and `nautilus_migrate::Change` a new
  `DefaultPrivilegesRevoked` variant.

### Fixed

- `db drop` and both forms of `db reset` preserve `@@external` and `@@ignore`
  tables. They stop before modifying data if an unmanaged table has a
  foreign key into the tables being cleared. This check also covers incoming
  references visible in other PostgreSQL schemas and MySQL databases.
- The PostgreSQL diff recognizes explicit references to the current schema
  in single-schema mode. SQLite resolves implicit and mixed-case foreign key
  targets on `db pull` and drops children before parents on reset.
- Changes to the case of string defaults now reach the database. Introspection
  preserves literal defaults that contain names such as `nextval` or
  `AUTOINCREMENT`.
- Reads resolve mapped fields consistently for `select` and `omit`. A column
  alias can no longer expose a different field marked `@omit`. Empty explicit
  projections, malformed include paths and invalid cursors return errors.
  Dotted includes accept up to 64 relations and retain nested paths with `*`.
- Ordering handles mixed `distinct` keys and tie-breakers, and columns named
  `A` or `B` in many-to-many relations. Decimal comparisons in `having` retain
  precision on PostgreSQL and MySQL and use integer bounds when possible on
  SQLite. Extreme decimal exponents and out-of-range Rust `take` values
  return validation errors.

## Version 2.1.0

### Added

- **NOT NULL lists.** A list field written `String[]!` is a NOT NULL column.
  `db push` and `migrate` create it with `NOT NULL`, and no longer propose
  `DROP NOT NULL` for a list column that already has it; `db pull` writes `[]!`
  for such a column. The Python and JavaScript clients require the field in
  create inputs unless it has a `@default`. `String[]` keeps its meaning, a
  column that accepts NULL, and `String[]?` spells that out. In a `type`, a
  `[]!` field must be present and non-null in every value written. Relation
  lists take neither `[]?` nor `[]!`.

  For crates that read the schema AST: `nautilus_schema::ast::FieldModifier`
  has two new variants, `OptionalArray` and `NotNullArray`, and
  `FieldModifier::suffix` returns the modifier as written.

- **Foreign keys into tables Nautilus does not manage.** `@@external` marks a
  model whose table belongs to someone else, such as Supabase's `auth.users`.
  Migrations never create, alter or drop it, and it is left out of generated
  clients together with every relation field pointing at it (the foreign-key
  columns stay). Relations from managed models into it are declared as usual,
  and `db push` and `migrate` create and compare their foreign keys. On
  PostgreSQL its `@@schema` may name a schema outside the datasource `schemas`
  list, or be used without one: that schema is never inspected, so its other
  tables are not dropped. The opposite relation field on the external model is
  optional. Attributes that only produce DDL or client writes (`@default`,
  `@updatedAt`, `@computed`, `@check`, `@store`, `@omit`, `@@index`,
  `@@check`), relations that would put a foreign key on the external table and
  implicit many-to-many relations with it are rejected. `db pull` writes an
  `@@external` model, with the referenced columns marked `@unique`, for every
  foreign key into a table it did not inspect.

  For crates that read the schema: `nautilus_schema::ast::ModelAttribute` has a
  new variant, `External`, and `nautilus_schema::ir::ModelIr` a new field,
  `is_external`. `SchemaIr::without_ignored` also drops external models and the
  relation fields that point at them.

- **Index key direction.** A field of `@@index` may carry its order:
  `@@index([userId, createdAt(sort: Desc)])`, and on PostgreSQL
  `nulls: First|Last`. `db push` and `migrate` create the index with `DESC` and
  `NULLS FIRST|LAST`, the diff compares the direction of each column, and
  `db pull` writes it (`nulls:` only when it differs from the default for the
  direction: last when ascending, first when descending). Only B-tree indexes
  take an order, `nulls:` is rejected on MySQL and SQLite, and two `@@index` on
  the same fields that differ only in order need `map:` on one of them, because
  the generated name does not include the order. `@@unique` and `@@id` take no
  order.

  An existing index whose direction differs from its declaration, such as a
  `DESC` index made by hand under `@@index([createdAt])`, used to count as in
  sync; `db push` now drops it and creates it ascending. Declare
  `createdAt(sort: Desc)` to keep it.

  For crates that read the schema: `nautilus_schema::ast::ModelAttribute::Index`
  has a new field, `orders` (`IndexFieldOrder`), `nautilus_schema::ir::IndexIr`
  a new field, `orders` (`IndexColumnOrder`), and `SortOrder` and `NullsOrder`
  are new. In `nautilus-migrate`, `LiveIndex`, `Change::IndexAdded` and
  `Change::IndexDropped` have a new field, `orders`.

- **Row-level security.** On PostgreSQL, `@@rls` turns on row-level security
  for a model's table, `@@rls(force: true)` also applies the policies to the
  table owner (`FORCE ROW LEVEL SECURITY`), and `@@rls(false)` turns it off.
  `db push` and `migrate` run `ALTER TABLE … ENABLE|DISABLE ROW LEVEL SECURITY`
  and `FORCE|NO FORCE`, on a new table right after `CREATE TABLE`, and down
  migrations restore the previous setting; `db pull` writes `@@rls` for a table
  that has it on. The attribute owns both settings: `@@rls` without `force:`
  removes a `FORCE` set on the database. A model without `@@rls` keeps whatever
  the database has, so row-level security turned on elsewhere (such as the
  Supabase dashboard) is never turned off; the same holds for the join tables
  of implicit many-to-many relations. Turning it off or removing `FORCE` counts
  as destructive and asks for confirmation (`--accept-data-loss`). `@@rls` is
  rejected on MySQL and SQLite, on a `view`, an `@@external` or an `@@ignore`
  model, twice on one model, and as `@@rls(false, force: true)`.

  For crates that read the schema: `nautilus_schema::ast::ModelAttribute` has a
  new variant, `Rls`, and `nautilus_schema::ir::ModelIr` a new field, `rls`
  (`RowLevelSecurity`). In `nautilus-migrate`, `Change` has a new variant,
  `RowLevelSecurityChanged`, and `LiveSchema` a new field,
  `row_level_security`.

- **Row-level security policies.** On PostgreSQL, `@@policy("name", as:,
  for:, to: [roles], using: "…", check: "…")` declares a policy of a model's
  table; `as:` (`Permissive`, `Restrictive`), `for:` (`All`, `Select`,
  `Insert`, `Update`, `Delete`) and `to:` (default `public`) follow
  PostgreSQL's defaults, and `using:` and `check:` are SQL text with the
  database's column names. Only a model with `@@rls` declares policies, and
  then its table has exactly those: `db push` and `migrate` create the missing
  ones after every table and column of the plan, alter a changed one in place
  (`ALTER POLICY`) or drop and create it when its command or kind changes, and
  drop the undeclared ones, which counts as destructive and asks for
  confirmation (`--accept-data-loss`). A model without `@@rls` keeps whatever
  policies its table has. On writable connections, Nautilus asks PostgreSQL
  to rewrite the declared expressions before comparing them. It creates each
  policy on a temporary copy of the table and rolls back the transaction.
  Down migrations restore the previous policies, and `db pull`
  writes them, with `@@rls(false)` for a table that has policies and
  row-level security off. `@@policy` is rejected on MySQL and SQLite, on a
  model without `@@rls`, on a `view`, an `@@external` or an `@@ignore` model,
  twice with the same name, with `using:` on `for: Insert` and with `check:`
  on `for: Select` or `for: Delete`; with `@@rls(false)` it is a warning.

  For crates that read the schema: `nautilus_schema::ast::ModelAttribute` has a
  new variant, `Policy`, and `nautilus_schema::ir::ModelIr` a new field,
  `policies` (`PolicyIr`). In `nautilus-migrate`, `Change` has three new
  variants, `PolicyAdded`, `PolicyDropped` and `PolicyChanged`, `LiveSchema`
  two new fields, `policies` and `policy_expressions`, and `SchemaInspector`
  a new method, `with_target_policies`.

- **Privileges.** On PostgreSQL, the datasource's `roles = [anon,
  authenticated]` lists the roles whose table privileges belong to the schema,
  and `@@grant([Select, Insert], to: [authenticated])` gives them privileges on
  a model's table, or on some of its columns with `fields: [title, body]`
  (`Select`, `Insert`, `Update`, `Delete`, `Truncate`, `References`,
  `Trigger`, `Maintain` and `All`; columns take `Select`, `Insert`, `Update`,
  `References` and `All`). On every managed table the listed roles then have
  exactly the declared privileges: `db push` and `migrate` grant the missing
  ones and revoke the others, including what default privileges hand out to a
  new table (Supabase gives `anon` and `authenticated` everything), so a model
  without `@@grant` gives them nothing. Revoking, a grant option included,
  counts as destructive and asks for confirmation (`--accept-data-loss`).
  Privileges are compared as PostgreSQL applies them, so a column privilege
  the role holds on the whole table is not a difference. A role with `Insert`
  gets `USAGE` on the sequences of the table's `autoincrement()` columns, a
  role with any privilege gets `USAGE` on the table's schema when it lacks it
  (never revoked), and the join table of an implicit many-to-many gives each
  role the table privileges both sides give it. Roles not in the list are never
  touched, and without `roles` nothing changes. A listed role that does not
  exist, or owns one of the tables, stops `db push` and `db pull`. Down
  migrations restore the previous privileges, and `db pull` reads the `roles`
  of the schema it rewrites and writes their `@@grant`s. `roles` and `@@grant`
  are rejected on MySQL and SQLite, and `@@grant` without `roles`, with a role
  `roles` does not list, and on a `view`, an `@@external` or an `@@ignore`
  model.

  For crates that read the schema: `nautilus_schema::ast::ModelAttribute` has a
  new variant, `Grant` (`GrantAttribute`, `GrantPrivilege`, `Privilege`), the
  roles of `@@policy` and `@@grant` are `RoleName`s,
  `nautilus_schema::ir::ModelIr` has a new field, `grants` (`GrantIr`), and
  `DatasourceIr` a new field, `roles`. In `nautilus-migrate`, `Change` has two
  new variants, `PrivilegesChanged` and `SchemaUsageGranted`, `LiveSchema` a
  new field, `privileges` (`LivePrivileges`, `TablePrivileges`,
  `SequencePrivileges`, `RolePrivileges`, `PgPrivilege`), and
  `SchemaInspector` a new method, `with_roles`.

- **Functions and procedures.** On PostgreSQL, a `function` or `procedure`
  block declares a routine. Its attributes go above it: `#[language(sql)]`
  (required), `#[volatility(Stable)]`, `#[security(Definer)]`, `#[strict]`,
  `#[search_path("")]`, `#[schema("app")]` and `#[execute(to: [roles])]`. Its
  signature uses the field types: `Post[]` as a return type is `SETOF`, and
  `Trigger` and `Void` are return types. A default is a literal or
  `dbgenerated(...)`, and any other type is written as a SQL string. The body
  is the string inside the braces, usually a new `"""` string: raw, multi-line,
  with its shared indentation removed. `db push` and `migrate` create the
  routines with `PUBLIC` losing `EXECUTE`, and give it to the `#[execute]`
  roles. A changed body, default or attribute is applied with
  `CREATE OR REPLACE`. A new kind, return type or argument name, or a removed
  default, is applied by dropping and creating the routine again, and the grants
  of roles outside `roles` are restored. A declared name owns every overload in
  its schema, and the undeclared overloads are dropped. With
  `manage_functions = true` in the datasource, any other routine outside an
  extension is dropped, which asks for confirmation (`--accept-data-loss`), as
  revoking `EXECUTE` does. Signatures are compared as PostgreSQL spells them:
  each one is created once as a temporary routine inside a transaction that is
  rolled back. Bodies are compared without their layout. A routine that a
  default, check, index predicate or policy calls is created before the tables,
  and one that uses a row type after them. Down migrations restore the previous
  definition and grants. `db pull` writes the routines, or a comment with the
  reason for one the language cannot declare (OUT or VARIADIC arguments, a
  SQL-standard body, other settings), and keeps `manage_functions`. `db reset`
  drops them. MySQL and SQLite reject routines. The language server completes
  attributes, their values, types and the datasource's roles and schemas, and
  shows hovers and outline entries for routines, arguments and attributes.

  For crates that read the schema: `nautilus_schema::ast::Declaration` has a
  new variant, `Function` (`FunctionDecl`, `FunctionAttribute`,
  `FunctionParam`, `SignatureType`, `RoutineKind`, `Volatility`, `Security`),
  `TokenKind` a new variant, `Hash`, and `nautilus_schema::ir::SchemaIr` a new
  field, `functions` (`FunctionIr`, `FunctionArgIr`, `FunctionTypeIr`).
  `DatasourceIr` has a new field, `manage_functions`. `schema_string_literal`
  and `multiline_string_literal` are new. `CompletionKind` has two new
  variants, `FunctionAttribute` and `Value`, and `DocumentSymbolKind` three,
  `Function`, `Procedure` and `Argument`. In `nautilus-migrate`, `Change` has
  four new variants: `FunctionCreated`, `FunctionReplaced`, `FunctionDropped`
  and `FunctionPrivilegesChanged`. `LiveSchema` has four new fields:
  `functions` (`LiveFunction`, `LiveFunctionArg`), `function_signatures`
  (`ProbedSignature`), `manage_functions` and `routine_defaults`
  (`RoutineDefault`). `RoutineRef` and
  `normalize_body` are new, and so is `SchemaInspector::with_target_functions`.

- **Triggers.** On PostgreSQL, `@@trigger("name", before: [Insert, Update],
  execute: touch_updated_at)` declares a trigger on a model's table: `before:`
  or `after:` with the events (`Insert`, `Update`, `Delete`, `Truncate`),
  `of: [fields]` for updates of some columns, `each: Row|Statement` (default
  `Row`), `when: "…"` as SQL text with the database's column names,
  `args: ["…"]` for `TG_ARGV` and `enabled: false` for a trigger turned off.
  `execute:` names a `function … () Trigger` block of the schema, or a function
  the schema does not declare as a string (`"extensions.moddatetime"`). A
  declared trigger owns the table's trigger of its name: `db push` and
  `migrate` create it after every table, column and function of the plan, drop
  and create it again when its definition changes, before columns are dropped
  or change type, and turn it back on when it was turned off by hand. Turning
  it off counts as destructive and asks for confirmation
  (`--accept-data-loss`). Other triggers are left alone, and so is the trigger
  of a removed `@@trigger`. With `manage_triggers = true` in the datasource,
  the managed tables hold exactly the declared triggers and the others are
  dropped, which asks for confirmation too; the internal triggers of foreign
  keys never count. PostgreSQL rewrites stored conditions, so the declared ones
  are rewritten the same way before the comparison, on a temporary copy of the
  table inside a transaction that is rolled back. Down migrations restore the
  previous triggers and their state. `db pull` writes the triggers, with a
  comment and the reason for one the language cannot declare (constraint
  triggers, transition tables, triggers that fire in replica sessions), and
  keeps `manage_triggers`. MySQL and SQLite reject `@@trigger`, and so do
  views, `@@external` and `@@ignore` models. The language server completes the
  arguments, events, fields and trigger functions, and goes to, finds and
  renames the functions that `execute:` names.

  For crates that read the schema: `nautilus_schema::ast::ModelAttribute` has a
  new variant, `Trigger` (`TriggerAttribute`, `TriggerTiming`, `TriggerEvent`,
  `TriggerEventName`, `TriggerLevel`, `TriggerFunctionRef`, `TriggerText`),
  `nautilus_schema::ir::ModelIr` a new field, `triggers` (`TriggerIr`,
  `TriggerFunctionIr`), `DatasourceIr` a new field, `manage_triggers`, and
  `nautilus_schema::analysis::Symbol` a new variant, `Function`. In
  `nautilus-migrate`, `Change` has three new variants, `TriggerAdded`,
  `TriggerDropped` and `TriggerChanged`, `LiveSchema` three new fields,
  `triggers` (`LiveTrigger`, `TriggerMode`), `trigger_conditions` and
  `manage_triggers`, and `SchemaInspector` a new method,
  `with_target_triggers`.

- **pg_cron jobs.** On PostgreSQL with `pg_cron` in the datasource
  `extensions`, a `job` block declares a job that the database runs on a
  schedule: `#[schedule("0 3 * * *")]` (required) and `#[active(false)]` for a
  paused job go above it, the name is an identifier or a string
  (`job "refresh-stats"`), and the body is the SQL command, as a string. A
  schedule is five cron fields, a macro such as `@daily`, or an interval of 1
  to 59 seconds (`"30 seconds"`); one that pg_cron would reject, or would take
  but never run (a value out of range, a range that runs backwards), is an
  error. A declared job owns the role's job of its name in the database
  Nautilus connects to: `db push` and `migrate` schedule it after everything
  else in the plan (`cron.schedule`), change its schedule or command, and pause
  or resume it as declared, so a job paused by hand runs again. The role's
  other jobs are left alone, and so is the job of a removed block. With
  `manage_jobs = true` in the datasource, the role's named jobs are exactly the
  declared ones, and the others are unscheduled, which asks for confirmation
  (`--accept-data-loss`). Jobs without a name, jobs of other roles and jobs
  that run in other databases are never touched, and a declared name that the
  role uses in another database stops `db push` and `migrate generate`. Down
  migrations restore the previous jobs. `db pull` writes the named jobs, with a
  comment for one the language cannot declare, and keeps `manage_jobs`.
  `db reset` and `db drop` leave the jobs alone. MySQL and SQLite reject
  `job`. The language server completes the attributes and schedules and shows
  hovers and outline entries for jobs.

  For crates that read the schema: `nautilus_schema::ast::Declaration` has a
  new variant, `Job` (`JobDecl`, `JobAttribute`), `nautilus_schema::ir::SchemaIr`
  a new field, `jobs` (`JobIr`), `DatasourceIr` a new field, `manage_jobs`, and
  `DocumentSymbolKind` a new variant, `Job`. `check_pg_cron_schedule` is new.
  In `nautilus-migrate`, `Change` has three new variants, `JobAdded`,
  `JobDropped` and `JobChanged`, and `LiveSchema` two new fields, `jobs`
  (`LiveJob`) and `manage_jobs`. `check_pg_cron_jobs` is new.

- **Functions and procedures in the generated clients.** Every `function` and
  `procedure` block gets a method on the client's `functions` and `procedures`
  (`$functions` and `$procedures` in TypeScript), also on a transaction's
  client, where the call runs inside the transaction:
  `client.functions.posts_by_mood(wanted=Mood.Grumpy)` in Python,
  `client.$functions.postsByMood({ wanted: Mood.Grumpy })` in TypeScript,
  `client.functions().postsByMood(Mood.Grumpy)` in Java and
  `client.functions().posts_by_mood(Mood::Grumpy).await?` in Rust. Python and
  TypeScript take the arguments by name; Java and Rust take those without a
  default in order and set the others in a `Consumer` (Java) or on the call
  before awaiting it (Rust). An argument left out takes its default, and every
  argument and result is nullable. A function returning a model's rows gives
  models, one returning a single row the model or nothing, and a value comes
  back as the client's type for a field of its type; a SQL type comes back as
  text. Routines with one name become one method with overloads where the
  language tells them apart (Python and TypeScript by argument names, Java by
  the types of the arguments without a default; Rust has none), and the new
  `#[client_name(name)]` gives a routine its own method name. Validation
  rejects two routines the generator's client cannot tell apart. Trigger
  functions have no method, and a routine that takes a table's row as an
  argument has none either, with a warning at generation. A procedure that
  runs `COMMIT` fails inside a transaction, as PostgreSQL decides. The Python,
  TypeScript and Java clients call through the engine's new
  `query.callFunction` and `query.callProcedure` methods; the Rust client runs
  the call in process.

  For crates that read the schema: `nautilus_schema::ast::FunctionAttribute`
  has a new variant, `ClientName`, and `nautilus_schema::ir::FunctionIr` a new
  field, `client_name`, with the methods `is_client_callable`,
  `client_method_name` and `required_args`. `FunctionTypeIr::postgres_type`,
  `FunctionTypeIr::is_array`, `FunctionTypeIr::java_erasure` and
  `ScalarType::postgres_signature_name` are new. In `nautilus-protocol`,
  `CallRoutineParams`, `QUERY_CALL_FUNCTION` and `QUERY_CALL_PROCEDURE`.

- **A function as the rows of a read.** A function that returns a model's rows
  can stand in for the model's table: `find_many`, `find_first`,
  `stream_many`, `count`, `aggregate`, `group_by` and `explain` take a
  `source`, the call not run, and their `where`, ordering, pagination, cursor,
  `include`, `select`, relation counts and aggregates apply to the function's
  rows: `client.post.find_many(source=client.functions.posts_by_mood.args(wanted=Mood.Happy), take=10)`
  in Python, `client.post.findMany({ source: client.$functions.postsByMood.args({ wanted: Mood.Happy }) })`
  in TypeScript, `client.post().findMany(a -> a.source(client.functions().postsByMood.args(Mood.Happy)))`
  in Java and `FindManyArgs { source: Some(client.functions().posts_by_mood(Mood::Happy).source()), ..Default::default() }`
  in Rust. `.args(...)` takes the call's arguments and picks the overload the
  same way, and is typed by the model, so another model's source is a type
  error in Python, TypeScript and Java; the engine refuses it too. In Rust a
  function that returns rows now always gives a call, awaited (or run with
  `exec()` in the sync client) as before; its reads with a source run on the
  embedded engine, and `stream_many` refuses one. A function that returns a
  single row reads as no row when it returns NULL. PostgreSQL only; the
  engine reads it from the new `source` argument of the reads, which an older
  engine refuses.

  For crates that build queries: `nautilus_core::Select` and
  `nautilus_core::FindManyArgs` have a new field, `source`
  (`nautilus_core::FunctionSource`, with `FunctionParam`), so a struct literal
  of `Select` must set it; `SelectBuilder::from_function` and
  `function_source_to_protocol_json` are new, and the MySQL and SQLite dialects
  refuse a select with a source. In `nautilus-protocol`, `FunctionSourceArgs`
  is new. In `nautilus-engine`, `QueryArgs` has a new field, `source`
  (`SourceSpec`).

### Changed

- On MySQL, an index replaced by one with the same name (new direction,
  reordered columns, another type) is now changed with one
  `ALTER TABLE … DROP INDEX x, ADD INDEX x (…)`, and the plan shows only the
  addition. When a foreign key needed the old index, the plan used to keep it
  and the `CREATE INDEX` failed with `Duplicate key name`; MySQL refuses a
  separate `DROP INDEX` of such an index.

### Fixed

- `db pull` no longer panics on a foreign key into a table it did not inspect
  (another schema, or one left out of `schemas`).
- Without a `schemas` list, the PostgreSQL inspector kept no schema on the
  target of a foreign key, so a key into `auth.users` looked like one into the
  inspected schema's `users` and the diff could not tell them apart.
- The CLI now prints the schema's validation warnings, such as a field with
  both `@updatedAt` and `@default` or a `@@policy` under `@@rls(false)`, as
  `file:line:column: message`. They used to show only in the editor. `db push`,
  `db status`, `db reset`, `db drop` and the `migrate` commands print them after
  parsing the schema, and `generate` and `validate` print them too. The client
  generation that follows `db push` does not repeat them.
- Two `@@index` without `map:` on the same set of fields share their generated
  name, which holds only the sorted column names, so the second was never
  created and every `db push` proposed it again. That is now a validation error
  asking for `map:` on one of them whenever the two are different indexes:
  fields in another order, another `type:`, `where:` or index parameters. The
  check used to cover only indexes that differed in `sort:` or `nulls:`.
- The error asking a model to declare `@@schema` no longer has a run of spaces
  in the middle.
- On PostgreSQL, the inspector read columns and primary keys from
  `information_schema`, which hides them for a table the connected role holds
  no privilege on, and the primary key even when the role can `SELECT` from
  it. `db push` then proposed adding every column and the primary key of such
  a table. They are now read from the system catalogs, so the plan matches the
  table, and a change the role may not make fails with PostgreSQL's own error.
- When the role could use no schema on its `search_path`, the PostgreSQL
  inspector read `public` instead. Unqualified `DROP … IF EXISTS` statements
  then found nothing, and `db push` reported them applied while the tables
  stayed. This is now an error naming the role and its `search_path`.

  For crates that read the schema: `nautilus_schema::ValidatedSchema` has a new
  field, `warnings`. In `nautilus-codegen`,
  `generate_command_without_schema_warnings` is new.

- On MySQL, omitting a required field with no default now reports a
  `NOT NULL` violation (protocol error `3008`).
- Over a read-only PostgreSQL connection, Nautilus compares `USING` and
  `WITH CHECK` against expressions from the catalog. It recognizes equivalent
  forms with inferred scalar subquery aliases or implicit casts of string
  literals in text comparisons and `IN` lists.
- PostgreSQL migrations can change the type of a column named by an unchanged
  ordinary `UPDATE OF` trigger. The migration and its rollback preserve the
  trigger's identity, comment and firing mode.
- PostgreSQL migrations can recreate a function used by a column default.
  The plan temporarily detaches dependent defaults on retained columns and
  reattaches them in the same transaction. Rollback restores the original
  default expressions.

## Version 2.0.0

### ⚠️ Breaking — how generated clients find the engine

Python clients no longer download an engine. The download pointed at
`github.com/nautilus-orm/nautilus`, an organisation this project does not own,
fetched a fixed `v0.1.0` asset and checked no checksum, so whoever registered
that name could have had their binary run by every Python client without a
`nautilus` on `PATH`. **Regenerate Python clients** to drop that code. The
binary comes from `pip install nautilus-orm`, as before.

The Python, JavaScript and Java clients also stopped running a
`target/{debug,release}/nautilus` found in the schema's directory, any of its
ancestors or the working directory before looking at `PATH`; Java additionally
ran a `nautilus` file sitting directly in any of those directories. A parent
directory could therefore choose the binary. The lookup is now
`NautilusOptions.enginePath` (Java), `NAUTILUS_ENGINE_PATH`, then `PATH`; the
`target/` search is kept for working on Nautilus itself and only runs with
`NAUTILUS_DEV_ENGINE=1`.

The clients only start the engine as `nautilus engine serve`. They no longer
look for the standalone `nautilus-engine` binary, and an `enginePath` or
`NAUTILUS_ENGINE_PATH` that names it fails to start: point it at `nautilus`.
The release no longer ships `nautilus-orm-engine` archives, installers or MSI;
`cargo install nautilus-orm-engine` still builds that binary for running the
engine by hand.

### ⚠️ Breaking — client request timeouts

Every client now waits 30 seconds for an engine response and cancels the
request with `request.cancel` when that runs out, so the engine stops working on
it. The JavaScript client used to wait forever for anything but a stream. The
limit is configurable: `rpc_timeout` (seconds, `None` to wait) in Python,
`rpcTimeoutMs` (`null` to wait) in JavaScript and `NautilusOptions.rpcTimeoutMs`
(`0` to wait) in Java.

### ⚠️ Breaking — names containing `__`

A table or column whose name contains `__` now works. Queries used to carry a
column as one `table__column` string and split it again at the first `__`, so
on a model mapped to `app__accounts` every filtered read, include, ordering,
cursor, `groupBy` and nested `connect` failed with
`no such column: app.accounts__email`, and ordering or deduplicating on a column
mapped to `home__city` looked for a column `city` of a table `home`. Rows still
come back under `table__column` keys (`app__accounts__home__city`), which
generated clients look up whole.

The engine no longer strips a `Model__` prefix from the names in `orderBy`,
`distinct`, `select`, `cursor` and `nearest.field`: they are field names, as
the generated clients always sent them, and a field whose own name contains
`__` is no longer cut short.

For crates that depend on Nautilus directly, a column reference is a
`ColumnRef { table, name }` instead of a `"table__column"` string:

- `Expr::Column` holds a `ColumnRef`; `Expr::column(name)` is a bare name and
  `Expr::qualified_column(table, name)` a qualified one.
- `OrderBy::column`, `Select::distinct` and `PartitionWindow::partition_by` are
  `ColumnRef`s, and `OrderBy::new` / `asc` / `desc` and the `SelectBuilder`
  `order_by*` and `distinct` methods take them.
- `build_cursor_predicate` takes `(key, ColumnRef)` pairs.
- `Column::column_ref` is new and `OrderField::order_key` becomes
  `OrderField::column_ref`.
- `FindManyArgs::distinct`, `select`, `cursor` and `nearest.field` take field
  names only.

Regenerate Rust clients.

### ⚠️ Breaking — Rust 1.94 and SQLx 0.9

The crates need Rust 1.94, use the 2024 edition and are built on SQLx 0.9.1.
What changes for a running application:

- **MySQL passwords over RSA.** A MySQL server asks for the password
  RSA-encrypted when `caching_sha2_password` has to do a full authentication
  (the first login after a restart, or after `FLUSH PRIVILEGES`) or the user
  has `sha256_password`, and the connection is not TLS. Nautilus no longer
  includes the RSA code, whose `rsa` crate has an unfixed advisory, and says to
  connect over TLS instead: enable TLS on the server and add
  `ssl-mode=required` to the URL. Connections that already use TLS, and users
  with `mysql_native_password`, are not affected.
- **MySQL connection collation.** Connections send `SET NAMES utf8mb4` and get
  the server's default collation (`utf8mb4_0900_ai_ci` on MySQL 8) instead of
  `utf8mb4_general_ci`. Columns keep their own collation; to compare literals
  and parameters as before, add `collation=utf8mb4_general_ci` to the URL.
- **PostgreSQL `hostaddr`.** `hostaddr` and `PGHOSTADDR` now behave as in
  `libpq`: they skip DNS, while `host` still names the server for TLS.

### ⚠️ Breaking — `time` instead of chrono

chrono is unmaintained (RUSTSEC-2026-0543), so dates and times are `time` 0.3
types: `Value::DateTime` and the `DateTime` fields of generated Rust clients
hold a `time::PrimitiveDateTime`, and `Migration::created_at` and
`MigrationRecord::applied_at` an `OffsetDateTime`. A `PrimitiveDateTime` has no
`FromStr`; build one with `time::macros::datetime!` or read text with
`nautilus_core::parse_datetime`, and print it as Nautilus does with
`nautilus_core::IsoDateTime`. Regenerate Rust clients, whose `Cargo.toml` now
depends on `time`.

The text on the wire and in the database is unchanged: the engine writes and
accepts the same spellings as before. Two values chrono could hold no longer
exist: a leap second (`23:59:60`) is rejected, and so is a year outside
-9999..=9999, which a PostgreSQL `timestamp` can store but now fails to decode.

For crates that depend on Nautilus directly:

- TLS is a feature of `nautilus-orm-connector`, `nautilus-orm-migrate`,
  `nautilus-orm-engine` and `nautilus-orm`: `tls-rustls` (default, with the
  Mozilla roots) or `tls-native-tls`. The connector used to have TLS only when
  another crate in the build happened to enable it.
- `SqlxErrorKind` has a `DuplicateObject` variant, for creating a table, index,
  type or schema that already exists.

### ⚠️ Breaking — deprecated APIs removed

For crates that depend on Nautilus directly:

- The `EngineState` fields `schema`, `dialect`, `client` and `transactions` are
  private. Read the first three through `EngineState::schema()`, `dialect()`
  and `client()`; open and close transactions through `begin_transaction`,
  `commit_transaction`, `rollback_transaction` and
  `register_external_transaction` / `unregister_external_transaction`.
- `ScalarType::rust_type` is gone. The Rust type of a field belongs to the Rust
  generator: use `nautilus_codegen::type_helpers::field_to_rust_type`.

Generated clients already used the accessors and need no change.

### ⚠️ Breaking — typed engine errors

For crates that depend on Nautilus directly:

- `EngineState::new`, `new_with_pool_options`, `new_with_engine_pool_options`,
  `run_engine`, `run_engine_with_schema_resolution`, `run_engine_from_cli`,
  `resolve_schema_path_arg` and `transport::run_request_loop` return
  `nautilus_engine::EngineError` instead of `Box<dyn std::error::Error>`. It is
  `Send + Sync`, so `?` still converts it into `anyhow::Error` or a boxed
  error, and its variants tell the failures apart: `SchemaNotFound`,
  `SchemaRead`, `InvalidSchema`, `MissingDatasource`, `UnsupportedProvider`,
  `DatabaseUrl`, `Connector`, `Migration`, `Io` and `InvalidArguments`. The
  enum is `#[non_exhaustive]`.
- `DatabaseClient::execute_raw` and `EngineState::execute_ddl_sql` return
  `nautilus_connector::ConnectorError`, whose `sqlx_kind()` classifies the
  failure.

A schema path that cannot be read is now reported with the path (`could not
read the schema at …`), and the OS error as its cause. The standalone
`nautilus-engine` binary prints its startup error as text rather than as a Rust
debug value. When reading stdin fails, the engine now exits with that error
instead of exiting successfully.

### ⚠️ Breaking — the generated Rust crate

A generated Rust client now builds outside the Nautilus repository. Its
`Cargo.toml` used `path` dependencies on `crates/…` of the nearest Cargo
workspace, which exist only in this repository. Nor could the crate join a
user's workspace: the default mode added a member without writing a
`Cargo.toml` for it, and `--standalone` wrote one that declared a `[workspace]`
of its own, which Cargo rejects in a member (`multiple workspace roots found`).

- Every generation writes the `Cargo.toml`. It depends on `nautilus-orm-core`,
  `-connector`, `-dialect`, `-engine`, `-protocol`, `-schema` and
  `nautilus-events-macros` from crates.io at the generator's version, and uses
  the 2024 edition.
- By default the crate joins the workspace that contains the output directory,
  as a `members` entry relative to the workspace root. The entry used to be an
  absolute path when `--schema` was relative, and kept any `..` of the output
  path. When no workspace contains the crate, the command now warns and leaves
  the crate on its own instead of failing; with `--install` that is still an
  error.
- `--standalone` makes the crate its own workspace root: it declares
  `[workspace]` and is never added to another workspace.
- A crate that compiled the sources of the default mode through a manifest of
  its own (`[lib] path = …`) can depend on the generated crate instead.

To build a client against a Nautilus checkout, patch those crates with
`[patch.crates-io]` (see the codegen README). Regenerate Rust clients.

### ⚠️ Breaking — date, time, interval, network and narrow numeric types

Eight scalar types join the schema language:

| Type         | PostgreSQL    | MySQL         | SQLite         | Python                     | JavaScript | Java                   | Rust                      |
| ------------ | ------------- | ------------- | -------------- | -------------------------- | ---------- | ---------------------- | ------------------------- |
| `SmallInt`   | `SMALLINT`    | `SMALLINT`    | `SMALLINT`     | `int`                      | `number`   | `Short`                | `i16`                     |
| `Float4`     | `FLOAT4`      | `FLOAT`       | `FLOAT4`       | `float`                    | `number`   | `Float`                | `f32`                     |
| `DateTimeTz` | `TIMESTAMPTZ` | `DATETIME(6)` | `TIMESTAMPTZ`  | `datetime` (aware)         | `Date`     | `OffsetDateTime`       | `time::OffsetDateTime`    |
| `Date`       | `DATE`        | `DATE`        | `DATE`         | `datetime.date`            | `string`   | `LocalDate`            | `time::Date`              |
| `Time`       | `TIME`        | `TIME(6)`     | `TIME`         | `datetime.time`            | `string`   | `LocalTime`            | `time::Time`              |
| `Interval`   | `INTERVAL`    | —             | —              | `Interval`                 | `Interval` | `JsonSupport.Interval` | `nautilus_core::Interval` |
| `Inet`       | `INET`        | —             | —              | `IPv4Interface`/`IPv6Interface` | `string` | `String`             | `nautilus_core::Inet`     |
| `Cidr`       | `CIDR`        | —             | —              | `IPv4Network`/`IPv6Network` | `string`  | `String`               | `nautilus_core::Cidr`     |

- **`DateTimeTz`** is an instant. On PostgreSQL the column is a `timestamptz`,
  which stores the instant whatever offset it was written with; the engine
  accepts any RFC 3339 offset and answers in UTC (`…Z`). MySQL has no zoned
  timestamp, so there the column is a `DATETIME(6)` holding UTC and `db pull`
  reads it back as `DateTime`. `DateTime` itself is unchanged: a `timestamp`
  without time zone. `@default(now())` and `@updatedAt` accept both.
- **`Date` and `Time`** travel as `YYYY-MM-DD` and `HH:MM:SS[.ffffff]`. The
  JavaScript client keeps them as that text: a `Date` would put the calendar day
  in the reader's time zone. A full timestamp is not accepted for a `Date`.
- **`Interval`** keeps months, days and microseconds apart, as PostgreSQL does,
  because one month is not thirty days. It travels as the ISO 8601 duration
  PostgreSQL prints (`P1Y2M3DT4H5M6.5S`). Each client has an `Interval` class
  that reads and writes that text; the Python one also takes a `timedelta` and
  converts to one when it has no months, the Java one takes a `Duration` or a
  `Period`, and the JavaScript one holds the microseconds as a `bigint`.
- **`Float4`** values are bound as 32-bit floats, so `where: { ratio: 0.1 }`
  finds the `0.1` that was written to a `real` or MySQL `FLOAT` column (as a
  64-bit parameter it compared against `0.10000000149011612` and matched
  nothing), and they come back in the digits they were written with.
- **`Inet` and `Cidr`** are the text PostgreSQL prints (`192.168.1.5/24`,
  `::1`, `10.0.0.0/8`) and take equality, `in` and `notIn` filters.
- The engine rejects a malformed value of these types with an error that names
  the expected spelling, and an out-of-range `SmallInt` or `Float4`, instead of
  passing it to the database. The elements of a `@store(json)` list are checked
  the same way.
- `Interval`, `Inet` and `Cidr` are PostgreSQL only. `Date`, `Time`, `Interval`,
  `Inet` and `Cidr` take a string `@default`, which the database parses.

What changes for existing schemas and code:

- The eight names are reserved: a model, enum or composite type called `Date`,
  `Time`, `Interval`, `Inet`, `Cidr`, `SmallInt`, `Float4` or `DateTimeTz` is
  now an error (`'Date' is a built-in scalar type and cannot name a model`).
  The check covers every built-in scalar name: a declaration named `String`
  could never be referenced either. Rename it.
- `db pull` reads `smallint`, `real`/`float4`, `timestamptz`, `date`, `time`,
  `interval`, `inet` and `cidr` columns as the new types. They used to become
  `Int`, `Float` and `DateTime`, so the next `db push` proposed turning a
  `smallint` into an `integer`, a `real` into a `double precision` and a
  `timestamptz` into a `timestamp`; `date`, `time`, `interval`, `inet` and
  `cidr` columns were marked `@ignore`. Pull again, or change those fields by
  hand, before the next push.
- Raw queries (`rawQuery`, and decoding through `nautilus-orm-connector`)
  return a PostgreSQL, MySQL or SQLite `date` as `2026-01-02` instead of
  `2026-01-02T00:00:00Z`, a `timestamptz` as a `Value::DateTimeTz`, a `time` as
  a `Value::Time`, a `real` as a `Value::F32`, and an `interval`, `inet` or
  `cidr` instead of failing to decode it.
- For crates that depend on Nautilus directly: `Value` has the variants `F32`,
  `DateTimeTz`, `Date`, `Time` and `Interval`; `ScalarType` and `FieldType`
  have `SmallInt`, `Float4`, `DateTimeTz`, `Date`, `Time`, `Interval`, `Inet`
  and `Cidr`. `From<f32> for Value` now gives `Value::F32` (it gave a
  `Value::F64`), and `Value::float4_list` builds a `real[]` list, since a
  `Vec<f32>` stays a pgvector `Value::Vector`. `nautilus_core` exports
  `Interval`, `Inet`, `Cidr`, `parse_date`, `parse_time`, `parse_datetime_tz`
  and `utc_wall_time`.

Regenerate clients to use the new types; Python clients also export `Interval`
from the package root, JavaScript clients from `index.js`.

### ⚠️ Breaking — results are written once

The engine now serializes a result once, straight into the bytes it writes on
stdout. It used to serialize the rows, check that text by parsing it, copy it
into the `{"data":…}` wrapper and parse that again, and its writer copied the
whole line once more; `findFirstOrThrow` and `findUniqueOrThrow` also parsed
their own result to see whether it was empty. Clients receive the same bytes
as before, sooner: on SQLite a `findMany` of 4,000 rows with 2 KB of text each
(10 MB) now answers in 52 ms instead of 63, and one of 20,000 short rows in
111 ms instead of 117.

For crates that depend on Nautilus directly:

- `RpcResponse::result` is an `Option<ResultJson>`, the JSON text of the
  result: read it with `as_bytes()`, for example
  `serde_json::from_slice(result.as_bytes())` where
  `serde_json::from_str(result.get())` was used. `wire::ok` and
  `wire::ok_partial` take a `ResultJson`; `ResultJson::from_serialized` wraps
  the bytes a serializer wrote, without checking them.
- `RpcResponse` no longer implements `Serialize`, because a serializer would
  have to parse the result again: `RpcResponse::write_line` writes the
  response and its newline, and `write_head` / `write_tail` write what comes
  before and after the result for a writer that sends the result on its own.
  `Deserialize` is unchanged.
- `TransactionBatchResult::results` holds `ResultJson`s, and the type only
  implements `Deserialize`; `to_result_json` writes it.
- `handlers::EmbeddedResponse::Json` holds a `ResultJson`.
- `conversion::rows_to_raw_json` is replaced by `conversion::data_result`,
  which returns the whole `{"data":[…]}` result.

### ⚠️ Breaking — protocol version 2: rows name their columns once

Results used to repeat every column name on every row
(`{"data":[{"User__id":1,"User__email":"…"},…]}`), and every field name on
every child of an include. Protocol version 2 names the columns once and sends
each row as an array in that order; an include column says whether it holds
one child row or many, and how its children are laid out:

```json
{"columns":["User__id","User__email",{"name":"posts_json","many":true,"columns":["id","title"]}],
 "rows":[[1,"alice@example.com",[[1,"First"],[2,"Second"]]]]}
```

A `findMany` of short rows now sends half the bytes, one with includes about
two thirds; long text values leave less to save. The engine serializes rows
10% faster without includes and 44% faster with them, but on SQLite most of a
large read is spent in the database, so its time to answer barely moves. The
JavaScript client reads 20,000 rows in 76 ms instead of 83 and 200 authors with
100 posts each in 107 ms instead of 114; in the Python client building the
models dominated, and its time did not move.

- **Generated clients speak version 2.** The JavaScript and Java clients turn
  each result back into rows keyed by column name as the reply arrives; the
  Python client reads the rows into its models as they come (see "Python
  models are built straight from the rows"). The public API reads rows as
  before, `transaction_batch` results included.
  **Regenerate clients**, and keep `nautilus` at 2.0 or later: an older engine
  refuses the handshake with `Unsupported protocol version: 2, expected 1`.
- **The engine still speaks version 1.** A request carrying
  `protocolVersion: 1` is answered with the same bytes as before, and the
  handshake now answers with the version the client asked for, which is what
  1.x clients check, so a client generated by 1.x keeps working with this
  engine.
- Each request is answered in its own version, the operations of a
  `transaction.batch` included.

The [protocol README](crates/nautilus-protocol/README.md#rows) describes both
formats. For crates that depend on Nautilus directly:

- `PROTOCOL_VERSION` is 2; `MIN_PROTOCOL_VERSION` stays 1.
- `nautilus_protocol` adds `RowFormat` (which format a version writes),
  `RowSet`, `RowColumn` and `IncludeColumn`, and `RowSet::into_keyed`, which
  turns a row set into the objects version 1 writes.
- `HandshakeResult::protocol_version` is the version of the session, the
  client's own, instead of the engine's newest.
- `conversion::data_result` takes the `RowFormat` of the request after the
  rows: `data_result(&rows, RowFormat::for_version(version))`.

### ⚠️ Breaking — pages bind their offset

`skip` used to be written into the SQL (`LIMIT 20 OFFSET 40`), so every page of
a listing was a statement of its own: a new entry in the engine's plan cache,
which holds 1,024 and then evicts the least recently used, and a new prepared
statement on each connection, pushing others out of its statement cache. The
offset is now bound (`LIMIT 20 OFFSET $2`), and the pages of a listing share
one plan and one prepared statement. The limit stays in the text: page sizes
are few, and PostgreSQL would plan a statement with a bound limit on every
execution.

- **PostgreSQL binds offsets up to 1,000.** A prepared statement can switch to
  a generic plan after five executions, built as if the offset skipped a tenth
  of the rows, and keep it: after a few deep pages, a first page that reads 20
  index entries became a scan and a sort of the whole table, 0.05 ms → 63 ms on
  a million rows. A deeper offset is written into the text and the page runs as
  an unnamed statement, planned for its own offset and kept out of the
  statement cache; asking for the same deep page again costs one round trip
  more than before. MySQL and SQLite bind every offset.
- `skip: 0` runs the same statement as no `skip`.
- Walking 1,500 pages of 20 rows on one connection, with written-in offsets
  and bound ones: SQLite 830 → 772 ms, PostgreSQL 4.08 → 3.72 s, MySQL
  5.63 → 5.08 s; the plan cache
  ends with 2 plans instead of filling up and evicting 896. Asking for the same
  page again takes as long as before, except a PostgreSQL page past the first
  1,000 rows (0.94 → 1.18 ms).

For crates that depend on Nautilus directly:

- `nautilus_dialect::Sql` has a `persistent` field and is `#[non_exhaustive]`:
  build one with `Sql::new(text, params)` instead of a struct literal.
  `persistent` starts `true`; `false` runs the statement unnamed, and every
  executor of the connector, pooled or in a transaction, honours it. Generated
  Rust clients use `Sql::new`, so **regenerate them**.
- `Dialect::binds_offset(skip)` says whether a dialect binds an offset; the
  engine's plan cache skips a page whose offset is written into the text.

### ⚠️ Breaking — Python models are built straight from the rows

The Python client turned every row of a reply back into a dict keyed by column
name, looked each field up in it, and built the model with `Model(**fields)`,
so Pydantic validated again every value the engine had already typed. It now
reads each row by position into its model and does not validate it: values
JSON cannot carry (dates, decimals, UUIDs, enums, bytes, intervals, network
addresses, extension types) are decoded as before, and the rest become the
fields as they are. The models are the ones validation would build; the codegen
tests compare them field by field, value types included. On SQLite, 20,000 rows
take 124 ms instead of 171, 200 authors with 100 posts each 130 ms instead of
193, and 2,000 posts with their author 15 ms instead of 29. (Pydantic's
`model_construct` skips validation too, but walks every field in Python: it is
slower than validating.)

- **A NULL column now counts as set.** `model_fields_set` names every column a
  row was read with, and each relation it includes; a NULL column used to be
  left out, so `model_dump(exclude_unset=True)` now has it as `None`.
- **A value is no longer checked against its field's type.** The engine sends
  each column with its declared type, so this only shows where the declared
  type and the data disagree: a composite value is the object the engine sends,
  keyed by the schema's field names, where it used to be validated against its
  `TypedDict` (which failed when a field's name is not one lowercase word).
- **orjson, when installed.** Replies are parsed with `orjson` if the
  environment has it (`pip install "nautilus-orm[orjson]"`), and with `json`
  otherwise. It parses a 1.7 MB reply in 4.7 ms instead of 7.8, which is within
  the noise of a whole read.
- The private row helpers of the generated modules are replaced:
  `_<model>_from_wire`, `_<table>_from_row`, `_<model>_from_row` and
  `_hydrate_<model>_relation` by `_<model>_reader(columns)`,
  `_<model>_models(result)` and `_<model>_first(result)`, and `first_data_row`
  of `_internal/codec.py` by `models_of` / `first_model_of`. Inside the client a
  reply keeps its row set (`columns` and `rows`); `result_rows` in
  `_internal/protocol.py` keys its rows, as raw queries, `select`, `group_by` and
  `aggregate` return them. `transaction_batch` results are keyed as before.

### ⚠️ Breaking — list filters in the Rust client

The Rust side of the list filters and `push` (see Added):

- `Column<Vec<T>>::contains_elem`, `contains_all` and `overlaps` are now `has`,
  `has_every` and `has_some`, the names of the wire operators, and treat a list
  never written as empty, so `!tags.has(x)` matches it; `is_empty` and
  `is_not_empty` are new. `contained_by` stays, and has no wire form.
- The static column accessor of a list field (`Post::tags()`) is a
  `Column<Vec<T>>`. It was a `Column<T>` of the element type, which offered the
  element's operators against the whole list.
- A list field of `<Model>UpdateInput` is an `Option<ListUpdate<T>>`:
  `Some(list.into())` writes the list, `Some(ListUpdate::Push(elements))`
  appends to the stored one.
- `Column::with_array_element_type` names the PostgreSQL element type of a
  native array that binds its elements as another type (`int2`, `varchar`,
  `bpchar`); the generated accessors of `SmallInt[]`, `VarChar[]` and `Char[]`
  lists use it, since PostgreSQL has no `@>` between `smallint[]` and
  `integer[]`.

### ⚠️ Breaking — relation counts

What the relation counts (see Added) change for existing code:

- A field named `_count` is a schema error: rows carry the counts under that
  key, and `include` and `select` take it.
- A Java model with to-many relations has one more record component,
  `relationCount`, last, so its canonical constructor takes one more argument.
- A Rust model with to-many relations has a `_count: Option<{Model}RelationCount>`
  field, which a struct literal has to set.
- For crates that depend on Nautilus directly: `FindManyArgs`,
  `FindUniqueArgs` and `IncludeRelation` have a `count: RelationCounts` field,
  `Select` a `table_alias`, and the engine's `QueryArgs` and `IncludeNode` a
  `counts`.

### ⚠️ Breaking — `@omit`

What `@omit` and `omit` (see Added) change for existing code:

- TypeScript: the read and write methods of a delegate are generic in the
  `omit` they take (`findMany<const O extends UserOmitInput = {}>(…)`) and
  resolve to `UserOmitted<O>`, which without an `omit` has the fields of
  `UserModel`.
- For crates that depend on Nautilus directly: `FieldAttribute::Omit` and
  `FieldIr::is_omitted` in the schema crate; an `omit` on the engine's
  `QueryArgs` and `IncludeNode`, and an `omit: Option<Value>` on the protocol's
  `CreateParams`, `CreateManyParams`, `UpdateParams`, `DeleteParams` and
  `UpsertParams`, which struct literals have to set.

### ⚠️ Breaking — `createMany`

What rows with different fields and `skipDuplicates` (see Added) change for
existing code:

- A `createMany` row that names a relation field is refused. The relation used
  to be dropped without a word; nested writes go through `create`.
- A nested `createMany` takes only `data`. `skipDuplicates` there, which only
  the top-level `createMany` implements, used to be ignored.
- For crates that depend on Nautilus directly: an `Insert` holds its rows as
  `InsertValue`s (`Value`, or `Default` for SQL `DEFAULT`) and may name no
  column at all; `OnConflict::skip_duplicates()` has no target, which
  `InsertBuilder::build` accepts when the clause updates nothing;
  `Dialect::supports_default_in_values`; `CreateManyParams` has a
  `skip_duplicates` field, which struct literals have to set.

### ⚠️ Breaking — raw SQL

The raw SQL methods move from each model's delegate to the client (see Added):

- `raw_query` and `raw_stmt_query` of a Python delegate, `rawQuery` and
  `rawStmtQuery` of a TypeScript or Java delegate, and `raw_query` and
  `raw_stmt_query` of a Rust delegate are gone. A statement that returns rows
  becomes `client.query_raw(sql, *params)` (Python),
  ``client.$queryRaw`…` `` or `client.$queryRawUnsafe(sql, ...params)`
  (TypeScript), `client.queryRaw(sql, params...)` (Java) or
  `client.query_raw(sql, params)` (Rust); one that does not, such as DDL, is
  better run with `execute_raw` / `$executeRaw` / `executeRaw`, which answer
  with the count.
- The protocol's `query.rawQuery` and `query.rawStmtQuery` are replaced by
  `query.queryRaw` and `query.executeRaw`, which take the statement whole or in
  pieces, optional `params` and `paramTypes`, and refuse an unknown field.
  `RawQueryParams` and `RawStmtQueryParams` become `RawSqlParams`.
- For crates that depend on Nautilus directly: `execute_affected` is a method
  of the `Executor` trait instead of each executor's own, so an implementor of
  the trait writes it; `Dialect::numbers_placeholders`, `Dialect::render_raw`
  and `Sql::raw` are new.

### ⚠️ Breaking — query events and spans, for crates that use the engine

Only code that depends on the Nautilus crates directly is affected by the query
events and spans (see Added):

- `handlers::handle_request` takes a `Sender<transport::Outgoing>`, the lines
  the transport writes, instead of a `Sender<RpcResponse>`: the partial chunks
  of a streamed `findMany` arrive as `Outgoing::Response`
  (`Outgoing::into_response`), and query events as `Outgoing::Notification`.
- `RpcRequest` has a `trace_context` field (`traceContext` on the wire), which
  struct literals have to set.
- `observability::init` returns a `Telemetry`, whose `shutdown` sends the spans
  not exported yet; `run_engine` and `run_engine_with_schema_resolution` call it
  themselves. `observability::StatementTimer` is gone.

### ⚠️ Breaking — destructive commands against remote databases

`db drop` and `db reset` (including `--only-data`) require `--allow-remote`
for non-local PostgreSQL and MySQL connections. If a script already uses
`--force` against a remote database, add `--allow-remote` to opt in explicitly.

### ⚠️ Breaking — Python composite types use the schema's field names

The `TypedDict` of a composite type had snake_case keys, while the engine reads
and writes a composite's fields under their schema names: a camelCase field
such as `etaMinutes` was typed `eta_minutes`, so a value written as typed was
stored without it (NULL on PostgreSQL) and a value read back did not match its
type. The keys are now the schema's field names, as in the other inputs of
the Python client, and an optional field is `NotRequired`, so it may be left
out. Single-word and snake_case field names are unchanged.

### ⚠️ Breaking — `findUnique` takes only an equality

`findUnique` checked only which fields its `where` named, so an operator on a
unique field (`{ email: { contains: "x" } }`), `mode: "insensitive"` or a
`null` passed and returned whichever matching row came first. Each field of
the unique filter must now be a value to equal, bare or as `{ eq: value }`;
anything else is refused with `findUnique where '…' must be a value to equal`.
Use `findFirst` for those filters. The Rust client's `find_unique` checks the
same of its `Expr`: an `AND` of `column = value` over exactly the fields of
the primary key or of a unique constraint.

With `select`, `include` or `omit`, the Python, TypeScript and Java clients
ran `findUnique` as a `findFirst`, where no such check applied. They now send
those arguments to `query.findUnique`, which accepts them in a new optional
`args` object; an engine older than this release refuses that field, so
upgrade the engine with the clients.

### ⚠️ Breaking — relation includes use offset pagination

Python and TypeScript include types no longer offer `cursor` or `distinct`,
which the engine rejects inside an include. Rust removes the corresponding
fields and builder methods from `IncludeRelation`. Use `take` and `skip` to
page children within an include.

### ⚠️ Breaking — Python 3.11 minimum

The PyPI packages and generated Python clients require Python 3.11 or later.
Generated client types use `Never`, `Required`, and `NotRequired` from the
standard library's `typing` module.

### ⚠️ Breaking — enums sort by declaration

An enum now sorts in the order its variants are declared on every provider,
as it already did on PostgreSQL: in `orderBy`, cursor pages, `distinct`,
`groupBy`, `gt`, `gte`, `lt` and `lte`, `_min`, `_max` and `having`, and as a
field of a composite type. SQLite sorted and compared the label stored in the
column as text, so an `@map` label moved its variant. MySQL sorted an `ENUM`
column by declaration but compared its values, and took their `MIN` and `MAX`,
as text in the column's collation: `{ gt: "MEDIUM" }` matched by spelling, and
the pages of a cursor ordered by an enum returned earlier rows again without
end. On SQLite and MySQL a sort by an enum now ranks each value by its
position, which an index on the column does not serve; a range filter on an
enum becomes an `in` over the variants in range on every provider.
**Regenerate Rust clients**: their direct path sorts the same way. For crates
that depend on Nautilus directly, `Expr` has `Case` and `Integer` variants,
built by `Expr::label_rank` and `Expr::label_at` among others, and `Dialect`
has `orders_enums_by_declaration`.

### ⚠️ Breaking — the generator's `output` directory

A relative `output` is now read from the directory of the schema file that
declares the generator block, as an `import` is, instead of from the working
directory; so is the Rust crate's default `generated`. With
`--schema db/schema.nautilus` and `output = "../src"`, the client used to land
in a `src` beside the working directory, outside the project.

`nautilus generate` replaces the output directory whole, and it used to do so
whatever the directory held: with `output = "src"`, a hand-written `src/app.js`
was deleted without a warning. Every generation now leaves a
`.nautilus-generated` file in the directory, and a directory that is not empty
and has no such file is refused. **Delete the directory of a client generated
before 2.0 once** before generating it again.

### Added

- **Find references, rename, outline and folding in the editor.** The
  language server finds every mention of a model, enum, composite type, field
  or enum variant, across imported files: field types, `fields` and
  `references` in `@relation`, `@@id`, `@@unique`, `@@index` (its `where`
  too), `@check`, `@@check`, `@computed`, and enum values in defaults and
  `IN` lists. Go to definition now starts from any of those mentions, and the
  editor highlights the mentions of the name under the cursor.
  Rename edits every mention and keeps the database as it is: a model, view,
  composite type, field or variant without `@@map` / `@map` gets one holding
  its old name. Enums cannot be mapped, so renaming one renames its PostgreSQL
  type. A rename is refused while the schema has syntax errors, when the new
  name is not an identifier, is a built-in type or would make the schema
  invalid, and when it would move or swap the columns of the join table of an
  implicit many-to-many relation.
  The server also answers document symbols (the outline), workspace symbols
  for the schemas of the open files, and folding ranges for blocks,
  multi-line brackets, comment runs, consecutive imports and
  `// #region` … `// #endregion`.
  For crates that depend on Nautilus directly: `references`, `rename`,
  `prepare_rename_with_analysis`, `document_symbols` and `folding_ranges` in
  `nautilus_schema::analysis`.

- Generated Python, JavaScript and Java clients start a new engine on the next
  operation after a subprocess crash. They restore query listeners and report
  interrupted operations as failed without replaying them. Configure the startup
  handshake separately from the RPC timeout with `connect_timeout` (Python) or
  `connectTimeoutMs` (JavaScript and Java), and opt out of restart with
  `auto_restart` or `autoRestart`.

- **Migration baselines and history repair.** `migrate generate --baseline`
  writes an initial migration from the schema without connecting to the
  database. `migrate resolve --applied <migration>` records an existing
  schema or accepts an updated checksum after manual verification.
  `migrate resolve --rolled-back <migration>` removes a history entry after
  manual reversal. Both use the migration lock and execute no migration SQL.

- Enum variants support `@map("database label")`. Modeled queries, defaults,
  and generated clients use the schema variant name. `db pull` preserves
  PostgreSQL and MySQL labels that need a schema identifier through `@map`.

- **`nautilus update`.** The CLI only said that a newer version existed and
  linked the release page, and every channel updates with a different command.
  `nautilus update` recognises the channel that installed the running binary
  from its path and the files the channel leaves, and runs that channel's
  command with the version named exactly: pip (also pipx) with the interpreter
  of the environment, `uv pip` in an environment without pip, `npm install
  --global` with the install's prefix, `cargo install --root` with the recorded
  features, the release's installer script (checked against its SHA-256) for
  the same directory, or `brew upgrade`. `nautilus-lsp` is updated in the same
  run when the same channel installed it. A dependency of a project (in
  `package.json`, or a `pyproject.toml` managed by uv, Poetry or PDM) and the
  MSI get the command printed instead, and a binary no channel claims gets the
  command of each channel.

  It takes the latest release, or the version it is given (`nautilus update
  1.4.1`, older ones too), shows the channel and what it will run, and asks
  first: `--yes` skips the question and is needed without a terminal, `--check`
  only shows. It stops before changing anything when PyPI, npm or crates.io
  does not have the version yet. On Windows the running `nautilus.exe` (and the
  Python launcher and `nautilus-lsp.exe`) move aside before the package manager
  runs, with a copy left in their place, since pip would otherwise fail
  half-way, with the wrapper and the binary package at different versions, and
  npm would leave the old package behind; an update that fails or is killed
  leaves a working binary.
  The update-available notice now suggests `nautilus update`.
- The Python wrapper passes its interpreter to the binary in
  `NAUTILUS_PYTHON_EXECUTABLE`.
- **Case-insensitive filters.** A string filter takes `mode: "insensitive"`,
  which makes each of its operators (`equals`, `not`, `in`, `notIn`, `lt`,
  `lte`, `gt`, `gte`, `contains`, `startsWith`, `endsWith`, `like`) ignore case
  on every database by lowering both sides with `LOWER`; `"default"` compares
  as before. It is accepted on `String`, `Char`, `VarChar` and `Citext` fields
  and refused on any other, and works in relation filters, include filters,
  counts, mutations and `having` (on a grouped field or the `_min` / `_max` of
  a text field). The Python and TypeScript `StringFilter` have `mode`
  (TypeScript also gains `equals`); Java has an `…IgnoreCase` method beside
  each string operator (`emailEqualsIgnoreCase`, `nameContainsIgnoreCase`,
  …); Rust has `eq_ignore_case`, `contains_ignore_case`,
  `starts_with_ignore_case` and `ends_with_ignore_case` on `Column<String>`,
  and `Expr::lower` for the other comparisons. SQLite's `LOWER` folds ASCII
  letters only. The `findMany` plan cache keeps these filters apart from the
  case-sensitive ones.
- **List filters and `push`.** A list field was refused in a `where` ("does not
  support where filters") and could only be written whole. It now takes `has`
  (an element), `hasEvery` and `hasSome` (lists of elements) and `isEmpty`,
  also in relation filters, include filters, counts and mutations, and an
  update takes `{"set": [...]}` or `{"push": element}` / `{"push": [...]}`.
  `push` appends in the database, to the list the row holds when the statement
  runs (`list || $1` on PostgreSQL, `JSON_MERGE_PRESERVE` on MySQL, one
  `json_insert` at `$[#]` per element on SQLite), so concurrent pushes all
  land. A list never written is NULL in the database and every client reads it
  as empty, and the operators treat it so: `isEmpty` holds for it, `has` does
  not and its `NOT` does, and a push makes it the elements pushed. On
  PostgreSQL the filters are `@>` and `&&` on the native array, which a GIN
  index serves; on SQLite and MySQL a list is the JSON array the client wrote,
  so its elements compare as JSON values, in the spelling they were written in.
  Lists of enums and of every scalar except `Json`, `Jsonb`, `Xml`, `Bytes`,
  `Hstore`, vectors and the spatial types take the element filters and `push`;
  the others take only `isEmpty`. Python has a `<Type>ListFilter` (`has`,
  `has_every`, `has_some`, `is_empty`) and a `<Type>ListUpdate` (`set`, `push`)
  for each element type a model's lists use; TypeScript `ListFilter<T>` and
  `ListUpdate<T>`; Java `tagsHas`, `tagsHasEvery`, `tagsHasSome`, `tagsIsEmpty`
  and `tagsPush` (an element or a list); Rust the `Column<Vec<T>>` methods and
  `ListUpdate` above. MySQL renders `hasSome` as one `JSON_CONTAINS` per
  element, which also works where `JSON_OVERLAPS` is missing (MySQL before
  8.0.17, MariaDB before 10.9), and `MysqlDialect` now renders
  `BinaryOp::ArrayOverlaps` against a bound array instead of refusing it.
- **Relation counts.** A read can return how many children each row has in a
  to-many relation without loading them: `include: {"_count": true}` counts
  every to-many relation, `{"_count": {"select": {"posts": true, "comments":
  {"where": {...}}}}}` the ones named, the second only the comments the filter
  keeps. Each row then has a `_count` column holding an object such as
  `{"posts": 3, "comments": 1}`, keyed by relation name as the schema spells
  it. `_count` also goes in `select`, beside the fields projected (alone, it
  projects the primary key and the counts), and in the `include` of an
  included relation, whose rows carry their own counts. `orderBy` takes
  `{"posts": {"_count": "desc"}}`, at the top level and in an include. A read
  stays one statement: each count is a correlated `SELECT COUNT(*)` gathered
  into one JSON object (`json_build_object` on PostgreSQL, `JSON_OBJECT` on
  MySQL, `json_object` on SQLite), computed only for the rows the read
  returns, and an index on the child's foreign key serves it; ordering by a
  count computes it for every row. One-to-many relations, implicit
  many-to-many relations and self relations are counted; a to-one relation is
  refused. Python models have `relation_count` (a `{Model}RelationCount`, the
  counts under the Python names), TypeScript models and Rust structs `_count`,
  Java records `relationCount()`, beside `relationCount(...)` in the `Include`
  and `Select` builders and `posts(r -> r.count(SortOrder.DESC))` in
  `OrderBy`. In Rust, `FindManyArgs`, `FindUniqueArgs` and `IncludeRelation`
  take a `count` (`RelationCounts::All`, or the `RelationCount`s to count,
  each with an optional filter) and `OrderBy::by_relation_count` orders by
  one; such a read runs on the embedded engine, and a client in
  `EngineMode::Never` refuses it.
- **`@omit` and `omit`.** `password String @omit` leaves the field out of every
  result: reads, included rows at any depth, streamed chunks and the rows a
  write returns, for every client, since the engine applies it. A query brings
  it back with `omit: {"password": false}` or by naming it in `select`, and
  leaves any other field out with `omit: {"bio": true}`; reads, the `include`
  of a relation and the writes that return rows (`create`, `createMany`,
  `update`, `delete`, `upsert`) take `omit`. `select` and `omit` together are
  refused, and so is leaving out the primary key; `@omit` is a schema error on
  a relation field, on the primary key, beside `@ignore` and inside a composite
  type. A column an include or the `distinct` emulation of SQLite and MySQL
  needs as a key is still read, and dropped before the result is written; a
  write validates its `omit` before it runs. The `findMany` plan cache keys a
  read by the columns it projects, so reads with different `omit`s do not
  share a statement. Python models give an `@omit` field an `Optional` type,
  read an omitted field as `None` and leave it out of `model_fields_set`
  (an omitted list reads `None`, not `[]`); `{Model}OmitInput` types `omit`.
  TypeScript models mark an `@omit` field optional and `{Model}Omitted<O>`
  types a result by its literal `omit`: the fields it leaves out are gone, the
  `@omit` ones it brings back required. Java has `omit(o -> o.password(false))`
  on `FindManyArgs`, `UpdateArgs`, `DeleteArgs` and `UpsertArgs`, and `create`
  and `createMany` overloads that take one; an omitted field reads `null`, a
  list too. In Rust an `@omit` field is an `Option` on the model struct and
  `None` in every model result, in every `EngineMode`; the direct path does
  not select it, and a `find_*_select` projection reads it. The LSP completes
  and documents `@omit`.
- **`createMany`: rows that write different fields, and `skipDuplicates`.** The
  rows of a `createMany` had to write the same fields, apart from a `null` on a
  field with a function default; any other difference failed with `rows must
  use the same key set`. A row may now leave out fields the others write, and
  those take the column's default as in a `create`: PostgreSQL and MySQL write
  `DEFAULT` inside the row, and SQLite, which takes no `DEFAULT` in `VALUES`,
  writes each run of consecutive rows that leave out the same fields as a
  statement of its own. `skipDuplicates: true` leaves out the rows that collide
  with the primary key or a unique constraint, stored already or earlier in the
  same call, instead of failing; the count and the returned rows cover the rows
  inserted. PostgreSQL and SQLite use `ON CONFLICT DO NOTHING`, which catches
  nothing but uniqueness. MySQL uses `INSERT IGNORE`, which also writes a string
  cut to its column's length, a missing required field as `''` or `0`, and drops
  a row for its foreign key, reporting each as a warning: the engine reads
  `SHOW WARNINGS` after each statement and undoes the whole call, with the error
  MySQL would otherwise have raised, unless every row left out was a duplicate
  key and nothing else was reported. In a transaction of the caller's, a
  `createMany` of more than one statement (on MySQL also one that skips
  duplicates or returns rows) runs in a savepoint, so a failure halfway leaves
  none of its rows there.
  Clients: `skip_duplicates=True` in Python, `skipDuplicates: true` in
  TypeScript, `createManySkipDuplicates(...)` in Java (also with an `omit`),
  `create_many_skip_duplicates(...)` in Rust, which on MySQL runs on the
  embedded engine and fails with `EngineMode::Never`.
- **Raw SQL with bound values, and `executeRaw`.** `query_raw` and
  `execute_raw` (Python), `$queryRaw`, `$executeRaw`, `$queryRawUnsafe` and
  `$executeRawUnsafe` (TypeScript), `queryRaw` and `executeRaw` (Java) and
  `query_raw` and `execute_raw` (Rust) are methods of the client and of a
  transaction's client; `executeRaw` answers with how many rows the statement
  affected, and an `UPDATE` counts the rows it matched, also on MySQL. A
  JavaScript template literal, a Python 3.14 t-string and a `Sql` (composed
  with `sql`, `join` and `raw`) send the text around each value apart from the
  values, and the engine joins the pieces with its database's placeholders, so
  one statement runs on every provider. A string carries the database's own
  placeholders (`$1` on PostgreSQL, `?` on MySQL and SQLite); in TypeScript only
  the `Unsafe` methods take one. A date, time, datetime, decimal, UUID, bytes,
  interval or JavaScript `bigint` value is bound as its own type (`paramTypes`
  on the wire), so on PostgreSQL it compares with a column of that type, which
  a text parameter does not. Raw statements are not kept prepared, on any
  database.
- **Query events.** `$on('query', listener)` (TypeScript, which returns the
  function that removes it), `on_query` / `off_query` (Python, also as a
  decorator) and `onQuery` / `offQuery` (Java) call a listener with every
  statement the engine runs: the SQL with its placeholders, the bound values,
  the duration, the start, whether it succeeded, what the engine was doing, and
  the ids of the call and of its transaction. The first listener turns the
  reports on and the last one removed turns them off, so a client without
  listeners pays nothing, and a statement is reported before the reply of the
  call that ran it. Listeners can also be declared for the whole application:
  the module-level `on_query` / `off_query` of the Python package (also a
  decorator) serve every client of the process, connected before or after,
  and the event's `client` names the one that ran the statement; in Java a
  method marked `@OnQuery` that takes a `QueryEvent`, in a package of
  `eventPackages`, listens on each client that scans it, and one with another
  argument fails the client's construction. On the wire: `engine.queryEvents`
  switches them, applied before the next request line is read, and each
  statement is an `engine.queryEvent` notification.
- **OpenTelemetry spans.** With `OTEL_EXPORTER_OTLP_ENDPOINT` set, the engine
  of the released `nautilus` binaries exports a span per call, named after its
  method, and a child span per statement with the database conventions'
  attributes (`db.system.name`, `db.query.text` without the values,
  `db.operation.name`), over OTLP/HTTP protobuf; the standard `OTEL_*`
  variables configure headers, timeout, sampler and resource. The spans
  continue the application's trace: the Python, JavaScript and Java clients
  send the `traceparent` and `tracestate` of the active span when the
  OpenTelemetry API is installed (`opentelemetry-api`, `@opentelemetry/api`,
  `io.opentelemetry.api`), with no new dependency, and the Java async methods
  take the span of the calling thread. The Rust client runs every statement,
  directly or through the in-process engine, in a `tracing` span with the same
  fields on target `nautilus::query`, for the application's own subscriber.
  The exporter is the `otel` feature of `nautilus-orm-engine`, on by default in
  `nautilus-orm` (the CLI) and off in the engine crate, so a Rust client builds
  no OpenTelemetry code. `Executor::db_system_name` names a connector's
  database.
- **`cuid()`, `nanoid()`, `ulid()` and `dbgenerated()` defaults.** A `String`,
  `Char(n)` or `VarChar(n)` field can default to `cuid()` (25 characters
  starting with `c`), `cuid(2)` (a CUID2, 24 characters), `nanoid()` (21
  URL-safe characters, or `nanoid(n)` with `n` from 2 to 255) or `ulid()` (26
  characters, ordered by the millisecond they were made), as in Prisma. No
  database computes these, so the engine generates the value for a `create`, a
  `createMany` row, the create half of an upsert and a nested create that leave
  the field out or write it `null`, and the column gets no `DEFAULT`; the
  generated Rust client does the same when it writes without the engine. A key
  generated that way is known before the insert, so MySQL reads the row back
  by it. The validator rejects a `Char` or `VarChar` shorter than the value,
  and an `@ignore`d required field with one of these defaults, which nothing
  would fill.
  `dbgenerated("…")` takes any SQL expression for the column's `DEFAULT`, on
  any scalar or list field: written as given on PostgreSQL, in parentheses on
  MySQL and SQLite unless it is a number or a keyword constant
  (`CURRENT_TIMESTAMP`, `NULL`, …). Write it the way the database reports it
  back, which is how `db pull` writes it, or the diff sees a change on every
  push (PostgreSQL adds casts and spaces, MySQL drops spaces). A bare
  `dbgenerated()` declares that the database fills the column some other way,
  a trigger for instance, without a `DEFAULT`. Fields with any of these
  defaults are optional in the create inputs of every client.
  `db pull` writes a default it has no schema spelling for as `dbgenerated`
  with the expression the database holds, and a literal default of a `json` or
  `jsonb` column too; it used to leave them out, so the next `db push` dropped
  them. The language server completes and describes the new functions, and the
  VS Code extension highlights them and has snippets for them.
  For crates that depend on Nautilus directly: `IdGenerator`,
  `FunctionCall::id_generator`, `is_generated_default` and `db_generated_sql` in
  the schema crate, where `FunctionCall::args` now keeps number arguments as
  well as strings and `is_database_generated_default` includes `dbgenerated`;
  the generators are `nautilus_engine::ids`.

### Security

- Updated `serde_json` to 1.0.157 for RUSTSEC-2026-0649, RUSTSEC-2026-0650,
  and RUSTSEC-2026-0659.
- The CLI no longer prints the database password. A failed connection in the
  `db` and `migrate` commands and in `db seed`, and an unrecognised URL scheme,
  quoted the whole `DATABASE_URL`; credentials in the user-info and in the
  `password`, `sslpassword`, `pass`, `pwd`, `secret`, `token` and `authToken`
  query parameters are now shown as `***`.
- `nautilus studio` listens on `127.0.0.1`. It used to start Next.js on its
  default `0.0.0.0`, which put the project database within reach of the whole
  network without authentication. `--host` and `--port` choose the address,
  with a warning for anything but loopback.
- The VS Code extension reads `nautilus.lspPath` only from user settings, not
  from a workspace's `.vscode/settings.json`, and starts the language server —
  which runs a binary, possibly from the workspace's `node_modules` — only once
  the workspace is trusted. Restricted Mode keeps highlighting and snippets.
- Generated Java clients depend on Jackson 2.23.0 (annotations 2.23) instead of
  2.17.2, which CVE-2026-18401 and CVE-2026-68494 affect.
- The bundled SQLite comes from `libsqlite3-sys` 0.40 instead of 0.30.1
  (RUSTSEC-2026-0459), and the `rsa` crate (RUSTSEC-2023-0071) is no longer
  built.
- On MySQL, a string literal written into the SQL text — the keys of
  `Expr::json_build_object`, the JSON paths of composite fields — could end
  early at a backslash, which MySQL reads as an escape unless
  `NO_BACKSLASH_ESCAPES` is set. Such a literal is now written as
  `_utf8mb4 X'…'`, which reads the same in every `sql_mode`. Nautilus itself
  only puts schema names there, but `json_build_object` is public.
- Downloads are checked. `nautilus studio` compares the release archive with
  the SHA-256 GitHub reports for it, streams it to disk with a size limit and
  timeouts instead of holding it in memory, bounds the entries and unpacked
  size of the zip, installs its npm dependencies without running their
  scripts, and replaces the existing installation only once the new one is
  complete; it used to delete the old one before downloading. The VS Code
  extension checks the `nautilus-lsp` binary it downloads, which releases now
  publish with a `.sha256` beside it. `mode = "jar"` Java bundles check each
  Jackson jar against a SHA-256 in the generator, and replace a cached or local
  copy that does not match.
- Release artifacts carry GitHub build provenance attestations, and PyPI, npm
  and crates.io packages are published with trusted publishing (OIDC) instead
  of stored tokens; npm packages carry provenance.

### Changed

- **Disconnecting waits for the engine.** The Python client stopped the engine
  as soon as it closed its input, and the JavaScript client 100 ms later, before
  it could answer what was in flight or send its last spans. Both now give it up
  to five seconds to exit, as the Java client already did, then stop it; an
  engine with nothing left to do exits at once.
- **Includes are written from their child rows.** The engine turned every child
  row of an include into a JSON object, with its own copy of each field name and
  value, copied that object again for every parent that shared it (posts with
  the same author) and once more at each level of nesting, and then wrote the
  objects out. It now keeps the rows the child query read and writes them
  straight into the result; parents with the same key share them. Results are
  the same bytes as before. On SQLite, 200 authors with their 100 posts each
  answer in 60 ms instead of 77, 2,000 posts with their author in 22 ms instead
  of 28, and 40 authors with their posts and the posts' comments and tags in
  13 ms instead of 19.
- **Long `in` lists bind as one array on PostgreSQL.** An `in` or `notIn` list
  of ten values or more, and the parent keys of a batched include, are bound as
  one array: `"authorId" = ANY($1)` (or `<> ALL($1)`) instead of
  `"authorId" IN ($1, …, $n)`. Lists of every length share one prepared
  statement per connection instead of preparing one per length and pushing
  other statements out of the statement cache, and a list may hold more values
  than the 65,535 parameters of a statement, which failed with `too many
  arguments for query`; an include no longer splits its keys into chunks
  there. A shorter list stays an `IN` list, because PostgreSQL plans a prepared
  `= ANY($1)` as if the array held ten values and would plan a shorter one again
  on every execution. So does a list holding a `null`, or values with no
  PostgreSQL array type (`Json`, `Bytes`, vectors). Results are the same bytes.
  On one connection, 200 lists of 10 to 59 values take 256 ms instead of 283, a
  list of 20,000 values 13.7 ms instead of 18.5, and 20,000 authors with their
  posts 317 ms instead of 420; short lists and an include over one parent as
  before. MySQL and SQLite are unchanged. `Dialect::binds_list_as_array` says
  whether a dialect binds a list this way.

### Fixed

- `db push` and online `migrate generate` stop when stored composites are
  missing a required field. Existing values can be backfilled before making
  the field required in the schema.
- MySQL key preflight checks the target engine and character set before
  writing DDL. Validation rejects MySQL `Bytes` primary keys and PostgreSQL
  indexes on `Xml` fields.

- `db pull` keeps MySQL columns with unrepresentable types unmanaged instead
  of proposing a type conversion on the next push. Schema comparison also
  recognises legacy SQLite declarations and PostgreSQL `now()` defaults.

- `db pull` keeps tables without a primary key as ignored models and renders
  SQLite character declarations as supported schema types.

- Array fields inside native PostgreSQL composites round-trip as arrays,
  including quoted strings, SQL null elements, and mapped enums.

- MySQL engine and Rust client pools enable strict mode on their sessions, so
  writes that exceed a column's length or range return an error.

- PostgreSQL errors display the server's diagnostic message without the line
  number from PostgreSQL's own source code.

- Invalid pool connection limits return a configuration error. PostgreSQL
  connection errors report the configured acquire timeout.

- `db seed` loads the project's `.env` and uses the schema datasource when
  available. `--schema` selects a project and `--database-url` overrides its URL.

- Generated Rust clients serialize JSON composite fields with the names from
  the schema and still read documents written with the old Rust field names.

- Commands that auto-detect a schema prefer an entry point with a datasource
  and skip imported fragments. `format` without `--schema` also formats the
  selected schema's imports.

- `db drop` clears migration history alongside the tables, so `migrate apply`
  can rebuild the database from its migration files.

- Generated JavaScript clients preserve 64-bit integer keys across reads,
  filters, and writes. `BigInt` fields accept `number` or `bigint`. Integers
  outside JavaScript's safe range are returned as `bigint`.

- Client generation on Windows briefly retries directory renames blocked by
  transient file handles during publication or restoration.

- Rename refusals in the language server report file, line, and column for
  the original definitions, including definitions in imported files.

- The VS Code extension checks for an installed npm language server
  asynchronously and can launch the npm entry point on Windows.

- MySQL schema diff treats zero-padded `TIME` default fractions returned by
  the database as the same time literal.

- Default functions validate their arguments. `uuid(4)` selects version 4
  on every provider and `uuid(7)` is an alias for `uuidv7()` on PostgreSQL.
  `autoincrement()`, `now()`, and `uuidv7()` take no arguments.

- The errors for a composite field stored the wrong way on a provider name
  `@store(json)`. They named `@store(Json)`, which the parser rejects.

- `DateTime`, `DateTimeTz` and `Time` values sent to PostgreSQL or MySQL are
  cut to whole microseconds, the finest fraction their columns keep. MySQL
  rounded the digits past the microsecond half up, so
  `9999-12-31T23:59:59.999999999` failed with `datetime field overflow` and
  `23:59:59.999999999` was stored as a `TIME` of `24:00:00` that could not be
  read back. On PostgreSQL such a value before 2000 moved forward,
  `1999-12-31T23:59:59.9999995Z` to `2000-01-01T00:00:00Z`, while later values
  were cut.

- `migrate generate` stops while a migration file is pending and names it. It
  compared the schema with a database that did not have the pending changes
  yet, so the new migration repeated them: a table created by a pending
  migration was written again as `CREATE TABLE IF NOT EXISTS`, a column added
  to it since was never created while `migrate apply` reported the database up
  to date, and rolling the new migration back dropped the table and its rows.

- A changed `@map` on an enum variant no longer strands the rows holding the
  old label. `db push` and `migrate generate` read the labels stored in each
  enum column and stop when one is no longer declared, naming the column and
  the label. SQLite used to change only the column default, leaving rows no
  client could read that no filter on the variant matched; PostgreSQL and
  MySQL failed, even with `--accept-data-loss`. The new repeatable
  `--rename-enum-label Enum.old=new` renames the stored label instead:
  `ALTER TYPE … RENAME VALUE` on PostgreSQL, an `UPDATE` of the column or of
  its JSON lists elsewhere, with a MySQL `ENUM` restated around it. A rename
  with nothing left to rename does nothing. Enum fields of composite types
  stored as JSON are not checked.

- PostgreSQL: removing an enum variant failed with `invalid input value for
  enum` when a column default moved to a variant added in the same change,
  because the default was set before the type was recreated. The recreated
  type now gets the schema's default.
- PostgreSQL migrations commit `ALTER TYPE … ADD VALUE` before running
  statements that use the new enum value, including when a hand-written
  migration uses comments or a quoted, schema-qualified type name.
- SQLite table rebuilds preserve autoincrement sequences, triggers, dependent
  views, collations, and constraint conflict policies.

- Hand-written migration files can create triggers, stored procedures,
  functions and events. The reader ended a statement at every `;` outside
  quotes, comments and dollar-quoted bodies, so a `BEGIN … END` body was cut
  at its first inner statement: a SQLite trigger failed with `incomplete
  input`, a MySQL trigger with 1064 after the statements before it had
  committed, and a PostgreSQL `BEGIN ATOMIC` function with a syntax error. A
  statement now runs to the `;` after the `END` of its body, with MySQL's
  `END IF`, `END LOOP`, `END WHILE`, `END REPEAT` and `END CASE` inside it,
  and a `;` inside parentheses no longer ends one either, as in a PostgreSQL
  `CREATE RULE … DO ALSO (…; …)`. On MySQL, migration statements are sent
  through the text protocol, since the server refuses to prepare
  `CREATE TRIGGER`, `CREATE PROCEDURE`, `CREATE FUNCTION` and `CREATE EVENT`.
  An applied migration whose `down.sql` holds such a body is now read with a
  different checksum; `migrate resolve --applied` records the new one.

- A composite value is checked against its type before it is written. A
  composite stored as JSON (SQLite, MySQL, `@store(json)`) was stored as sent:
  a required field could be missing or `null`, a field could hold a value of
  another type, an enum field a name that is no variant or the variant's
  `@map` label, a `DateTime` field any text, and keys the type does not
  declare stayed in the document, so typed clients read values that did not
  match their types. On PostgreSQL a missing or `null` required field became
  `NULL` and an undeclared key was dropped. Each is now refused with the
  field named, as in `Field 'address.city' of composite type 'Address' is
  required`. A field may still be written under its `@map` name; a document
  stored as JSON keeps it under the schema name, the one reads and `orderBy`
  use. `nautilus_engine::conversion::json_to_value_composite` is no longer
  public.

- SQLite transactions start with `BEGIN IMMEDIATE`, so concurrent ones queue
  for the write lock instead of failing. With a deferred `BEGIN`, two
  transactions that had both read could not both write: SQLite failed one with
  `database is locked` at once, without waiting out the busy timeout. Nested
  writes read before they write, and so can `transaction.batch`, interactive
  transactions and the generated Rust client's `transaction`: 14 of 40
  concurrent nested updates and 8 of 10 concurrent batches failed this way.
  An open SQLite transaction now keeps other transactions waiting until it
  ends, even when it has only read, for up to the busy timeout of 5 seconds;
  reads outside a transaction are not held.

- A write the engine wraps in a transaction of its own no longer fails after
  30 seconds. Nested writes, `createMany` split into several statements,
  `upsert` with `include` and, on MySQL, every `upsert` and the read-back of
  `create`, `update` and `delete` ran in a transaction that expired after 30
  seconds: one that took longer did all its work, then answered
  `Transaction '…' timed out` and was rolled back, and the caller had no
  setting to raise the limit. That transaction now lasts as long as its
  request, like a single statement, so the client's request timeout is the
  only limit. `nautilus_engine::state::ActiveTransaction::timeout` is now an
  `Option<Duration>`, `None` for such a transaction.

- Generated Rust clients re-export `nautilus_core`, so consumers can import
  shared arguments such as `FindManyArgs` through the generated crate.

- `db reset --only-data` works on SQLite databases without `sqlite_sequence`
  and resets existing `AUTOINCREMENT` counters when present.

- MySQL schema diff keeps a non-unique index that a foreign key still needs,
  including indexes InnoDB creates automatically.

- Python `explain` accepts and serializes `include` and `omit`, so its plan
  reflects the same parent statement as `find_many`.

- TypeScript filters for UUID, decimal and spatial fields expose their
  supported operators. PostgreSQL applies `contains`, `startsWith`,
  `endsWith`, and `like` to the text of an `Ltree` path.

- Generated TypeScript clients with related models type-check in strict mode
  with library checking enabled. `$transaction` callbacks expose the schema's
  typed model delegates.

- Generated Rust clients compile for schemas with lists of enum or composite
  fields, including enums used inside composite fields.

- Generated Python composite types import the scalar and enum types their
  annotations use, so Pydantic can build models containing them.

- `update`, `updateMany`, `delete` and `deleteMany` accept the same relation
  predicates as reads. MySQL selects and locks matching rows before applying
  the mutation by primary key in the same transaction.

- Java `upsert` loads the relations and relation counts requested through its
  `include` builder on both insert and update. Upgrade the engine along with
  the generated client to use this option.

- **Concurrent schema changes.** `migrate apply`, `migrate rollback`, and
  `db push` share a per-database lock. The next command reads migration
  history or inspects the schema after it acquires the lock, so concurrent
  deployments can skip work that has already completed.
- **MySQL expression defaults in `db pull` and the diff.** `information_schema`
  reports an expression default escaped once more and with a character set
  before each string, `concat(_utf8mb4\'a\',_utf8mb4\'b\')` for
  `concat('a','b')`. The inspector kept that text, which is not SQL and never
  equalled the schema's, so such a default changed on every push. It now reads
  the expression back as written, and keeps the parentheses of one that is just
  a string, which a `TEXT` or `JSON` column needs.
- **A default of two joined strings in `db pull`.** A default such as `'a' ||
  'b'` starts and ends with a quote, and was pulled as the string `"a' || 'b"`.
  It now comes back as `dbgenerated("'a' || 'b'")`.
- **`Bytes` fields written from JavaScript.** The client sent a `Buffer` as
  `{"type":"Buffer","data":[…]}`: `JSON.stringify` hands a replacer what
  `Buffer.toJSON` returned, so the conversion to base64 never ran, and every
  write of a `Bytes` field failed with `Bytes value must be a base64 string or
  null`. It now sends base64. This was already the case in 1.4.2.
- **`createMany` returned no rows on MySQL.** With `returnData`, the default in
  Python and TypeScript and what Java and Rust always ask, a `createMany` on
  MySQL answered with no rows and `count: 0` although it wrote them: MySQL has
  no `RETURNING`, and the rows were not read back. They now are, on the
  connection that wrote them: by their keys when every row writes its primary
  key, by the block of `AUTO_INCREMENT` values the insert took when none does,
  and one row at a time when the rows mix the two. This was already the case in
  1.4.2.
- **`create` with no field.** A `create` with `data: {}`, on a model whose every
  field has a default, failed with `Missing required field: columns`. It now
  inserts `DEFAULT VALUES` (`() VALUES ()` on MySQL), and a `createMany` of such
  rows writes them too.
- **An update operator in an upsert, on PostgreSQL.** An upsert whose `update`
  used `increment`, `decrement`, `multiply` or `divide` failed with `column
  reference "views" is ambiguous`: inside `ON CONFLICT DO UPDATE` a bare column
  names both the stored row and `EXCLUDED`. The column is now qualified with its
  table. This was already the case in 1.4.2.
- **The Rust client and a list never written.** A list field left out of a
  create is NULL, and the Rust client failed to read the row with `NULL value
  for Vec<String>`. It now reads an empty `Vec`, as the other clients read an
  empty list. This was already the case in 1.4.2.
- **Enum lists stored as JSON.** On SQLite and MySQL a write of an enum list
  stored any string; each label is now checked against the enum's variants, as
  on PostgreSQL and for a single enum field.
- **An include beside a filter on the same column, on PostgreSQL.** The child
  query of an include and a `findMany` that filters the foreign key with `in`
  can render the same SQL. A connection prepares a statement once per SQL text,
  with the parameter types of its first execution: the include bound the parent
  keys as 64-bit integers, as PostgreSQL returns them, and the filter on an
  `Int` field 32-bit ones, so whichever ran second on that connection failed
  with `incorrect binary data format in bind parameter 1`. The include now binds
  its keys with the width of the field, as a filter does. This was already the
  case in 1.4.2; with long lists sharing one statement it would have been far
  more frequent.
- **Relation filters on a self relation.** `some`, `none` and `every` on a
  relation from a model to itself, such as `children: { some: … }` on a tree,
  compared each child row's foreign key with its own key instead of the
  parent's: `some` matched no row, `none` and `every` matched them all. The
  same went for a self many-to-many. The child table now has an alias in the
  subquery, a different one at each level when such filters nest, and a
  `_count` of a self relation whose `where` holds one reads the right row as
  well. This was already the case in 1.4.2, for `Expr::Relation` rendered by
  the dialect too.
- **Two conditions on one field in Java.** A `Where` kept one condition per
  field and operator: `w.idGt(3).id(2)` sent only `id = 2`, `w.id(2).idGt(3)`
  only `id > 3`, `w.idLt(2).idLt(4)` only the second bound, and a second
  `not(…)` replaced the first, all without an error. A condition the field's
  object cannot hold now goes into an `AND` beside it, so every one applies.
  This was already the case in 1.4.2.
- **A `DateTime` the engine cannot read.** A value of a `DateTime` field that
  was not a date and time, such as `"not a date"` or a number, was bound as
  text: on SQLite the row was written and the `create` failed only while
  reading it back, leaving the row in the table, and a filter compared it as
  text. It is now refused before any SQL runs, naming the expected spelling,
  as the other temporal types already were. Java wrote an `OffsetDateTime`
  whose seconds are zero as `2026-01-02T03:04Z`, one of the spellings refused;
  it now always writes the seconds. This was already the case in 1.4.2.
- **The elements of a list stored as JSON.** On SQLite and MySQL a list of
  `Int`, `SmallInt`, `BigInt`, `Float`, `Decimal`, `Boolean`, `String`,
  `DateTime` or `Uuid` was stored as sent: an `Int[]` took `2.5`, a
  `SmallInt[]` `70000`, a `String[]` a number, and the row could not be read
  back as its type. Each element is now checked as a value of the field, in
  writes, `push` and the list filters; the list is stored with the spelling it
  was sent with, which the rows already stored and the list filters rely on.
  PostgreSQL arrays were already checked element by element.
- **Arguments a `count` ignored.** `query.count` read its arguments with the
  parser of `findMany` and dropped what a count has no use for, so `select`,
  `include`, `omit`, `orderBy` or `distinct` were accepted and silently
  ignored; a `distinct` count counted every row. It now takes `where`, `take`,
  `skip` and `cursor`, the arguments every client sends, and refuses the rest.
- **A value spelled as another type.** A string written to an `Int`,
  `BigInt`, `SmallInt`, `Float` or `Boolean` field, a number written to a
  `Boolean`, or a string that is not a UUID written to a `Uuid` field was bound
  as text. On PostgreSQL a statement already prepared for the field's type
  read the bytes of that text as a number: `"12345678"` was stored in a
  `BigInt` as `3544952156018063160`, and a filter could match an unrelated
  row. SQLite stored the text and every later read of the table failed. MySQL
  converted it, rounding `"3.5"` to `4`. Such a value is now refused before
  any SQL runs, in writes, filters and cursors, naming the expected type. A
  `Decimal` string may use an exponent, as Python writes `Decimal("1E-7")`. An
  integer field takes a number written with a fraction or an exponent, such as
  `3.0`, only up to 2^53: past it the number arrives already rounded, and
  `-9223372036854775809` was stored as the smallest `BigInt`. This was already
  the case in 1.4.2.
- **Filter operands of another type than the field.** A number or boolean
  compared with a `String`, `Char`, `VarChar`, `Citext` or `Ltree` field, or
  with an enum without `@map`, was bound as one, and each database converted
  one side its own way: on MySQL `where: {label: 0}` matched every label that
  is not a number, on SQLite `{gt: 0}` matched every text that sorts after
  `"0"`. Such a value is now refused, in filters and in writes, where a
  native PostgreSQL `String[]` stored `[5]` as `["5"]`. `contains`,
  `startsWith`, `endsWith` and `like` are refused on a field that is not
  text: SQLite and MySQL matched the text the database spells the value
  with, such as an enum's `@map` label, and PostgreSQL failed. The operands
  of `having` are converted as values of the aggregate: an integer for
  `_count` and the `_sum` of integers, a number for the other sums and
  averages, the field's type for `_min` and `_max`. The aggregates of a
  `Decimal` take a number or a decimal string and compare as floats. Before,
  `{gt: "x"}` compared a number with text, which SQLite sorts after every
  number, and a decimal string never compared as a number on SQLite.
- **JSON documents that are not objects or arrays.** A string, number or
  boolean written to a `Json` field was bound as a plain value. PostgreSQL
  refused it. MySQL refused a number, then failed valid documents on alternate
  writes until the engine restarted. SQLite stored `true` as `1` and a string
  as raw text, after which every read of the table failed. Any JSON value is
  now stored as the document it is, so a string that spells JSON, such as
  `"{\"a\":1}"`, stays a string: MySQL and SQLite used to store the document
  it spells.
- **Values SQLite could not read back.** A composite field stored as JSON took
  a string or a number, which SQLite stored as raw text, and every later read
  of the table failed; it now takes an object, or a list of objects, as on
  PostgreSQL. SQLite holds a `Decimal` as a 64-bit float, which rounded the
  largest decimals, around 7.9 × 10^28, past the largest one: the write
  reported an error, yet the row stayed and the table no longer read. Such a
  value is now refused before any SQL runs, and an arithmetic update that
  reaches it aborts the statement, as one past an integer's width does.
- **SQLite decimals that lost digits.** SQLite has no decimal type, and a
  `Decimal` column turned `"1234567890123456789.12"` into
  `1234567890123456768`, kept `123.456` in a `Decimal(10, 2)` and read the sum
  of `0.10` and `0.20` as `0.30000000000000004`. A written value is now
  rounded to the field's scale and refused past its precision, as PostgreSQL
  and MySQL do. It is also refused when the column would not keep it: past 15
  significant digits, unless it is a whole number that fits in 64 bits, which
  is now bound as an integer, so `12345678901234567.00` no longer becomes
  `12345678901234568`. An arithmetic update rounds its result to the scale and
  aborts past the precision, and `divide` no longer divides a whole value as
  an integer: `10.00 / 3` gave `3`. A float read from the column, such as a
  sum, keeps the 15 significant digits a float holds. The Rust client's
  direct path, which writes without the engine, binds and reads decimals the
  same way but neither rounds nor refuses them.
- **Decimals past 28 digits on PostgreSQL and MySQL.** A `Decimal(38, 10)`
  column holds values that `rust_decimal` does not: more than 28 fractional
  digits, or a magnitude of 2^96 or more. The engine rounded
  `"12345678901234567890.1234567891"` to `…123456789` before writing it,
  refused `"99999999999999999999999999999"` and `"1e30"` as invalid decimals,
  and failed every read and aggregate of a table holding such a value, whether
  another client wrote it or `multiply` reached it, which still wrote the row.
  The engine now carries these values as their decimal text and writes, reads,
  filters, aggregates and computes them exactly, in lists and raw SQL too, so
  the Python, JavaScript and Java clients receive every digit. The Rust client
  reads them as `rust_decimal::Decimal`, rounded past 28 fractional digits and
  refused at 2^96 or more, as before. On SQLite such a value is rounded to the
  field's scale from its text, then kept or refused like any other decimal.
  For crates that depend on Nautilus directly, `Value` has a `WideDecimal`
  variant holding the text, and `nautilus_core::parse_decimal` reads decimal
  text into it or into a `Value::Decimal`.
- **SQLite timestamps from `now()` and `@updatedAt`.** SQLite compares
  datetimes as text, and the column default `CURRENT_TIMESTAMP` wrote
  `2026-12-02 08:01:19`, with a space where the engine writes a `T`. A row
  timestamped by the default did not equal the value read back from it, a
  filter or sort against a time the engine wrote on the same day put it on the
  wrong side, `min` and `max` picked the wrong row, and an update rewrote
  `@updatedAt` in the other spelling. The default now writes the engine's
  spelling, `2026-12-02T08:01:19.120`. On an existing database `db status`
  shows the new default for each such column, and `db push` or a migration
  rebuilds the table. Rows written before keep the space; an
  `UPDATE "Stamp" SET "createdAt" = replace("createdAt", ' ', 'T') WHERE "createdAt" LIKE '____-__-__ __:__:__'`
  per column gives them the new spelling.

- **A child field stored in a column whose name ends in `_json`.** Each child
  object of an include in a version 1 result held such a field twice, the second
  time under its column alias: `"payloadJson":"…","Post__payload_json":"…"` for
  `payloadJson String @map("payload_json")`. So did the rows an embedded Rust
  client reads. The field is now written once, under its name.
- **`transaction.batch` results.** Each result reached the client wrapped as
  `{"$serde_json::private::RawValue": "..."}` with the real result as a string
  inside, because the engine serialized the batch with a serializer that does not
  know serde_json's raw values. Results are now plain JSON.
- **Operations a batch cannot hold.** A `transaction.start`, `transaction.batch`,
  `engine.*` or `request.cancel` operation ran outside the batch's transaction,
  and an operation whose params were not an object never received the batch's
  transaction id. Both are refused before the batch starts. The transaction
  methods also check `protocolVersion`, which they used to ignore.
- **Unknown fields in `where`.** A field the model does not have reached the
  database and failed with a generic error that named the physical table; it is
  now refused as an invalid filter, at the top level, inside `AND`/`OR`/`NOT`,
  inside relation filters and in `count`, `updateMany` and `deleteMany`.
- **Large `createMany` and includes.** A statement can bind at most 65,535
  parameters on PostgreSQL and MySQL and 32,766 on SQLite. `createMany` beyond
  that failed (`too many SQL variables`); it now inserts in chunks inside one
  transaction, so a failure in any chunk rolls back all of them. An `include`
  over more parents than that failed the same way and now loads in chunks.
- **Cancelled writes.** A request cancelled while the engine ran it inside an
  implicit transaction kept that transaction, and its pooled connection, open
  until the 30-second reaper; it is now rolled back at once. Expiring a
  transaction no longer holds the transaction registry, and so every other
  request in a transaction, while the rollback reaches the database.
- Cancelling a generated Java client's asynchronous transaction or batch rolls
  back writes that have not committed.
- **`DateTime` fields on Python 3.9 and 3.10.** Reading a row with a
  `DateTime` field raised `ValueError`: the engine sends the value with a
  trailing `Z`, which `datetime.fromisoformat` reads only from Python 3.11. On
  SQLite an `@updatedAt` value was also stored with nine fractional digits,
  which those versions do not read either; the engine now writes it to the
  microsecond, as PostgreSQL and MySQL store it.
- **Reused request ids.** A request reusing the id of one still in flight
  replaced it, so the first could no longer be cancelled; it is now refused.
- **Changed migrations.** `migrate status` reports applied migrations whose
  checksum changed or whose directory disappeared. `migrate apply` and
  `migrate rollback` stop before executing migration SQL until the files are
  restored or the history is reconciled with `migrate resolve`. `migrate status`
  also reports partially applied migrations. After manually completing or
  reversing their changes, use `migrate resolve --applied` or
  `migrate resolve --rolled-back` to reconcile the history.
- **Connection errors in the CLI.** A connection that could not be made was
  reported as `pool timed out while waiting for an open connection` after 30
  seconds; the CLI now reports the cause (refused port, unknown host, wrong
  password) at once.
- **Client runtimes.** The Python client logs through the `nautilus` logger
  instead of printing to stdout, and neither it nor the JavaScript client writes
  an unreadable engine response, which can hold row data, to the log. Java's
  `NautilusOptions` gains `statementTimeoutMs`, `statementCacheCapacity` and
  `maxConcurrentRequests`, which the other clients already had; closing a Java
  client closes the engine's stdin and waits for it with a timeout. Engine
  stderr kept for error messages is capped at its last 64 KiB in every client,
  and Java no longer splits multi-byte characters in it.
- **Workspace integration of Rust clients.** `generate` edited the workspace
  `Cargo.toml` by searching its text: an output named `db` counted as already
  listed when `db` appeared anywhere in the file, and the new member could land
  in `default-members`. The file is now edited as TOML and replaced atomically.
- Install hints name the `nautilus-orm` package instead of `nautilus-cli`.
- **`engine serve --migrate` on MySQL.** The second start of an engine whose
  schema has an `@@index` failed with `Duplicate key name`, because MySQL has no
  `CREATE INDEX IF NOT EXISTS`. Objects that already exist are now skipped on
  every provider. `--migrate` is documented as what it is: it creates what is
  missing and never alters a table.
- The VS Code extension's `npm test` ran a grammar test that was never
  committed; it exists now and runs in CI.
- The language server moved from the unmaintained `tower-lsp` to
  `tower-lsp-server`.
- A SQLite `DATETIME` written by another tool with an offset
  (`…T12:00:00+02:00`) or as a Julian day number reads as before, keeping the
  written wall-clock time.
- **`.env` in the CLI.** The `db` and `migrate` commands exported the entries of
  the `.env` while the threads of the async runtime were already running, and
  changing the environment while another thread may read it is undefined
  behaviour everywhere but on Windows. The entries are now exported before the runtime
  starts. `db pull --database-url "env(NAME)"` also finds a `NAME` the `.env`
  sets, as the other commands already did.

## Version 1.4.2

### Fixed

- **PostgreSQL result aliases longer than 63 bytes.** Modeled reads and
  RETURNING rows now use bounded, distinct SQL aliases and restore the complete
  result names before decoding the client models. This preserves mapped fields,
  including lists and nullable values, instead of silently returning defaults.
  UTF-8 byte lengths, cached plans, projections, joins, partition windows,
  aggregates, transactions and chunked reads retain their result names.
  Generated Rust clients apply the same metadata on their direct connector
  paths, including typed projections and owned streams.

- **PostgreSQL extension array writes.** Non-empty `Ltree` and `Citext` lists
  are now cast to their PostgreSQL array type instead of being sent as
  uncast `text[]`. This applies to create, update, batch writes and both
  branches of upsert; empty lists continue to take their column's type.

- **Python null filters on PostgreSQL extensions.** `is_null` and `is_not_null`
  preserve their boolean operands instead of passing them through the field's
  extension serializer. This applies to `Citext`, `Ltree`, `Hstore`, `Geometry`,
  `Geography` and `Vector`, including nested filters. Their typed filter inputs
  now also expose `is_not_null` in both async and sync clients.

- **PostgreSQL ltree reads.** Scalar and array values now check and remove the
  binary version byte, preserving the path instead of returning a leading
  `\x01`. Empty paths, Unicode labels, nulls and text protocol values are
  handled too, including scalar fields inside composites.

- **PostgreSQL XML fields.** XML strings are now cast to `xml` on writes,
  including batch writes and upserts. Generated Python and JavaScript inputs
  offer only null checks for XML predicates and exclude XML from ordering,
  grouping and distinct keys; Java's filter DSL no longer offers equality or
  string operators. The engine rejects unsupported XML comparisons before
  querying, including nested filters and grouped ordering or `having`.
  Reads, projections, null checks and field counts remain supported.

- **Python async client context managers.** `async with Nautilus() as client`
  now retains the generated client's type, including its model delegates,
  instead of exposing only the runtime base class to type checkers. Subclasses
  retain their own type too, without requiring a new runtime dependency.
- **Inputs for list fields.** Python, JavaScript and Java clients no longer offer
  scalar filters or arithmetic updates on lists. Numeric lists are excluded
  from `avg` and `sum` in every client. List updates take a complete list value;
  operator objects and other non-list values are rejected before any write on
  every provider, including SQLite and MySQL JSON storage, where they used to
  be stored as the list itself and make the row unreadable. The engine also
  rejects list predicates before querying, including nested relation filters.
- **Type-checking generated Python packages.** A client imported from the
  application tree failed mypy even without strict mode: delegates passed
  generated `TypedDict` inputs to helpers expecting `dict`, event overloads
  used a keyword their implementations did not accept, and runtime attributes
  and generic types lacked annotations. Both async and sync packages now pass
  `mypy --strict`, with and without the Pydantic plugin. Transaction callbacks
  retain their result type, projections retain their declared shape, and
  repeated relations to one model declare their shared include argument type
  once. The regression checks generated packages with every scalar type,
  extensions, enums, composites, arrays, relations and a view, as well as a
  minimal schema, and verifies invalid calls are still rejected.
- **The fields `_min` and `_max` apply to.** The generated
  `<Model>MinAggregateInput` and `<Model>MaxAggregateInput` and the engine
  took them from two lists that disagreed. The inputs listed `Char`, `VarChar`,
  `Xml` and `Ltree` fields, which the engine refused with `min needs a
  orderable field, and 'code' is not one`, although PostgreSQL and MySQL
  aggregate `Char` and `VarChar` columns; and they left out `Boolean` fields,
  which the engine aggregates on every provider. Both now follow one list: the
  engine accepts `Char` and `VarChar` fields, and every client lists them and
  `Boolean` fields, but no longer `Xml` and `Ltree` ones, which PostgreSQL has
  neither aggregate for.
- **`Float` and `Decimal` lists mixing integers and fractions on PostgreSQL.**
  The engine converted a JSON number written to a `Float` field as it looked,
  `1` as an integer and `2.5` as a float, so a list holding both, such as
  `[1, 2.5]`, failed with `PostgreSQL array element at index 1 has type
  F64(2.5); expected I32`, and `[2.5, 1]` with `expected F64`. A `Decimal`
  list sent as JSON numbers, as the Java client sends `BigDecimal` values,
  failed the same way. A number written to a `Float` field is now a float and
  one written to a `Decimal` field a decimal read from its JSON text, in lists,
  values, filters and update operators alike. Lists stored with `@store(json)`
  are unchanged.
- **PostgreSQL enum arrays.** The engine bound an enum list as `text[]`, which
  PostgreSQL assigns to no enum array column, so a `create` or `update` that
  set one failed with `column "history" is of type orderstatus[] but
  expression is of type text[]`. An empty list, which takes the type of its
  column, was written, but the row it returned could not be read back, nor
  could any row with such a column: `Unsupported array element type:
  orderstatus`. Each element is now checked against the variants of the enum
  and the list is cast to the array of its enum, and enum array columns are
  decoded as lists of labels. Lists stored with `@store(json)` are unchanged.
- **`_min` and `_max` of `Uuid` and `Boolean` fields on PostgreSQL.**
  PostgreSQL orders `uuid` and `boolean` values but has no `min` or `max` for
  either, so an `aggregate` or `groupBy` whose `min` or `max` named such a
  field failed with `function min(uuid) does not exist`, although the
  generated `<Model>MinAggregateInput` and `<Model>MaxAggregateInput` list
  `Uuid` fields. `min: true`, which asks for every field the aggregate applies
  to, failed on any model with either type, and so did a grouped `orderBy` or
  a `having` on these aggregates. A `Uuid` column is now aggregated through
  its text, which sorts as the UUID does, and a `Boolean` column through
  `BOOL_AND` and `BOOL_OR`. SQLite and MySQL, which store the two types as
  text and integers, aggregate them as before.
- **PostgreSQL arrays of `Decimal`, `Uuid` and `DateTime`.** The engine bound
  these lists as `text[]`, which PostgreSQL assigns to no `numeric[]`,
  `uuid[]` or `timestamp[]` column, so a `create` or `update` that set one
  failed with `column "unit_prices" is of type numeric[] but expression is of
  type text[]`. An empty list failed the same way for every element type
  except text, and a row written with SQL could not be read back:
  `Unsupported array element type: NUMERIC`. Each element is now converted as
  a value of its field and the list is bound with its own type, an empty list
  takes the type of its column, and `numeric[]`, `uuid[]`, `timestamp[]` and
  `timestamptz[]` columns are decoded. A `String` list whose first element
  looked like a UUID was written as JSON text, every element in quotes, and
  failed when a later element did; it is now written as given. Lists stored
  with `@store(json)` keep the JSON the client sent.
- **Enum array fields in the Python client.** The generated client converted
  an enum array field by calling the enum class on the whole list, so every
  read of a model with such a field raised `ValueError: ['PENDING', 'SHIPPED']
  is not a valid OrderStatus`: full reads, `select` projections that named the
  field, and the rows `create` and `update` return, after the write had
  already succeeded. Each element now becomes a member of the enum, and an
  empty array reads as `[]`.
- **`count` with a `cursor`.** `count` accepted a `cursor` but left it out of
  the query, so it counted from the first matching row: on the rows 1 to 4, a
  cursor on 3 with `take: 10` found two rows with `findMany` and counted four.
  The cursor now keeps the rows from its own on, or up to it with a negative
  `take`, as in `findMany`, so `count` equals the length of the `findMany` with
  the same arguments, with and without `take` and `skip`.
- **`Decimal`, `Uuid` and `DateTime[]` values in Python projections.** The
  engine sends these values as text. A full model read converted them through
  pydantic, but a `select` projection, the grouped values of `group_by` and
  the `_min` and `_max` of a field kept the text, although `<Model>Projection`
  and `<Model>GroupByOutput` declare `Decimal`, `UUID` and `List[datetime]`:
  adding such a price to a `Decimal` raised `TypeError`, and multiplying it by
  an integer repeated the text. A single `DateTime` value was already decoded,
  but not the elements of a `DateTime[]` field. All of them now hold their
  declared types, array elements included.
- **Index labels in `db status` and `db push`.** The change list printed an
  index added without `type:` as `ADDINDEX`, and a unique one as
  `ADD UNIQUEINDEX`, because only the access method brought spaces around it.
  The label now separates every word: `ADD INDEX`, `ADD UNIQUE INDEX`,
  `ADD Hash INDEX`. Only the label was wrong; the generated SQL was not.
- **Column order of compound primary keys.** The migration diff compared a
  compound primary key as a set of columns, so a live key on
  `(line_no, order_id)` matched `@@id([orderId, lineNo])`: `db status` saw no
  change, `migrate generate` wrote nothing, and the key kept serving lookups by
  `line_no` instead of by `order_id`. Reordering an existing `@@id` went
  unnoticed the same way. The diff now compares the key in order, so a
  reordered key is rebuilt in its declared order, like any other primary-key
  change, and `down.sql` restores the previous order on PostgreSQL and MySQL.
  Keys created by Nautilus already follow the declared order; a key created
  elsewhere in another order now shows up as a change.
- **Large responses in the Python client.** The client read the engine's
  replies with `readline` on a 16 MB buffer. A longer reply, such as a
  `find_many` of many wide rows, failed with `Separator is not found, and
  chunk exceed the limit`, and the reader task stopped: every later request
  waited for its 30-second timeout until the client was reconnected. Replies
  are now read whole, whatever their length, as the JS and Java clients
  already did; the buffer only bounds each read.
- **Cursor values.** The engine bound each `cursor` value from its JSON shape
  alone, while `where` binds a value as its field's type. A string shaped like
  a UUID became a `uuid` parameter even on a `String` key: PostgreSQL refused
  the page with `operator does not exist: text >= uuid`, and SQLite and MySQL
  compared the key with the UUID's lowercase hyphenated text, so a cursor on
  an uppercase or unhyphenated key could start the page at the wrong row. A
  cursor on a `DateTime` key was bound as text, which PostgreSQL refused and
  SQLite compared with the stored timestamp, skipping the cursor's own row.
  Cursor values now bind as the type of the key field they name, as in `where`.
- **Python `group_by` and `aggregate` field names.** The engine answers with
  the schema's field names, and the Python client returned them as they came:
  `group_by(["customer_id"])` produced `{"customerId": ...}` although
  `<Model>GroupByOutput` declares `customer_id`, and an enum value arrived as a
  plain string. The client also sent its snake_case names unchanged, so a
  multi-word field without `@map`, whose column keeps the schema name, failed
  with "no such column" in `by`, `count`, `having` or `order`. The client now
  sends schema names, accepting either spelling, and returns grouped fields
  under their Python names, decoded as the field's type. A field inside
  `_count`, `_min` and the other aggregates comes back under the spelling the
  request used, so `sum={"unitPrice": True}` still reads `["_sum"]["unitPrice"]`,
  and under its Python name when `True` asks for every field. Code that read
  the schema names of grouped fields must switch to the Python names.
- **Filters on enum fields.** The engine runs `in`, `notIn`, `not` and the
  null check on enum columns, but the generated Python and TypeScript types
  took only a bare enum value in `where`, so `{"status": {"in_": [...]}}` or
  `{ status: { isNull: true } }` failed strict type checking. Each enum now has
  a filter type: `Enum<Name>Filter` in Python, with `equals`, `not_`, `in_`,
  `not_in` and `is_null`, exported with the model's other filter types (the
  prefix keeps an enum named `Bool` from replacing `BoolFilter`); `EnumFilter<T>`
  in the TypeScript declarations, with `in`, `notIn`, `not` and `isNull`. Array
  fields keep their type. The Java client already had these operators.
- **Column order of compound indexes.** An index added to an existing table
  listed its columns sorted by name, so `@@index([threadId, id])` created
  `(id, thread_id)`, a B-tree that cannot serve a query filtering by
  thread. `db status` and the migration diff compared the column sets, so they
  saw no difference between the two orders. Indexes and `@@unique` constraints
  now keep their declared order, and the diff compares it: changing the order
  drops the index and creates it again under the same name, and `down.sql`
  restores the previous order. Default names still list the columns sorted, so
  existing indexes keep their names. An index that an earlier release created
  in sorted order now shows up as a change, and the next migration rebuilds it
  in its declared order.
- **Models that relate to themselves.** The module generated for a model with a
  self-relation imported its own model: in Python, `from . import Revision`
  inside `if TYPE_CHECKING:` shadowed the class, so type checkers saw the model,
  its fields and `Revision.nautilus` as `Any`; in Rust, `use super::Revision;`
  defined the type twice and the crate did not compile. Generated modules now
  import only the other models. The validator also accepts the two ends of a
  named self one-to-one or one-to-many, which it refused as a duplicate relation
  name; two owning sides sharing a name are still refused.
- **Relations with multi-word names.** The engine keyed relations by the
  snake_case form of their name only, while the generated clients disagreed on
  the spelling. Python sent `include={"order_items": ...}` and then looked
  for an `orderItems_json` payload, so the relation silently stayed `None`;
  JS and Java sent `orderItems` and the engine refused it as an unknown
  relation, in `include` and in `some`/`none`/`every` filters alike. The engine
  now resolves a relation by its schema spelling or its snake_case form, and no
  other, and names each payload column after the include key the request used;
  a `*` include still loads each relation once. The Python decoder reads the
  payload of the key it sends. Single-word relations are unaffected.
- **CHECKs in column rollbacks.** `down.sql` restores a dropped column's
  named `@check` on PostgreSQL and MySQL, using the live snapshot and the
  same constraint rendering as forward migrations. Normalized `IN` predicates
  are converted back to SQL and string literals retain their case.
- **Python `Bytes` fields.** Binary values now encode as base64 for the engine,
  bind as binary data rather than text, and decode back to Python `bytes`.
  Empty values, nulls, mapped fields, projections, filters and transactions
  preserve the original bytes; malformed base64 is rejected before binding.
- **CHECKs on added columns.** Adding a field with `@check` to an existing
  PostgreSQL or MySQL table now creates the named constraint in the same
  migration. SQLite keeps its inline CHECK.
- **Windows migration files.** CRLF and LF files now produce the same
  statements and checksum. Statements split at SQL terminators, respecting
  quoted strings, identifiers, comments and PostgreSQL dollar-quoted bodies;
  blank lines within a statement are preserved.
- **Required columns without defaults.** `migrate generate` can emit
  `ADD COLUMN ... NOT NULL` for an empty table without a temporary default.
  It warns that applying it to a populated table may fail; `db push` retains
  its confirmation for this change.
- **Upsert with an empty update.** PostgreSQL and SQLite now return the
  existing row on conflict through an atomic self-assignment when row data
  is requested. Existing values, including `updatedAt`, are preserved.
  Count-only calls retain their affected-row behavior.
- **`BigInt` values beyond 32 bits.** The engine typed an integer parameter by
  its magnitude, so a `BigInt` field first written or filtered with a small value
  bound it as `int4` in the connection's cached prepared statement, and every
  later value ≥ 2^31 in the same statement failed on PostgreSQL with "incorrect
  binary data format". `BigInt` values now always bind as 64-bit integers. An
  `Int` value outside 32-bit range is refused with a message that names the
  type instead of failing at the database.
- **Several `@@check` on one model.** Every model-level check was named
  `chk_<table>`, so a second one broke the migration with a duplicate constraint
  name. Each is now named `chk_<table>_<hash>` after its predicate. A check
  already in the database is dropped by its real name, so the old `chk_<table>`
  ones are still replaced correctly.
- **CHECK constraints recreated by every migration.** The diff compared a
  check with PostgreSQL's rendering of it without removing the parentheses
  PostgreSQL adds around each operand of `AND`/`OR`, and turned a literal it
  prints as `'4294967295'::bigint` into a string. Both now compare equal to the
  schema's spelling. An added model-level check is written as the schema spells
  it rather than in comparison form.
- **`Jsonb` fields** rejected objects and arrays as if they held a scalar.
- **`localhost` on Windows.** A host name that resolves to several addresses
  is now connected through the first address that accepts a TCP connection.
  `localhost` resolves to `::1` first, which Docker Desktop silently drops, so
  the pool used to time out before trying `127.0.0.1`. The connection opened
  only to explain a pool failure is now bounded as well.
- **`nautilus format`** deleted comments placed among or after `@@` attributes
  and separated a comment from the declaration it documents with a blank line.
- **Directory schemas in the editor.** The language server assembles a
  directory that is a schema of its own (one `datasource`, no `import`) the way
  `--schema <dir>` does, instead of reporting every cross-file reference as
  unknown.
- **Highlighting of `@check` and `@computed` in VS Code.** The expression
  ended at its first `)`, so in `@check((a >= 0) AND (a <= 10))` everything
  from `AND` on lost its colours, and a raw predicate such as
  `@check("col ~ '^[a-z]+$'")` was coloured as fields and numbers instead of a
  string. Parenthesised groups now nest, `AND`/`OR`/`NOT`/`IN`, operators and
  `TRUE`/`FALSE` are highlighted, the `where:` predicate of `@@index` is read
  as an expression, and single-quoted strings are recognised everywhere.
- `DateTime` was documented in completion and hover as `TIMESTAMPTZ`; it is
  `TIMESTAMP` without time zone, holding UTC through the engine.
- `migrate generate` printed `<name>.up.sql` paths; it writes
  `<name>/up.sql` and `<name>/down.sql`.

### Added

- `nautilus db status --exit-code` exits with status 1 when changes are
  pending, so CI can fail on schema drift.
- A lock that cannot be taken (`FOR UPDATE NOWAIT`, or a lock timeout) is
  reported with code 3011 as `LockNotAvailableError` in the Python and
  JavaScript clients, instead of a generic database error.

## Version 1.4.1

### ⚠️ Breaking — a model must declare its primary key

A model with no `@id` and no `@@id` was silently given its **first field** as
PRIMARY KEY, handing the schema a uniqueness constraint it never asked for and
that only showed up when a second row collided with it. Such a model is now a
validation error. A `view` is exempt: it names a relation the database owns,
which need not have a key.

### ⚠️ Breaking — stricter query input

Input that used to be accepted and quietly ignored is now rejected:

- an unknown key in `data` (`create`, `createMany`, `update`), an unknown
  relation in `include`, an unknown field in `select`, an unknown `orderBy`
  field, and an unknown RPC parameter (`skipDuplicates` among them);
- a nested `select` or `_count` inside an `include` entry, neither of which the
  include path implements;
- `chunkSize: 0`, a `take` outside 32-bit range, an enum value that is not one
  of the declared variants, and a JSON object or array written to a scalar
  field, which used to be stored verbatim (an update operator is now applied
  instead of stored, and is refused with a message that names it wherever it
  cannot apply);
- `avg` / `sum` over a non-numeric field, and `min` / `max` over an unordered
  one; `avg: true` / `sum: true` now expand to the numeric fields only;
- a `findUnique` filter that matches neither the primary key nor any unique
  constraint, and an empty `where` on the single-record `update` / `delete`
  (use `updateMany` / `deleteMany` for "every row");
- an unknown key in `args` itself, on a read as well as on `aggregate` and
  `groupBy`. The Prisma spelling of an aggregate (`_count`, `_avg`, `_sum`,
  `_min`, `_max`) used to leave a `groupBy` result with no aggregates at all;
  the error now names the argument Nautilus expects.

### Added

- **Atomic update operators.** `update`, `updateMany` and the update half of
  `upsert` accept `{"views": {"increment": 1}}` in place of a value, which
  renders as `SET "views" = ("views" + $1)`: the database derives the new value
  from the row's current one, so two concurrent updates both land where a
  read-modify-write in the client would lose one. `decrement`, `multiply` and
  `divide` work the same way, over `Int`, `BigInt`, `Float` and `Decimal`.
  `set` writes its operand as given and is accepted on `create` too. An
  arithmetic operator is refused on `create` (no current value to build on), on
  a primary-key column, and on a field whose type cannot take arithmetic; a
  field holding structured JSON still stores an operator-shaped object verbatim.

  All four generated clients express them. JavaScript and Python widen the
  update input's type to admit the operator object they already forwarded
  unchanged. Java gains one setter per operator beside the plain one
  (`viewsIncrement(5)`). **Breaking, Rust only:** a numeric column on
  `{Model}UpdateInput` is now `Option<NumericUpdate<T>>` rather than
  `Option<T>`, so `views: Some(5)` becomes `views: Some(5.into())` or
  `Some(NumericUpdate::Set(5))`; non-numeric columns are unchanged.
- `generate --install` installs the client into the shared
  `site-packages` / `node_modules` location. Without it, generation now only
  installs when the generator block names no `output` to import from, so two
  projects on one machine no longer overwrite each other's global client. The
  install path is printed as a warning when it happens.
- The generated JavaScript client ships a `package.json` (`"type": "module"`,
  `main`, `types`, `exports`), so it imports from a project that has not opted
  into ES modules.
- `having` accepts the field-first shape (`{"views": {"_sum": {"gt": 10}}}`)
  alongside the aggregate-first one, and a grouped column can now be filtered
  directly (`{"role": {"eq": "ADMIN"}}`).

### Changed

- `db pull` recovers `@default(autoincrement())` on SQLite, which it read out of
  the table's `CREATE` statement rather than `PRAGMA table_xinfo`.
- `db pull` recovers `@updatedAt` on MySQL, which records the column's
  `ON UPDATE CURRENT_TIMESTAMP` in `information_schema`. PostgreSQL and SQLite
  give the column a plain `CURRENT_TIMESTAMP` default and nothing else, so there
  it is still indistinguishable from `@default(now())` — see the CLI README.
- `DateTime` maps to `DATETIME(6)` on MySQL instead of `DATETIME`, which
  silently truncated sub-second precision. Existing MySQL columns are migrated
  by the next push.
- `@updatedAt` takes its first value from the column's `CURRENT_TIMESTAMP`
  default instead of the engine clock, so it is never older than a
  `@default(now())` sibling written by the same insert.
- Aggregate results decode to the same JSON type on every provider: `_count`
  and `_sum` over an integer are integers, `_avg` is a float, `_sum` over a
  `Decimal` is a decimal string, and `_min` / `_max` keep the field's own type.
- A `Boolean` column read from SQLite decodes to `true` / `false` instead of
  `1` / `0`.
- A connection failure reports the underlying cause (bad password, unknown
  database, unreachable host) instead of `pool timed out`.
- A JSON object written by a client keeps its key order, so a multi-key
  `orderBy` no longer has its keys alphabetised and its primary sort key
  silently demoted.

### Fixed

- `where: {field: null}`, `{eq: null}` and `{not: null}` now render
  `IS [NOT] NULL` instead of a comparison against `NULL` that never matched.
- `in: []` and `notIn: []` no longer render `IN ()`, which was a syntax error on
  PostgreSQL and MySQL.
- `contains` / `startsWith` / `endsWith` escape `%`, `_` and `\` in the search
  term, so a user-typed `%` matches itself instead of everything.
- A `String` field holding a UUID-shaped value can be filtered on PostgreSQL;
  the value is no longer bound as `uuid` against a `text` column.
- A `Decimal` returned by the engine can be written straight back on
  PostgreSQL.
- `distinct` collapses duplicates on SQLite and MySQL, which have no
  `DISTINCT ON`; the engine deduplicates the decoded rows and applies
  `take` / `skip` afterwards.
- `count`, `aggregate` and `groupBy` accept relation filters (`some` / `none` /
  `every`), which only `findMany` understood.
- `skip` without `take` no longer emits a bare `OFFSET`, a syntax error on
  SQLite.
- PostgreSQL `SET DEFAULT` keeps the case of the default literal, so a string
  default is no longer lower-cased into a different value and an enum default
  change no longer produces an unappliable statement. `db status` prints the
  default as written for the same reason.
- `ALTER TYPE … ADD VALUE` runs before and outside the migration transaction, so
  adding an enum variant and making it a column default in one push applies on
  PostgreSQL instead of failing with "unsafe use of new value".
- The `@updatedAt` column's `CURRENT_TIMESTAMP` default is reported by the diff,
  so a push no longer proposes dropping it on every run.
- A Python client generated with `interface = "sync"` refuses
  `async with Nautilus()` with a message that names the cause, instead of an
  unrelated `TypeError`. The README's example schema now sets
  `interface = "async"` to match its async examples, and its JavaScript import
  points at the generated `db/index.js`.
- `Loaded DATABASE_URL from .env` is only printed when a `.env` file exists.

## Version 1.4.0

### ⚠️ Breaking — MySQL enum columns change type

Enum fields on MySQL are now created as a native column `ENUM('A', 'B')`
instead of `TEXT`. Storing them as text made MySQL reject the column outright
in two common cases: an enum with `@default(...)` failed with error 1101
(`BLOB, TEXT, GEOMETRY or JSON column can't have a default value`) and an enum
covered by `@@index` failed with error 1170 (`BLOB/TEXT column used in key
specification without a key length`).

**On an existing MySQL database the first `db push` after upgrading proposes a
`TEXT` → `ENUM(...)` change on every enum column**, reported as destructive and
gated behind the usual confirmation.

Applying it is safe by default: under `STRICT_TRANS_TABLES`, MySQL 8's default,
a stored value that is not one of the declared variants makes the `ALTER` fail
with error 1265 (`Data truncated for column '<column>' at row N`) and the
statement is rolled back, leaving the column and its data untouched. Clean the
offending rows and push again:

```sql
SELECT DISTINCT <column> FROM <table>;
```

A value that differs only in case is accepted and normalised to the declared
spelling (`draft` becomes `DRAFT`). With strict mode disabled MySQL would
instead coerce an unknown value to the empty string, so check `@@sql_mode`
before pushing if your server has been reconfigured. PostgreSQL and SQLite are
unaffected.

### Added

- Added `@@schema("...")` for multi-schema PostgreSQL. A datasource declares the
  schemas it spans and every model and view names the one that owns it:

  ```text
  datasource db {
    provider = "postgresql"
    url      = env("DATABASE_URL")
    schemas  = ["app", "analytics"]
  }

  model Post {
    id    Int    @id @default(autoincrement())
    title String @unique
    @@map("posts")
    @@schema("app")
  }

  model PostSnapshot {
    id     Int    @id @default(autoincrement())
    title  String @unique
    bucket String
    @@map("posts")
    @@schema("analytics")
  }
  ```

  Tables are keyed on `(schema, name)` throughout, so two models may share a
  physical table name in different schemas. Query rendering qualifies only the
  table position of a statement — `FROM "analytics"."posts"` — and leaves column
  references bare, which every supported provider resolves through the implicit
  alias. Migrations emit `CREATE SCHEMA IF NOT EXISTS` before the first
  `CREATE TABLE` and never drop a schema; `db pull` introspects exactly the
  declared schemas and writes `schemas = [...]` and `@@schema` back out.

  `@@schema` is required on every block once `schemas` is declared rather than
  defaulting to the first entry, because `search_path` decides where an
  unqualified name lands at runtime. `schemas` is rejected for MySQL and SQLite.
  Exercised end to end against a live PostgreSQL by `examples/multi-schema`.

- Added implicit many-to-many relations. A relation declared as an array on
  both sides, with neither side naming `fields`/`references`, no longer needs a
  join model written by hand:

  ```text
  model Post {
    id   Int   @id @default(autoincrement())
    tags Tag[]
  }

  model Tag {
    id    Int    @id @default(autoincrement())
    posts Post[]
  }
  ```

  Nautilus synthesises the join table. It is called `_<A model>To<B model>` —
  `_PostToTag` here — or `_<relation name>` when the relation is named, and
  carries two columns `A` and `B`, `A` belonging to whichever side sorts first
  by `(model, field)`. Each is typed after the primary key it points at and
  cascades on delete and update, and the pair is the table's primary key, with
  an index on `B` so the relation reads as cheaply from either end. `db push`
  and migrations create and drop it like any other table.

  The join table is not part of any generated client: `Post` gets a `tags`
  list, `Tag` a `posts` list, and the nested writes of both are the way to make
  and break links — `create`, `createMany`, `connect`, `connectOrCreate` on a
  create, plus `disconnect`, `set`, `update`, `updateMany`, `delete` and
  `deleteMany` on an update. `connect` is idempotent: linking twice leaves the
  relation as it was rather than failing on the join table's key. The
  operations that reach existing children resolve the relation's members first
  and narrow to them, so a `where` of the caller's can only narrow the reach,
  never widen it to a row linked to another parent.

  Reads go through the join table in a single query: `include` (with `where`,
  `orderBy` and per-parent `take`/`skip`, and nesting under it), and
  `where: { tags: { some | none | every: ... } }`. The Rust client's generated
  `tags_some(...)` predicate carries the join table too, so the direct
  connector path compiles the same `EXISTS`.

  Both models need a single-field primary key, since each key has one column to
  land in; a composite one is a validation error that points at declaring the
  join table as a model instead. A model can hold a many-to-many with itself,
  which is the one case where the same relation `name` may appear twice inside
  one model. A many-to-many with a `view` is refused: a view is read-only, so
  its join table could never be created.

- Added `view` blocks. A `view` names a read-only relation the database owns —
  Nautilus queries it and never creates, alters, drops or writes to it:

  ```text
  view PublishedPost {
    id     Int    @id
    title  String
    views  Int
    author String

    @@map("published_posts")
  }
  ```

  A view reads exactly like a model: `findMany`, `findFirst`, `findUnique`,
  `where`, `orderBy`, `take`/`skip`, `count`, `aggregate`, `groupBy`,
  `stream_many` and `explain` all work against it. Every write method is
  refused by the engine with `'<View>' is a view and is read-only`, and the
  generated clients simply do not carry one: JavaScript and Python delegates
  have no `create`/`update`/`delete`/`upsert` attribute, and in Rust and Java
  calling one does not compile.

  Migrations leave a view alone. It never reaches DDL, `db push` neither
  creates nor drops it, and a live view is not proposed for deletion. Creating
  the view is the database's job — Nautilus only needs to be told its shape.

  `db pull` now emits a `view` block for every view it finds, so an
  introspected schema round-trips instead of losing them.

  Because a view carries no foreign key, it cannot take part in a relation: a
  relation field on a view, or a model relation pointing at one, is a
  validation error. `@@index`, `@@check`, `@default`, `@updatedAt`, `@computed`
  and `@check` are rejected on a view for the same reason — they describe
  storage a view does not have.

  `view` is now a keyword, so a model, field or enum named `view` has to be
  renamed or `@map`ped.

- Added nested writes. A relation field named in the `data` of `query.create` or
  `query.update` now carries an object of operations instead of a column value,
  and the whole call — parent row, related rows, and the foreign keys between
  them — runs as one atomic write:

  ```json
  { "model": "User",
    "data": { "email": "ada@example.com",
              "posts": { "create": [{ "title": "on engines" }] },
              "team":  { "connect": { "name": "analytical" } } } }
  ```

  Which operations a relation accepts depends on where the foreign key lives.
  The side that holds it takes `create`, `connect` and `connectOrCreate`, plus
  `update`, `disconnect` and `delete` on an update. The side pointed at takes
  `create`, `createMany`, `connect` and `connectOrCreate`, plus `disconnect`,
  `set`, `update`, `updateMany`, `delete` and `deleteMany` on an update. Names
  are accepted in the wire spelling and in snake_case, so a Python caller can
  write `connect_or_create`. A nested `create` payload may itself carry nested
  writes.

  Every operation is scoped to the row it hangs off: a `where` inside
  `updateMany` or `deleteMany` can only narrow the rows reached through the
  relation, never reach rows belonging to another parent. `update` and `delete`
  report `RecordNotFound` when they match nothing, rather than passing
  silently.

  A request that already carries a `transactionId` uses it and leaves the
  commit to its owner; otherwise the engine opens a transaction for the call and
  commits it, so a failing child rolls the parent back. On `query.update` the
  filter has to match exactly one row, since children have to be linked to a
  single parent key; a filter matching several is refused before anything is
  written.

  All four generated clients accept nested writes. JavaScript and Python forward
  `data` unchanged; Rust and Java get a typed nested-write input per relation.

  In Rust, `{Model}CreateInput` and `{Model}UpdateInput` grow a field per
  relation, holding a `{Model}{Relation}CreateNested` / `…UpdateNested` whose
  own fields are the operations. Filters are `nautilus_core::Expr`, payloads are
  the target's own input type, and `ConnectOrCreate` / `NestedUpdate` pair a
  filter with one:

  ```rust
  authors.create(AuthorCreateInput {
      email: Some("ada@example.com".to_string()),
      books: AuthorBooksCreateNested {
          create: vec![BookCreateInput { title: Some("on engines".to_string()), ..Default::default() }],
          connect: vec![Book::title().eq("on looms")],
          ..Default::default()
      },
      ..Default::default()
  })?;
  ```

  Nested writes span several statements in one transaction, which the direct
  connector path cannot run, so a create or update carrying one goes through the
  embedded engine regardless of `EngineMode`, and reports a clear error when the
  client is configured with `EngineMode::Never`. `upsert` refuses them: it
  writes one row with a single statement and has no place to run them from.

  In Java, `CreateInput` and `UpdateInput` grow a builder method per relation,
  taking a `Consumer` of the relation's nested-write builder:

  ```java
  db.author().create(data -> data
      .email("ada@example.com")
      .books(books -> books
          .create(book -> book.title("on engines"))
          .connect(book -> book.title("on looms"))));
  ```

- Added `import "<path>"` to the schema language. A schema file joins other
  files to itself by naming them, relative to its own directory; the path may
  be a `.nautilus` file or a directory of them. Imports are followed
  transitively, a file reached twice is joined once, and cycles terminate. A
  path that does not resolve is an error reported on the `import` line, and the
  files that were reached are still validated. Every command that loads a
  schema follows imports, so `--schema user.nautilus` now loads what that file
  imports as well; pointing `--schema` at a directory keeps working unchanged.

- A schema with more than one `datasource` block, or more than one `generator`
  block, is now rejected instead of silently using the first one. The error is
  reported on the second block and names the one that already claimed the slot.
  With `import` this is the guard that catches a path reaching another schema's
  root file rather than the shared models it was meant to pull in.

- `nautilus-lsp` understands multi-file schemas. An open document is assembled
  with everything it imports before being analysed, so a reference to a model or
  enum declared in another file resolves instead of being reported as unknown,
  completion offers imported declarations, and go-to-definition jumps into the
  file that holds the declaration. Diagnostics are published to the file each
  one belongs to rather than all landing on the open document. Unsaved buffers
  of imported files are used in place of what is on disk, editing an imported
  file re-analyses the documents that import it, and the server registers a
  `**/*.nautilus` watcher so a change made outside the editor is picked up. A
  file that imports nothing is still analysed on its own: sibling files are
  never joined implicitly.

- Added `query.updateMany` and `query.deleteMany`, engine methods that apply a
  filter to every matching row and answer with the affected-row count alone. No
  `RETURNING` projection is ever emitted, so the statement stays one round-trip
  regardless of how many rows it touches. `query.update` and `query.delete` keep
  their existing behaviour, including `returnData`.
- Added `query.aggregate`, which computes `_count` / `_avg` / `_sum` / `_min` /
  `_max` over the whole filtered set without a grouping key. It takes the same
  aggregate arguments as `query.groupBy` minus `by` and `having`, and always
  returns exactly one row — previously the same result needed a `groupBy` with a
  synthetic key. A request naming no aggregate at all is rejected.
- Added `query.explain`, which renders the statement a `findMany` with the given
  arguments would run and hands it to the database's own `EXPLAIN`
  (`EXPLAIN (FORMAT JSON)` on PostgreSQL, `EXPLAIN FORMAT=JSON` on MySQL,
  `EXPLAIN QUERY PLAN` on SQLite). The response carries the rendered SQL, the
  bound parameters in placeholder order, and the plan rows, so the generated SQL
  is inspectable without falling back to `rawQuery`. `analyze` runs the
  statement for real timings where the backend supports it.
- Added `engine.metrics`, a snapshot of the engine's runtime counters: plan
  cache entries, hits, misses and evictions per section; pool size and idle
  connections; open interactive transactions; and per-method call, error and
  latency counters. Passing `reset` zeroes the cumulative counters after reading
  them. Until now none of this was observable from outside the process — the
  plan cache in particular could degrade with no external signal.
- The generated Rust, Java, JS/TS and Python clients now expose the engine
  methods above. Each model delegate gains `updateMany` (affected-row count,
  never a `RETURNING` projection), `aggregate` (one row over the whole filtered
  set) and `explain`; the Rust client spells the count-only delete
  `delete_many_count`, since its `delete_many` already reads the deleted rows
  back. `deleteMany` now calls `query.deleteMany` on its default, non-returning
  path instead of `query.delete`. The client object itself gains `$metrics` (JS),
  `metrics` / `sync_metrics` (Python), `metrics` (Java, Rust).
- Added `query.upsert`, a native engine method that performs an upsert as a
  single atomic statement: `INSERT ... ON CONFLICT ... DO UPDATE` on PostgreSQL
  and SQLite, `INSERT ... ON DUPLICATE KEY UPDATE` on MySQL. The generated
  Python, JS/TS and Java clients now call it directly, and the Rust client uses
  it whenever the embedded engine is available. Previously every client composed
  `upsert` from a lookup followed by an update or a create, which left a race
  window between the two round-trips. The request's `where` must name exactly
  the columns of one unique constraint (or the primary key) — that column list
  becomes the conflict target — and `create` must supply a value for each of
  them; anything else is rejected with a filter error instead of silently
  matching another index. MySQL has no `RETURNING`, so the engine reads the row
  back with a follow-up select when `returnData` is set: only the read is a
  second round-trip, the write stays atomic.
- Added a server-side statement timeout, configurable per datasource through
  `ConnectorPoolOptions::statement_timeout`, `EnginePoolOptions::statement_timeout_ms`,
  the engine's `--statement-timeout-ms` flag, and the `statementTimeoutMs` /
  `statement_timeout_ms` pool option on the generated JS and Python clients. It
  maps to `statement_timeout` on PostgreSQL (sent in the startup packet) and to
  `max_execution_time` on MySQL (set once per pooled connection); SQLite has no
  equivalent and ignores it. This is the only cancellation that reaches the
  database: `request.cancel` aborts the engine-side task but leaves a running
  query holding its connection, which is now stated in the documentation of both
  the protocol method and the transport handler.
- Added `Change::risk()` and `Change::describe()` on the migration `Change`
  enum, so a change's risk classification and its user-facing description live
  next to the variant they describe. `describe()` returns the new
  `ChangeDescription` struct (sigil, subject, annotation) and replaces the
  parallel match the CLI kept in its TUI module. The free function
  `change_risk()` is retained and now delegates to `Change::risk()`.
- Added structured logging to the engine, replacing the unconditional
  `eprintln!` diagnostics. Records are emitted on stderr through `tracing` and
  filtered by `NAUTILUS_LOG` (falling back to `RUST_LOG`, defaulting to
  `nautilus_engine=info`), so per-request transaction lifecycle events now sit
  at `debug` instead of being printed on every call.
- Added a slow-statement log to the engine, enabled by setting
  `NAUTILUS_SLOW_QUERY_MS`. Statements running past the threshold are logged on
  the `nautilus_engine::slow_query` target with their SQL text, operation tag
  and duration. Unset — the default — the timing path is skipped entirely.
- Added `max_concurrent_requests` to `EnginePoolOptions`, exposed as
  `nautilus engine serve --max-concurrent-requests`, the engine
  `--max-concurrent-requests` flag, and `maxConcurrentRequests` /
  `max_concurrent_requests` on the generated JS and Python clients. The engine
  transport now admits at most this many handlers at once instead of spawning a
  task per input line, so a client that pipelines faster than the engine drains
  no longer grows the task set without bound. Unset, the limit is four times the
  configured pool size.

- Added pgvector nearest-neighbor search to the generated Rust client, closing
  the last client parity gap: `FindManyArgs::nearest` is now honoured on the
  direct SQL path and ordered by the pgvector distance operator, and each model
  exposes one `{field}_nearest(query, metric)` constructor per `Vector(dim)`
  field so the searched field is checked at compile time. The restrictions match
  the engine — a positive `take` is required, and `nearest` rejects `cursor`,
  `distinct` and backward pagination.
- Added the `onUpdateMany` CRUD hook to all four generated clients, closing the
  asymmetry with `deleteMany`, which has exposed `onDeleteMany` since events
  were introduced. `updateMany` now runs the same before/after/error chain as
  every other write: `Model.onUpdateMany` in JS/TS and Python, the
  `@OnUpdateMany` annotation in Java, and `#[on_update_many(Model)]` — backed by
  `EventRegistry::on_update_many` and `CrudOperation::UpdateMany` — in Rust. The
  handler context carries the affected-row count as its result, and a
  `StopPropagation` carrying no result defaults to a count of `0`. `aggregate`
  and `explain` stay deliberately event-free, consistent with `count`, `groupBy`
  and `findMany`.
- Added multi-file schemas: pointing `--schema` at a **directory** assembles
  every `.nautilus` file in it, in lexicographic order, into one schema.
  Declaration order across files does not matter — a model in `post.nautilus`
  may reference an enum in `enums.nautilus` — and diagnostics still name the
  file, line and column the developer wrote rather than an offset into the
  assembled source. `nautilus format` on a directory formats each file
  separately. Pointing `--schema` at a single file, and omitting it altogether,
  behave exactly as before.
- Added `@ignore` and `@@ignore`, which declare that a column or a table exists
  in the database but that Nautilus does not manage it. An ignored declaration
  is left out of the generated client and out of every migration: it is never
  created, altered or dropped, and neither are the indexes, foreign keys and
  `CHECK` constraints that reference it. This is what makes `db pull` safe to
  push back on a database Nautilus did not create — a column whose type has no
  Nautilus spelling used to round-trip as `String`, so the next `db push`
  proposed rewriting `interval`, `money` or `int4range` to `text`. `db pull` now
  emits `@ignore` on such columns, and `@@ignore` on a table whose primary key
  or whose required column with no default is one of them.
- Added partial indexes: `@@index([...], where: <predicate>)` renders a
  `CREATE INDEX ... WHERE <predicate>` so the index only covers the matching
  rows. The predicate uses the same boolean expression language as `@check` /
  `@@check` and is resolved against physical column names, so `@map`-ed fields
  work. PostgreSQL and SQLite support it; MySQL has no equivalent syntax and the
  validator rejects the attribute there rather than silently widening the index.
  `db pull` reads the predicate back (`pg_index.indpred` on PostgreSQL, the
  stored `CREATE INDEX` text on SQLite) and writes it out as `where:`, and the
  diff compares predicates in normalised form so a database that re-renders its
  own predicate does not produce an endless drop/recreate cycle.
- Added `nautilus_core::ExtensionScalar`, the marker a generated client
  implements on its PostgreSQL extension wrappers (pgvector, PostGIS, citext,
  hstore, ltree) to opt them into array encoding and decoding. The orphan rule
  keeps a generated crate from writing those conversions itself, so they live in
  `nautilus-core` keyed on this marker.
- Schema tooling now documents the declarations this release adds. Hovering
  `schemas` in a datasource, `@@schema("...")` on a model or a view, `@ignore`
  on a field or `@@ignore` on a model explains what each one means, where it
  applies and what it does to migrations, with an example. The VS Code
  extension gains snippets for `view` and `type` blocks, a PostgreSQL
  datasource spanning several schemas, and `@@schema`, `@ignore`, `@@ignore`,
  `@check`, `@@check`, `@computed` and `@updatedAt`, and highlights `view`
  blocks and the `schemas` config key the way it already highlighted the rest.

### Changed

- Schema imports now validate their filesystem targets: a path may resolve to
  a `.nautilus` file or a directory containing `.nautilus` files. Missing paths,
  files with another extension, and directories without schema files report an
  error on the `import` declaration. LSP completion inside an import string
  reads the importing file's directory, offers folders as targets or for path
  navigation, filters out non-schema files, and inserts the selected relative
  path; `/` and `\\` also trigger another completion pass while navigating.
- The workspace now declares `rust-version = "1.92"`, so an older toolchain
  reports an unsupported-version error instead of failing later with unrelated
  compilation errors.
- Template rendering in the code generators now returns an error instead of
  panicking. A regressed template used to abort `nautilus generate` with a Rust
  backtrace that did not name the template; the failure is now reported as a
  CLI error naming it. The generator entry points that render templates —
  `generate_all_models`, `generate_all_python_models`, `generate_all_js_models`,
  `generate_java_client`, the enum / composite type / extension file
  generators and the per-language client and `__init__` generators — return
  `Result` accordingly.
- Array includes carrying `take` or `skip` are now loaded by the same single
  batched query as unpaginated includes, using
  `ROW_NUMBER() OVER (PARTITION BY <child fk> ORDER BY ...)` to bound each
  parent's children independently. The previous per-parent fallback issued one
  query per parent row, so `include: { posts: { take: 3 } }` over 100 parents
  cost 100 queries and now costs one. To-one relations and a negative `take`
  still take the per-parent path. Window functions require PostgreSQL >= 8.4,
  MySQL >= 8.0 or SQLite >= 3.25.
- The engine read-plan cache now reclaims its least-recently-used entries a
  batch at a time instead of ranking all 1024 slots on every insert at
  capacity. The recency scan runs under the write lock with every reader
  blocked, so a saturated cache now pays for it once per batch rather than on
  each miss. The cap is unchanged; evictions are logged at `debug`.
- The four code generation backends now share a single language-neutral
  `ModelView` of each model instead of each walking the IR on its own. Primary
  key membership, numeric and orderable classification, enum / composite type /
  extension imports, relation foreign key resolution and composite order-by
  paths are computed once and mapped per language, so a new field kind is added
  in one place rather than four. Generated output is unchanged.
- The code generation backends now name a generated file with the shared
  `GeneratedFile` alias — a path relative to the output directory and its
  contents — instead of repeating `(String, String)` at every boundary, and
  `write_js_code` takes a single `JsOutput` struct in place of thirteen
  positional arguments, so the halves of the JavaScript output that may be
  absent are named at the call site. Generated output is unchanged; a caller of
  `write_js_code` outside the CLI has to pass the struct.

### Fixed

- The JavaScript and Python clients now prepare an `include` node the way they
  prepare the arguments of a top-level read. Both used to walk the include tree
  as a plain object, recursing into every value they found, so a nested
  `where` never reached the filter preparation the same `where` gets at the top
  level. Three things followed, two of them silently:

  ```js
  // the Date became {} on the wire, and the include matched nothing
  db.author.findMany({ include: { posts: { where: { publishedAt: { gt: new Date(...) } } } } });
  // `equals` reached the engine untranslated, which only knows `eq`
  db.author.findMany({ include: { posts: { where: { title: { equals: 'looms' } } } } });
  // a lone orderBy object was rejected: "orderBy must be an array"
  db.author.findMany({ include: { posts: { orderBy: { title: 'asc' } } } });
  ```

  A `Date`, a `Buffer` and any value with a `toWire()` were rebuilt field by
  field and lost, `equals` was never mapped to `eq`, mapped column names were
  left unresolved, and the guard that asks for `{ equals: ... }` on a JSON
  column never fired. An include node is now prepared by the model it loads —
  its own field map, its own serializers — and a lone `orderBy` object becomes
  the one-element list the engine expects, at every depth. The TypeScript
  declaration of a nested `orderBy` widens to `OrderByInput | OrderByInput[]`
  to match the top-level one it always accepted in fact.

  Rust and Java were unaffected: one passes a typed `IncludeRelation`, the other
  builds the node through its DSL, so neither could carry an unprepared value
  into one.

- The generated Rust client no longer loses the result of `create`, `update` and
  `delete` on MySQL. Without `RETURNING` the direct connector path gets no rows
  back from the statement, so a create failed with "Expected exactly one row,
  got 0" and an update or a delete answered with an empty list even though it
  had written. These three now go through the embedded engine on a dialect
  without `RETURNING`, which reads the written rows back on the connection that
  wrote them. PostgreSQL and SQLite are unaffected.

- `query.create`, `query.update` and `query.delete` now return the rows they
  wrote on MySQL. MySQL has no `RETURNING`, so the statement was rendered
  without one and `returnData: true` answered with `{"count": 0, "data": []}` —
  a generated JavaScript or Python client raised "returned no data" on every
  create. The engine now reads the affected rows back on the same connection,
  inside a transaction so the read cannot land on a different one:
  `LAST_INSERT_ID()` for a generated key, the supplied key otherwise, and the
  primary keys captured before the statement for an update or a delete. A create
  whose key is neither supplied nor an `AUTO_INCREMENT` column is refused with
  an error naming the column, instead of silently returning nothing. PostgreSQL
  and SQLite keep using `RETURNING` and are unaffected. `query.createMany` still
  returns no rows on MySQL: a multi-row insert reports only the first generated
  key, and MySQL does not guarantee the rest are contiguous.
- `db reset` and `db drop` no longer fail on SQLite when the tables reference
  each other. The drops run in a transaction, where SQLite ignores
  `PRAGMA foreign_keys`, so dropping tables in name order hit
  `FOREIGN KEY constraint failed` as soon as a child table outlived its parent.
  The statements now open with `PRAGMA defer_foreign_keys = ON`, which holds the
  checks until commit — by which point no table is left to reference another.
- `db pull` no longer writes `@check(...)` expressions that the schema parser
  rejects. A live `CHECK` the expression language cannot represent — `IS NULL`,
  `LIKE`, a function call, a typed literal such as `interval '0'` — used to be
  copied out as raw database text, and the pulled schema then failed to parse at
  all. Such a constraint is now emitted as a quoted raw predicate
  (`@check("uptime IS NULL OR uptime > interval '0'")`), which parses, formats
  and pushes back verbatim, so pulling and pushing an existing database stays a
  no-op. The same form is accepted in hand-written schemas as the escape hatch
  for provider-specific predicates in `@check`, `@@check` and
  `@@index(..., where:)`; nothing inside it is resolved, so its identifiers are
  database column names and `@map` does not apply to them.
- A string literal inside a `@check`, `@@check` or `@@index(where:)`
  expression now keeps an embedded quote when it is written out. The quote was
  rendered unescaped, so `label <> 'O''Reilly'` came back from `db pull` as
  `label <> 'O'Reilly'` — a schema that no longer parsed and SQL that no longer
  ran. Schema text and SQL both double the quote, and schema text additionally
  escapes backslashes, which start an escape sequence there but not in SQL.
- A parenthesised expression whose first parenthesis closes before the end is no
  longer mangled when a `CHECK` or `DEFAULT` is normalised. PostgreSQL reports
  `((notes IS NULL) OR (char_length(notes) > 3))`, and stripping "balanced"
  outer parentheses turned it into `notes IS NULL) OR (char_length(notes) > 3`,
  because the check only required the parentheses to balance overall. Quotes are
  honoured too, so a parenthesis inside a string literal no longer counts.
- `db pull` now rewrites a MySQL `CHECK` clause into executable SQL.
  `information_schema` reports it with every quote and backslash escaped one
  extra time and with a charset introducer on each literal
  (``upper(`code`) like _utf8mb4\'DEV-%\'``); pushing that text back failed
  with error 1064, and the introducer also stopped an `IN` list of literals from
  round-tripping as an expression.
- Boolean literals spelled `TRUE` / `FALSE` are now accepted in `@check`,
  `@@check` and `@@index(where:)` expressions. Both the formatter and `db pull`
  render booleans in that SQL-style upper case, but only the lower-case
  spellings were lexer keywords, so a formatted or pulled schema containing a
  boolean comparison failed to re-validate with "references non-existent field
  'TRUE'".
- `_avg` and `_sum` results now decode in the generated Rust client on
  PostgreSQL. PostgreSQL computes `AVG` — and `SUM` over exact numerics — as
  `numeric`, which the engine puts on the wire as a JSON string so no precision
  is lost; the client decoded that as a `String` and failed with a type error.
  This affected `group_by` as well as the new `aggregate`.
- The generated Rust client's engine-only operations (`count`, `groupBy`,
  `aggregate`, `updateMany`, `deleteMany`, `explain`) now run under
  `EngineMode::Auto` as well as `Always`. They have no direct-connector
  equivalent, so they only need to know that an engine may be built, not that
  the mode prefers the engine for simple CRUD.
- Fixed `db push` never converging on MySQL when a model has a `Boolean`
  `@default(...)`. The DDL generator wrote `DEFAULT TRUE`, but MySQL stores
  booleans as `tinyint(1)` and reports the default back as `1`, so every push
  compared `true` against `1` and re-applied the same `DEFAULT` change forever.
  MySQL now emits `1`/`0`, matching what it reports and what SQLite already did;
  PostgreSQL, which has a real boolean type, keeps `TRUE`/`FALSE`.
- Fixed `db pull` writing a schema that fails validation when a MySQL table has
  a boolean column with a default. `tinyint(1) DEFAULT '1'` was rendered as
  `Boolean @default(1)`, which the validator rejects as a type mismatch; a
  boolean column's `1`/`0` default is now rendered as `true`/`false`.
- Fixed `db pull` dropping `@default(autoincrement())` from MySQL keys. MySQL
  leaves `COLUMN_DEFAULT` empty on an `AUTO_INCREMENT` column, so there was no
  default expression to infer the key from the way PostgreSQL's `nextval(...)`
  allows, and pulling then pushing would have removed the attribute from the
  table. The pulled schema is now a faithful round-trip.
- Fixed `@default(autoincrement())` on MySQL, which was silently dropped: the
  DDL generator handled SQLite (`INTEGER PRIMARY KEY AUTOINCREMENT`) and
  PostgreSQL (`SERIAL`/`BIGSERIAL`) but had no MySQL branch, so the column was
  created as a plain `INT NOT NULL` and every insert that did not set the key
  explicitly failed with MySQL error 1364. MySQL primary keys now get
  `INT`/`BIGINT NOT NULL AUTO_INCREMENT`. `autoincrement()` outside a
  single-column primary key has no MySQL spelling and is now reported as a
  validation error instead of producing a table that rejects its own inserts.
- Fixed MySQL column rewrites stripping `AUTO_INCREMENT` from a primary key. A
  type, nullability, or default change restates the whole column through
  `MODIFY COLUMN`, and the restated definition omitted the attribute.
- `db push` now repairs a MySQL table created before the above fix. The live
  schema records whether a column is `AUTO_INCREMENT`, and a mismatch against
  the schema is reported as the new safe `Change::AutoIncrementChanged` and
  applied as a `MODIFY COLUMN`. The check is MySQL-only: PostgreSQL carries the
  same idea in the column's `nextval(...)` default and SQLite in the inline
  `INTEGER PRIMARY KEY AUTOINCREMENT`, neither of which can drift from the
  schema this way.
- `db pull` no longer writes the database password into the schema it
  generates. The resolved connection string was embedded in the datasource
  block, in a file that normally gets committed; the pulled schema now points
  at `env("NAME")`, reusing the source schema's own variable when it has one.
- `db pull` reconstructs MySQL enums. A column enum lives inline in the type
  (`enum('DRAFT','PUBLISHED')`) and came back as a plain `String`, so pushing a
  pulled schema back proposed a destructive downgrade of every enum column to
  `varchar`. Columns sharing a variant list share one declaration, named after
  the first table and column that introduce it.
- A string literal is now accepted as the default of every text-backed native
  type (`VarChar`, `Char`, `Citext`, `Ltree`, `Xml`), which only `String`
  allowed. `db pull` emits exactly that for a `varchar` column with a default,
  so the pulled schema failed to validate with a type mismatch.
- `citext` and `ltree` columns are no longer compared case sensitively.
  A `citext` value travelled to the database as an untyped string, so
  PostgreSQL resolved `slug = $1` as `text = text` — a query for `slug-near`
  did not match a stored `Slug-Near`, silently defeating the point of the type.
  Both now travel as `Value::Extension` carrying their type name, so the
  dialect emits `$1::citext` exactly as it already did for enums. This applies
  to every client: the Rust one and, through the engine, JavaScript, Python and
  Java.
- MySQL string and enum defaults no longer produce a phantom change on every
  `db push`. `information_schema` reports the *value* of a literal default, so
  `@default("basic")` came back as `basic` and compared unequal to the
  generated `'basic'` forever.
- The MySQL schema inspector works again on MySQL 8, so `db pull` and any
  `db push` against a database that already has tables no longer fail with
  `no column found for name: table_name`. MySQL reports `information_schema`
  column labels in upper case and their values as `VARBINARY`, so the queries
  now alias and `CAST(... AS CHAR)` every column they read. A first push
  against an empty database was unaffected, which is why this went unnoticed.
- `db push` is idempotent again for composite-typed and `decimal` columns.
  Introspection reports `address` and `decimal(6,2)` where the DDL generator
  writes `"address"` and `decimal(6, 2)`, and the diff compared the two
  spellings literally, so every push after the first proposed a destructive
  `TypeChanged` for a column that had not changed.
- Generated JavaScript clients decode arrays of extension types (`Citext[]`,
  `Vector[]`, …) instead of leaving a function on the model. The array coercer
  was interpolated into the assignment without being applied, so the field held
  an arrow function that `JSON.stringify` dropped and every read silently lost
  the column.
- Generated JavaScript and Python clients can write SQL NULL into a nullable
  extension column. The extension coercers only know how to build a value and
  rejected `null` / `None` with `Unsupported Citext input`, even though the
  declared input type allows it.
- PostgreSQL `INSERT` and `UPDATE` now cast a bound parameter to its column
  type, the way the `WHERE` and `SELECT` paths already did. Values that bind as
  text — pgvector, PostGIS and JSON — were rejected by the server with
  `column "…" is of type vector but expression is of type text`, which made a
  `Vector`, `Geometry`, `Geography` or `jsonb` column impossible to write to.
- A pgvector `vector` column now decodes from the binary wire format the
  extended protocol returns. Reading one back failed with
  `Failed to decode VECTOR: invalid utf-8 sequence`, because the decoder always
  treated the payload as a text literal.
- The engine read-plan cache no longer becomes a permanent no-op after a handler
  panic. The transport converts panics into JSON-RPC errors rather than aborting,
  so a panic taken while the cache lock was held poisoned it for the rest of the
  process lifetime and silently disabled plan reuse with no error surface.
- The engine transport now rejects a request line above 64 MiB instead of
  buffering it, so a malformed writer can no longer grow the read buffer without
  bound.
- Generated Python clients for a model with a `Vector(dim)` field are now valid
  Python. Tera whitespace control stripped the indentation off the `nearest`
  argument block in `find_many`, `find_first` and `find_unique`, so the module
  failed to import with an `IndentationError`.
- Generated Rust clients that use a PostgreSQL extension type now compile. The
  extension wrappers carried `impl From<Option<Wrapper>> for Value`,
  `impl From<Vec<Wrapper>> for Value` and `impl FromValue for Vec<Wrapper>`,
  all of which the orphan rule rejects from the generated crate, so any schema
  declaring a `Vector`, `Citext`, `Ltree`, `Hstore`, `Geometry` or `Geography`
  column produced a client that failed to build. `Option<T>` conversion is now a
  single generic impl in `nautilus-core` and the array conversions go through
  [`ExtensionScalar`].
- Enum, composite type and relation imports in generated model files are now
  emitted in a stable order. They were collected in a `HashSet`, so two runs of
  `nautilus generate` over the same schema could produce files that differed
  only in the order of their import lines.
- The VS Code extension no longer highlights `cuid()` and `dbgenerated()` as
  built-in functions. The schema language has neither, so a schema using those
  names as anything else was coloured as if Nautilus knew them.

## Version 1.3.5

### Added

- Added `@default(uuidv7())` for PostgreSQL, generating native `uuidv7()` column
  defaults so time-ordered UUID primary keys are produced by the database on
  insert. The schema validator rejects `uuidv7()` on non-`Uuid` fields and on
  providers without native support (MySQL/SQLite), and DDL generation errors for
  those providers rather than emitting invalid SQL. When the schema has no
  datasource with a recognized provider to validate against, `uuidv7()` produces
  an analysis warning instead, since it is PostgreSQL-only.

### Fixed

- Versioned `migrate apply`, `rollback`, and `status` now work on PostgreSQL.
  The migration tracker rendered `?` bind placeholders, which PostgreSQL rejects
  with a syntax error, so no versioned migration could be applied (`db push` was
  unaffected). Bind placeholders are now provider-aware (`$1` for PostgreSQL,
  `?` for MySQL/SQLite).
- Down migrations generated from a schema diff now drop tables in reverse
  dependency order. Rolling back a migration that creates a parent table before a
  child table holding a foreign key no longer fails with a dependency error.
- Down `DROP TABLE` reversals on PostgreSQL now use `CASCADE`, consistent with
  the other drop paths, so a rollback also clears objects that came to depend on
  a created table (for example views) outside the migration.

## Version 1.3.4

### Added

- Added a bounded LRU read-plan cache for repeated `findUnique`, `findFirst`,
  and cacheable `findMany` request shapes, reusing rendered SQL and row hints
  while binding fresh parameters per call.
- Added borrowed `Value` serializers, including `PlainValueRef`, so row payloads
  and tagged values can be serialized without building intermediate JSON trees.
- Added Criterion benchmark coverage for row access and decoding, value
  serialization, SQL rendering, schema parsing, row JSON serialization, and
  include hydration.

### Changed

- RPC request params are now kept as `RawValue` and deserialized directly into
  each handler's concrete parameter type, reducing duplicate JSON parsing and
  centralizing invalid-params error reporting.
- Row decoding and JSON output hot paths now avoid more cloning by batching
  connector decodes, sharing column-name metadata across rows, and serializing
  borrowed values directly.
- Include hydration now groups relation results more efficiently and uses
  bounded concurrency for follow-up include loads.
- PostgreSQL row streaming and query execution paths now do less per-row and
  per-request work on repeated read workloads.
- Shared crate dependencies are now centralized in the workspace manifest, and
  internal handler visibility has been narrowed while keeping benchmark helpers
  available.

### Fixed

- UUID-shaped strings now use a fast shape check before parsing, preserving UUID
  binding behavior for PostgreSQL parameters without attempting parses for
  ordinary strings.

## Version 1.3.3

### Added

- Added nested composite-field ordering via dotted `orderBy` paths, with typed generated client support across Rust,
  JavaScript/TypeScript, Python, and Java.
- Composite-field ordering now renders through native PostgreSQL composite
  attributes and JSON path extraction for SQLite/MySQL, including numeric casts
  for MySQL JSON-backed composite fields.

### Fixed

- MySQL JSON columns now decode into protocol JSON values instead of raw strings,
  preserving JSON-backed composite payloads in query results.

## Version 1.3.2

### Fixed

- PostgreSQL composite columns returned in the binary protocol format are now
  decoded before runtime normalization, fixing Python client reads and
  `RETURNING` results for native composite fields.
- Generated Python composite `TypedDict` helpers now import from
  `typing_extensions` on Python versions before 3.12, keeping Pydantic v2
  model construction compatible with Python 3.11.

## Version 1.3.1

### Added

- Added PostgreSQL native composite type support, including schema `type`
  blocks, create/update binding, row decoding, and generated client type
  support across Rust, JavaScript/TypeScript, Python, and Java.
- Migrations can now create, drop, introspect, serialize, and reparse
  PostgreSQL composite types and composite arrays, while SQLite and MySQL keep
  composite fields on the JSON storage path.
- Schema tooling now understands composite type declarations in parsing,
  validation, formatting, completion, hover, and go-to-definition flows.

### Fixed

- Composite type `@@map` and field `@map` names are now preserved through IR,
  DDL generation, migration serialization, runtime conversion, and generated
  code.
- PostgreSQL composite type names are now quoted consistently in generated DDL
  and runtime casts, so mapped mixed-case SQL type names work correctly.
- Composite type validation now rejects unsupported model/field attributes and
  nested composite references with clearer diagnostics.

## Version 1.3.0

### Added

- Added a cross-language CRUD event system for generated JavaScript/TypeScript,
  Python, Java, and Rust clients, with before, after, and error phases for
  create, createMany, update, delete, and deleteMany operations.
- Generated clients now expose typed event contexts and registration APIs with
  shared per-operation state, transaction metadata, handler priorities, and
  stop-propagation/default-result handling.
- Java code generation now emits event annotations and an `EventRegistry` wired
  through generated clients, while Rust code generation now emits an events
  runtime and includes the new `nautilus-events-macros` workspace crate.

### Fixed

- Generated JavaScript/TypeScript and Python input types now preserve schema
  nullability for create, update, and where inputs.
- Nullable extension-backed fields now allow explicit `null`/`None` values in
  generated filter input expressions.

### Changed

- Python composite types are now emitted as `TypedDict` declarations instead of
  dataclasses.
- Updated the JavaScript/TypeScript install command to the
  `@y0gm4/nautilus-orm` package scope.
- Refreshed lockfile dependencies, including `rkyv`/`rkyv_derive` 0.8.16,
  `getrandom` 0.3.4, and the new `hashbrown` 0.17.1 entry.

## Version 1.2.3

### Added

- Added GitHub-backed CLI update checks and shared release metadata helpers.
- Added array default literal support across schema validation, DDL rendering,
  code generation, formatting, IR, and tests.

### Changed

- `@relation` now accepts a positional relation name in addition to the
  existing named argument form.
