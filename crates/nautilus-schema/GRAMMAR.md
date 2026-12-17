# Nautilus Schema Language Grammar

This document defines the complete grammar for the schema language used in Nautilus. The grammar is specified in Extended Backus-Naur Form (EBNF).

## Notation

- `::=` means "is defined as"
- `|` separates alternatives
- `[ ... ]` indicates optional elements (zero or one)
- `{ ... }` indicates repetition (zero or more)
- `( ... )` groups elements
- `'...'` denotes literal terminals (keywords, operators)
- `"..."` denotes string literals
- `Ident`, `String`, `Number` are terminal tokens from the lexer

## Schema Structure

### Top-Level

```ebnf
Schema ::= Declaration* EOF

Declaration ::= ImportDecl
              | DatasourceDecl
              | GeneratorDecl  
              | ModelDecl
              | ViewDecl
              | TypeDecl
              | EnumDecl
              | RoutineDecl
              | JobDecl

Newline ::= '\n' | '\r\n'
```

### Multiple Files

A schema may be split across several `.nautilus` files in one directory. Point
`--schema` at the directory instead of at a file and every `.nautilus` file
directly inside it is assembled, in lexicographic filename order, into a single
schema:

```
schema/
  00-datasource.nautilus   datasource + generator
  enums.nautilus           enum Role { ... }
  user.nautilus            model User { role Role ... posts Post[] }
  post.nautilus            model Post { author User @relation(...) }
```

```bash
nautilus generate --schema ./schema
```

Order affects nothing but the assembled text: every reference is resolved by
name across the whole set, so a model may reference an enum or another model
declared in any file. The usual whole-schema rules still apply to the set as a
whole — one `datasource`, one `generator`, no duplicate declaration names.

Diagnostics report the file, line and column the developer wrote. `nautilus
format` given a directory formats each file separately rather than merging them.

Pointing `--schema` at a single file loads that file and everything it imports.

### Imports

```ebnf
ImportDecl ::= 'import' String Newline*
```

An `import` joins other schema declarations to this one. The path is relative
to the directory of the file that declares it and may name either a
`.nautilus` file or a directory containing `.nautilus` files:

```prisma
import "./enums.nautilus"
import "../shared"

model User {
  id    Int    @id @default(autoincrement())
  role  Role
  posts Post[]
}
```

Imports are followed transitively, a file reached twice is joined once, and
cycles are allowed (`a` importing `b` importing `a` loads both files once).
Importing is not scoping: the assembled set is one flat schema, so `import` says
*which files belong together*, not which names a file may use. A cycle is
therefore not an error but the honest shape of a mutual dependency — two models
with a relation between them each need the other's file.

What a schema may not have twice is a root: **more than one `datasource`, or
more than one `generator`, in the assembled set is an error**, reported on the
second block. That is what catches an import which reached another schema's
root file instead of the shared models it was meant to pull in.

An import naming a path that does not exist, a regular file whose name does not
end in `.nautilus`, or a directory containing no `.nautilus` files is an error
reported on the `import` line. The files that were reached are still validated,
so one broken path does not hide the rest of the schema.

This is also how an editor knows a file is part of a larger schema. The language
server assembles the open file with everything it imports before analysing it,
so a reference across files resolves and a diagnostic lands on the file that
holds it. Completion inside the quoted import path reads the filesystem and
offers directories as import targets or for navigation, plus `.nautilus` files.
A file that imports nothing is analysed on its own — sibling files in
the same directory are *not* joined implicitly, which is what keeps a directory
of alternative schemas (one per provider, say) from being merged into a pile of
duplicate declarations.

Every declaration except `import` may appear in any file of the set; the
whole-schema rules (one `datasource`, one `generator`, no duplicate names) apply
to the assembled set.

## Declarations

### Datasource

```ebnf
DatasourceDecl ::= 'datasource' Ident '{' Newline*
                   ConfigField*
                   '}' Newline*

ConfigField ::= Ident '=' Expr Newline*
```

**Example:**
```prisma
datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
  extensions = [pg_trgm, "uuid-ossp"]
  preserve_extensions = true
}
```

**Fields:**

| Field | Required | Values | Default | Description |
|-------|----------|--------|---------|-------------|
| `provider` | ✓ | `"postgresql"` \| `"mysql"` \| `"sqlite"` | — | Database provider |
| `url` | ✓ | string literal or `env("VAR")` | — | Runtime database connection URL |
| `direct_url` | — | string literal or `env("VAR")` | — | Direct admin/introspection URL |
| `extensions` | — | array of identifiers/string literals | `[]` | PostgreSQL-only extensions to install via `CREATE EXTENSION IF NOT EXISTS` before type/table DDL |
| `preserve_extensions` | — | boolean literal | `false` | PostgreSQL-only; preserve live extensions that are not listed in `extensions` instead of diffing them as drops |
| `roles` | — | non-empty array of identifiers/string literals | — | PostgreSQL-only; the roles whose privileges Nautilus manages, see `@@grant` and `#[execute]` |
| `manage_functions` | — | boolean literal | `false` | PostgreSQL-only; the managed schemas hold exactly the declared functions and procedures, see [Function and Procedure](#function-and-procedure) |
| `manage_triggers` | — | boolean literal | `false` | PostgreSQL-only; the managed tables hold exactly the declared triggers, see [@@trigger](#trigger) |
| `manage_jobs` | — | boolean literal | `false` | PostgreSQL-only, needs `pg_cron` in `extensions`; the role's named pg_cron jobs are exactly the declared ones, see [Job](#job) |
| `manage_default_privileges` | — | boolean literal | `false` | PostgreSQL-only, needs `roles`; the `roles` receive no default privileges in the managed schemas, see [@@grant](#grant) |

The `extensions` field is only valid when `provider = "postgresql"`. It accepts
both bare identifiers such as `pg_trgm` and quoted names such as `"uuid-ossp"`.
The `preserve_extensions` field is also PostgreSQL-only. When it is `true`,
Nautilus still creates missing declared extensions but does not propose dropping
extra live extensions.

### Generator

```ebnf
GeneratorDecl ::= 'generator' Ident '{' Newline*
                  ConfigField*
                  '}' Newline*
```

**Fields:**

| Field | Required | Values | Default | Description |
|-------|----------|--------|---------|-------------|
| `provider` | ✓ | `"nautilus-client-rs"` \| `"nautilus-client-py"` \| `"nautilus-client-js"` | — | Code-generation target language |
| `output` | — | string path | — | Output directory for generated files, relative to the file that declares the generator block |
| `interface` | — | `"sync"` \| `"async"` | `"sync"` | Whether to generate a synchronous or asynchronous client API |
| `recursive_type_depth` | — | positive integer | `5` | Depth of recursive include TypedDicts (Python client only) |

The `interface` fields:
- `"sync"` (default): generates plain `fn` / `def` methods. Rust delegates use
  `tokio::task::block_in_place`; Python delegates use `asyncio.run()`.
- `"async"`: generates `async fn` / `async def` methods with `.await` / `await`
  at every call-site.

The `recursive_type_depth` field controls how many levels of nested `include` TypedDicts
are generated for the Python client:
- Each depth level adds a `{Model}IncludeRecursive{N}` type and the corresponding
  `FindMany{Target}ArgsFrom{Source}Recursive{N}` types.
- At the maximum depth the `include` field is omitted, preventing infinite type recursion.
- Minimum accepted value is `1`. Values of `0` or below are treated as `1`.

**Example:**
```prisma
generator client {
  provider  = "nautilus-client-rs"
  output    = "../generated"
  interface = "async"
}
```

```prisma
generator client {
  provider            = "nautilus-client-py"
  output              = "../generated"
  interface           = "async"
  recursive_type_depth  = 3   // default is 5
}
```

Java also supports a dedicated generator shape:

```prisma
generator client {
  provider    = "nautilus-client-java"
  output      = "../generated-java"
  package     = "com.acme.db"
  group_id    = "com.acme"
  artifact_id = "db-client"
  mode        = "jar"
  interface   = "async"
}
```

The Java-only fields are `package`, `group_id`, `artifact_id`, and `mode`.

### Model

```ebnf
ModelDecl ::= 'model' Ident '{' Newline*
              ( FieldDecl | ModelAttribute Newline* )*
              '}' Newline*

FieldDecl ::= Ident FieldType FieldModifier? FieldAttribute* Newline*

FieldModifier ::= '?' | '!' | '[' ']' ( '?' | '!' )?

ModelAttribute ::= '@@' AttributeName AttributeArgs?
```

**Example:**
```prisma
model User {
  id        Int      @id @default(autoincrement())
  email     String!  @unique
  posts     Post[]
  profile   Profile?

  @@map("users")
  @@index([email])
}
```

### View

```ebnf
ViewDecl ::= 'view' Ident '{' Newline*
             ( FieldDecl | ModelAttribute Newline* )*
             '}' Newline*
```

A view has a model's body and parses into the same node, flagged as a view. It
names a read-only relation the database owns: Nautilus queries it and emits no
DDL for it, so the attributes that describe storage — `@@index`, `@@check`,
`@default`, `@updatedAt`, `@computed`, `@check` — are rejected on one, and a
view can take part in no relation, on either side, because it carries no
foreign key.

**Example:**
```prisma
view PublishedPost {
  id     Int    @id
  title  String
  views  Int
  author String

  @@map("published_posts")
}
```

### Composite Type

```ebnf
TypeDecl ::= 'type' Ident '{' Newline*
             FieldDecl*
             '}' Newline*
```

Composite `type` blocks define reusable embedded structures.

```prisma
type Address {
  street String
  zip    String      @map("zip_code")
  kind   AddressKind

  @@map("address_t")
}
```

**Constraints:**
- Fields inside `type` blocks may be scalar or enum types
- Nested composite types and model relations are not allowed
- Only `@map` and `@store(...)` are allowed on composite-type fields
- `@map("name")` renames the field inside the SQL composite type
- `@@map("name")` renames the SQL composite type itself (the only type-level
  attribute allowed); without it the type name is lower-cased

### Enum

```ebnf
EnumDecl ::= 'enum' Ident '{' Newline*
             EnumVariant*
             '}' Newline*

EnumVariant ::= Ident ('@map' '(' String ')')? Newline*
```

**Example:**
```prisma
enum Role {
  USER
  ADMIN
  MODERATOR @map("mod")
}
```

Use the schema name (`MODERATOR`) in defaults, enum predicates and generated
clients. Nautilus stores the mapped label (`mod`) in the database. Both the
schema names and the effective database labels must be unique within the enum.
PostgreSQL and MySQL introspection recover native enum labels. SQLite reports
its enum columns as text. MySQL native enum labels containing a backslash use
the standard MySQL string escaping mode (`NO_BACKSLASH_ESCAPES` disabled).

### Function and Procedure

```ebnf
RoutineDecl ::= RoutineAttribute* ( 'function' | 'procedure' ) Ident
                '(' ( Param ( ',' Param )* ','? )? ')' SignatureType?
                '{' Newline* String Newline* '}' Newline*

RoutineAttribute ::= '#' '[' Ident ( '(' AttributeArgs? ')' )? ']' Newline*

Param ::= Ident SignatureType ( '=' Expr )?

SignatureType ::= Ident ( '[' ']' )? | String
```

A `function` or `procedure` block declares a PostgreSQL routine. `function` and
`procedure` start a block only at the top level, so they remain valid field and
model names.

**Example:**
```prisma
#[language(plpgsql)]
#[volatility(Stable)]
#[security(Definer)]
#[search_path("")]
#[execute(to: [authenticated])]
function posts_by_author(author Int, max_rows Int = 20) Post[] {
  """
  BEGIN
    RETURN QUERY
      SELECT * FROM public.posts p
      WHERE p.author_id = author
      LIMIT max_rows;
  END;
  """
}

#[language(sql)]
procedure archive_posts(before DateTime) {
  "DELETE FROM posts WHERE created_at < before"
}
```

**Attributes:**

| Attribute | Applies to | Description |
|-----------|------------|-------------|
| `#[language(name)]` | both, required | The language: `sql`, `plpgsql` or any installed one |
| `#[volatility(Volatile \| Stable \| Immutable)]` | functions | Default `Volatile` |
| `#[security(Invoker \| Definer)]` | both | Whose privileges it runs with; default `Invoker` |
| `#[strict]` | functions | Returns NULL when an argument is NULL |
| `#[search_path(a, b)]`, `#[search_path("")]` | both | Sets `search_path` while it runs; `""` is the empty path |
| `#[schema("name")]` | both | Its schema, from the datasource `schemas` list |
| `#[execute(to: [role, ...])]` | both | The roles of the datasource `roles` that may call it |
| `#[client_name(name)]` | both | Its method name in the generated clients, in snake_case; each client spells it in its own convention |

An argument or return type is a scalar, an enum, a composite type, a model or a
view, the last two standing for their row type, with `[]` for an array. A
scalar becomes its PostgreSQL type without length or precision, because
PostgreSQL ignores them in a signature: `Int` is `integer`, `String` is `text`,
`DateTime` is `timestamp without time zone`. Any other type is written as a SQL
string, such as `"tsvector"`. As a return type, `Post[]` returns `SETOF` rows,
`Trigger` makes a trigger function, which `@@trigger` runs, and `Void` returns
nothing. A function
without a return type returns `Void`. A procedure has no return type.

An argument default is a literal or `dbgenerated("sql")`. Every argument after
one with a default needs a default. The body is the string inside the braces,
usually a `"""` string (see [Tokens](#tokens)). Nautilus passes it to
PostgreSQL unchanged, inside a dollar-quoted string.

A declared name owns every routine with that name in its schema. `db push`:

- creates the declared routines;
- runs `CREATE OR REPLACE` when the body, the defaults or an attribute differ;
- drops and creates again a routine whose kind, return type or argument names
  change, or that loses a default; PostgreSQL refuses this while a trigger,
  policy, default or view uses the routine;
- drops the other overloads of the name.

With `manage_functions = true` in the datasource, the managed schemas hold
exactly the declared routines. `db push` drops any other routine outside an
extension, and that drop needs `--accept-data-loss`.

Routines are compared with the catalog, with types as PostgreSQL spells them.
Line endings, trailing whitespace and shared indentation in a body do not count.

A new routine loses the `EXECUTE` that PostgreSQL gives `PUBLIC`. The roles of
the datasource `roles` get exactly what `#[execute]` gives them. With `roles`,
`db push` keeps their `EXECUTE` in line, and revoking it needs
`--accept-data-loss`. Roles outside the list are never touched, and a routine
that is created again gets their grants back.

Order in the plan:

- A routine that a default, computed column, check, index predicate or policy
  calls is created before the tables.
- A routine that uses a table's row type is created after them.
- A routine comes after the routines its body names.

`db pull` writes the routines outside extensions. It keeps `manage_functions`
from the schema it rewrites. A routine the language cannot declare becomes a
`//` comment that gives the reason: OUT, INOUT or TABLE arguments, VARIADIC, a
SQL-standard body, unnamed arguments, or a setting other than `search_path`.
`db reset` and `db drop` drop the inspected routines.

The generated clients call every routine except trigger functions and those
that take a table's row as an argument (see the
[README](../../README.md#postgresql-functions-and-procedures)). A routine's
method is its name in the client's convention, or the name `#[client_name]`
gives it. Routines that share a method are its overloads, which the schema's
generator must be able to tell apart: Python and JavaScript by the names of the
arguments a call passes, Java by the types of the arguments without a default.
The Rust client has no overloads. A function that returns a model's rows can
also be the `source` of that model's reads, which then take their rows from it
(see the [README](../../README.md#a-function-as-the-rows-of-a-read)).

PostgreSQL only. These are errors:

- a routine on MySQL or SQLite;
- a missing `#[language]`, or an attribute written twice;
- `#[volatility]` or `#[strict]` on a procedure;
- an unknown type, or `Trigger` or `Void` as an argument type;
- a SQL function that returns `Trigger`, or a trigger function with arguments;
- the same name and argument types declared twice, or an argument declared
  twice;
- a missing default after an argument with one, or a default that is neither a
  literal nor `dbgenerated`;
- `#[execute]` without `roles`, or with a role `roles` does not list;
- `#[schema]` breaking the rules of `@@schema`;
- `#[search_path("")]` listed with schemas;
- a name longer than 63 bytes;
- a `#[client_name]` that is not snake_case;
- two routines of one kind that are the same method in the generator's client
  and that its language cannot tell apart, or a routine whose name gives no
  method name.

A length or precision in a signature type, a role listed twice in
`#[execute]` and `#[client_name]` on a trigger function are warnings.

### Job

```ebnf
JobDecl ::= JobAttribute* 'job' ( Ident | String )
            '{' Newline* String Newline* '}' Newline*

JobAttribute ::= '#' '[' ( 'schedule' '(' String ')' | 'active' '(' Boolean ')' ) ']' Newline*
```

A `job` block declares a [pg_cron](https://github.com/citusdata/pg_cron) job:
SQL that the database runs on a schedule. The name is an identifier, or a
string for a name that is not one. The body is the SQL command, as a string;
Nautilus passes it to pg_cron unchanged. `job` starts a block only at the top
level, so it remains a valid field and model name.

**Example:**
```prisma
datasource db {
  provider   = "postgresql"
  url        = env("DATABASE_URL")
  extensions = [pg_cron]
}

#[schedule("0 3 * * *")]
job nightly_cleanup {
  """
  DELETE FROM sessions
  WHERE expires_at < now()
  """
}

#[schedule("*/5 * * * *")]
#[active(false)]
job "refresh-stats" {
  "CALL refresh_stats()"
}
```

**Attributes:**

| Attribute | Description |
|-----------|-------------|
| `#[schedule("…")]` | Required. When the job runs, in pg_cron's syntax |
| `#[active(false)]` | Declares the job paused: pg_cron keeps it but does not run it. Default `true` |

A schedule is one of:

- five cron fields: minute (0-59), hour (0-23), day of the month (1-31), month
  (1-12) and day of the week (0-7, 0 and 7 being Sunday). A field is `*`, a
  number, a range `a-b`, a step `*/n` or `a-b/n`, or a comma-separated list of
  these. Months and days can be written as three-letter names (`jan`, `mon`),
  and `$` alone in the day of the month is its last day;
- a macro: `@yearly`, `@annually`, `@monthly`, `@weekly`, `@daily`, `@midnight`,
  `@hourly`, `@reboot` or `@restart`;
- an interval of 1 to 59 seconds: `"30 seconds"`, `"1 second"`.

pg_cron reads the fields in GMT, unless the server sets `cron.timezone`.

pg_cron keeps one job per name and role. Nautilus reads the jobs of the role it
connects with that run in the database it connects to; a declared job owns the
one of its name. `db push` schedules it (`cron.schedule`), gives it the declared
schedule and command when they differ, and resumes or pauses it as `#[active]`
says, so a declared job paused by hand runs again. These changes are safe. The
role's other jobs are left alone, and removing a `job` block leaves its job in
pg_cron. With `manage_jobs = true` in the datasource, the role's named jobs are
exactly the declared ones: `db push` unschedules the others
(`cron.unschedule`), which needs `--accept-data-loss`. Jobs without a name,
jobs of other roles and jobs that run in other databases are never touched. A
declared job whose name the role already uses in another database stops
`db push` and `migrate generate`: scheduling it would change that one.

The schedule is compared as pg_cron stores it, the command without line
endings, trailing whitespace and shared indentation. Jobs are scheduled after
everything else in the plan. A down migration unschedules a new job and puts a
changed or unscheduled one back as it was. `db reset` and `db drop` leave the
jobs alone; `db reset` then schedules the declared ones again.

`db pull` writes the role's named jobs. A job the language cannot declare
becomes a `//` comment that gives the reason: no name, or a schedule these
rules reject. It keeps `manage_jobs` from the schema it rewrites. When the role
may not read `cron.job`, Nautilus sees no jobs.

PostgreSQL only, with `pg_cron` in the datasource `extensions`. These are
errors:

- a job on MySQL or SQLite, or without `pg_cron` among the extensions;
- `manage_jobs` without `pg_cron` among the extensions;
- a missing `#[schedule]`, or an attribute written twice;
- a schedule outside these rules: a value out of range, a range that runs
  backwards, a step without `*` or a range before it, or text after the last
  field or a macro;
- an empty name, a name longer than 63 bytes, or the same name twice;
- an empty command.

## Types

### Field Types

```ebnf
FieldType ::= ScalarType
            | DecimalType
            | UserType

ScalarType ::= 'String'
             | 'Boolean'
             | 'Int'
             | 'BigInt'
             | 'SmallInt'
             | 'Float'
             | 'Float4'
             | 'DateTime'
             | 'DateTimeTz'
             | 'Date'
             | 'Time'
             | 'Interval'
             | 'Bytes'
             | 'Json'
             | 'Citext'
             | 'Hstore'
             | 'Ltree'
             | 'Geometry'
             | 'Geography'
             | 'Vector' '(' Number ')'
             | 'Jsonb'
             | 'Uuid'
             | 'Xml'
             | 'Inet'
             | 'Cidr'
             | 'Char' '(' Number ')'
             | 'VarChar' '(' Number ')'

DecimalType ::= 'Decimal' '(' Number ',' Number ')'

UserType ::= Ident  // Reference to model or enum
```

A model, enum or composite type cannot take the name of a scalar type: the
name would always read as the scalar.

**Examples:**
```prisma
field1  String        // Scalar type (implicitly NOT NULL)
field2  Decimal(10,2) // Decimal with precision and scale
field3  Role          // User-defined enum
field4  Post          // User-defined model
field5  String?       // Optional scalar (nullable)
field6  String!       // Explicitly NOT NULL scalar
field7  Post[]        // Array of models
field8  Jsonb         // PostgreSQL-only JSONB
field9  VarChar(255)  // Bounded string
field10 Citext        // PostgreSQL citext extension
field11 Hstore        // PostgreSQL hstore extension
field12 Ltree         // PostgreSQL ltree extension
field13 Geometry      // PostgreSQL PostGIS geometry
field14 Geography     // PostgreSQL PostGIS geography
field15 Vector(1536)  // PostgreSQL pgvector extension
field16 DateTimeTz    // Instant: TIMESTAMPTZ on PostgreSQL
field17 Date          // Calendar date
field18 Time          // Time of day without a time zone
field19 Interval      // PostgreSQL interval
field20 Inet          // PostgreSQL IP address with optional netmask
field21 SmallInt      // 16-bit integer
field22 Float4        // 32-bit float
field23 String[]      // List; the column accepts NULL (also written String[]?)
field24 String[]!     // List in a NOT NULL column
```

#### Dates, times, intervals and networks

| Type | PostgreSQL | MySQL | SQLite | On the wire |
| --- | --- | --- | --- | --- |
| `DateTime` | `TIMESTAMP` | `DATETIME(6)` | `DATETIME` | `2026-01-02T03:04:05Z` |
| `DateTimeTz` | `TIMESTAMPTZ` | `DATETIME(6)` | `TIMESTAMPTZ` | `2026-01-02T03:04:05Z` |
| `Date` | `DATE` | `DATE` | `DATE` | `2026-01-02` |
| `Time` | `TIME` | `TIME(6)` | `TIME` | `03:04:05.25` |
| `Interval` | `INTERVAL` | — | — | `P1M2DT3H` |
| `Inet` | `INET` | — | — | `192.168.1.5/24` |
| `Cidr` | `CIDR` | — | — | `10.0.0.0/8` |
| `SmallInt` | `SMALLINT` | `SMALLINT` | `SMALLINT` | number |
| `Float4` | `FLOAT4` | `FLOAT` | `FLOAT4` | number |

`DateTime` is a date and time without a zone, which the engine reads and
writes as UTC. `DateTimeTz` is an instant: written with any RFC 3339 offset and
read back in UTC. Only PostgreSQL stores it in a zoned type; MySQL and SQLite
hold UTC, and `db pull` on MySQL cannot tell it from a `DateTime`.

An `Interval` keeps months, days and microseconds apart, as PostgreSQL does:
one month is not thirty days. It is written as the ISO 8601 duration
PostgreSQL prints with `IntervalStyle = iso_8601`. `Interval`, `Inet` and
`Cidr` are PostgreSQL only.

A `Float4` is bound at 32-bit precision, so an equality filter matches the
value that was written. `Date`, `Time`, `Interval`, `Inet` and `Cidr` take a
string `@default` in the spelling the database parses, such as
`@default("2026-01-01")`; `DateTimeTz` takes `@default(now())`.

#### Decimals past 28 digits

PostgreSQL holds a `Decimal(p, s)` of up to 1000 digits and MySQL one of up to
65. The engine keeps every digit of such a value, including one past 28
fractional digits or at 2^96 or more, which `rust_decimal` cannot hold: it is
written, read, compared and computed as its decimal text. The Python,
JavaScript and Java clients read it in full. The Rust client reads decimals as
`rust_decimal::Decimal`, so it rounds such a value past 28 fractional digits
and fails on one of 2^96 or more.

#### Decimals on SQLite

SQLite has no decimal type. A `Decimal` column holds a whole number that fits
in 64 bits as an integer and any other value as a 64-bit float, which keeps 15
significant digits. The engine rounds a written value to the field's scale and
refuses one past its precision, as PostgreSQL and MySQL do, and refuses a value
the column would not keep as written, such as `1234567890123.4567`. Arithmetic
updates and aggregates run in floating point: an update is rounded to the
scale, and a result is read to 15 significant digits. A value reads back
without trailing zeros, so `12.50` is `12.5`.

## Attributes

### Field Attributes

```ebnf
FieldAttribute ::= '@' AttributeName AttributeArgs?

AttributeName ::= 'id'
                | 'unique'
                | 'default'
                | 'map'
                | 'store'
                | 'relation'
                | 'updatedAt'
                | 'computed'
                | 'check'

AttributeArgs ::= '(' ArgumentList? ')'

ArgumentList ::= Argument ( ',' Argument )*

Argument ::= Expr                    // Positional argument
           | Ident ':' Expr          // Named argument

ComputedKind ::= 'Stored' | 'Virtual'

RawExpr ::= Token+   // Raw SQL tokens, parsed until top-level comma
```

**Recognized Field Attributes:**

#### @id
Marks field as primary key.

```prisma
id Int @id
```

#### @unique
Adds unique constraint.

```prisma
email String @unique
```

#### @default(expr)
Specifies default value.

```prisma
createdAt DateTime @default(now())
count     Int      @default(0)
id        Int      @default(autoincrement())
uuid      Uuid     @default(uuid())
uuidV7    Uuid     @default(uuidv7()) // PostgreSQL
role      String   @default("USER")
active    Boolean  @default(true)
key       String   @default(cuid())   // cuid(2) for a CUID2
code      String   @default(nanoid(10))
traceId   String   @default(ulid())
weight    Float    @default(dbgenerated("random()"))
```

`cuid()`, `cuid(2)`, `nanoid()` / `nanoid(length)` (2 to 255, default 21) and
`ulid()` take a `String`, `Char(n)` or `VarChar(n)` field long enough for the
value. No database evaluates them: the engine fills the field in on insert when
the data leaves it out, and the column gets no `DEFAULT`.

`dbgenerated("sql")` becomes the column's `DEFAULT` as written on PostgreSQL,
and in parentheses on MySQL and SQLite unless it is a number or a keyword
constant. It is allowed on any scalar or list field. `dbgenerated()` with no
argument means the database fills the column itself (a trigger, say) and the
schema declares no `DEFAULT`.

#### @map("name")
Maps to physical database column name.

```prisma
userId Int @map("user_id")
```

#### @store(json | native)
Controls how array and composite-type fields are stored when provider capabilities differ.

```prisma
tags    String[] @store(json)
profile Address  @store(json)
```

- `json` — serialize into a JSON column/value
- `native` — use the provider's native array/composite representation when supported

#### @updatedAt
Marks a `DateTime` or `DateTimeTz` field to be automatically set to the current timestamp on every CREATE and UPDATE operation. The framework manages this value — it is excluded from all user-input types.

```prisma
updatedAt DateTime @updatedAt
```

#### @computed(expr, Stored | Virtual)
Declares a database-generated (computed) column. The expression is raw SQL evaluated by the database engine.

```prisma
total     Int    @computed(price * quantity, Stored)
fullName  String @computed(first_name || ' ' || last_name, Virtual)
```

- `Stored` — value is computed on write and persisted physically on disk
- `Virtual` — value is computed on read and never stored (not supported on PostgreSQL)

Maps to SQL:
- **PostgreSQL**: `GENERATED ALWAYS AS (expr) STORED`
- **MySQL**: `GENERATED ALWAYS AS (expr) STORED|VIRTUAL`
- **SQLite**: `AS (expr) STORED|VIRTUAL`

**Constraints:**
- Cannot be combined with `@id`, `@default`, or `@updatedAt`
- Cannot be applied to array (`[]`) or relation fields
- `Virtual` is a validation error when the datasource provider is `postgresql`
- Computed fields are read-only — excluded from all create/update input types

#### @check(expr)
Adds a column-level SQL `CHECK` constraint.

```prisma
age    Int    @check(age >= 0 AND age <= 150)
status Status @check(status IN [ACTIVE, PENDING])
```

A predicate the expression language does not cover — `IS NULL`, `LIKE`, a
function call, a typed literal, a provider-specific operator — is written as a
single quoted string and handed to the database verbatim:

```prisma
notes  String?  @check("notes IS NULL OR length(notes) > 3")
```

`db pull` uses this form for every live `CHECK` it cannot express structurally,
so a pulled schema always parses again. Nothing inside a raw predicate is
resolved, so its identifiers are **database column names**, not logical field
names, and neither validation nor `@map` applies to them.

**Constraints:**
- Field-level `@check` may only reference the decorated field itself
- It cannot be applied to relation, array, or computed fields

#### @ignore
Declares that the column exists in the database but Nautilus does not manage it.
The field is left out of the generated client and out of every migration: it is
never created, altered, or dropped, and neither are the indexes, foreign keys
and `CHECK` constraints that reference it.

```prisma
model Device {
  id     Int     @id
  name   String
  uptime String? @ignore
}
```

`db pull` emits `@ignore` on any column whose database type has no Nautilus
spelling, which is what keeps a pulled schema safe to push back: without it the
column would round-trip as `String` and the next `db push` would propose
rewriting it.

**Constraints:**
- Cannot be combined with `@id`, `@unique` or `@relation`, and cannot appear in
  `@@id`, `@@unique` or `@@index` — an unmanaged column is not part of the
  table's shape as Nautilus knows it.
- A required field with no `@default` cannot be ignored on its own: no `create`
  could ever supply it. Give it a default, make it optional, or mark the whole
  model `@@ignore`.

#### @relation(...)
Defines relationship with named arguments. The relation name can also be supplied as the first positional string argument. The `name` parameter is optional but required when multiple relations exist between the same models.

```prisma
author User @relation(
  name: "AuthoredPosts",
  fields: [authorId],
  references: [id],
  onDelete: Cascade,
  onUpdate: Restrict
)

reviewer User @relation("ReviewedPosts", fields: [reviewerId], references: [id])
```

**Supported parameters:**
- `name` (optional): Unique identifier for the relation, required when multiple relations exist between the same two models. Equivalent shorthand: first positional string argument, e.g. `@relation("AuthoredPosts", ...)`
- `fields`: Array of field names in the current model that form the foreign key
- `references`: Array of field names in the referenced model (must be primary key or unique)
- `onDelete` (optional): Referential action on delete
- `onUpdate` (optional): Referential action on update

**Implicit many-to-many.** A relation declared as an array on *both* sides, with
neither side naming `fields`/`references`, is a many-to-many. Nautilus owns a
join table for it:

```prisma
model Post {
  id   Int   @id @default(autoincrement())
  tags Tag[]
}

model Tag {
  id    Int    @id @default(autoincrement())
  posts Post[]
}
```

The table is called `_<A model>To<B model>` — `_PostToTag` here — or
`_<relation name>` when the relation is named. Its two columns are `A` and `B`,
`A` belonging to whichever side sorts first by `(model, field)`, each typed
after the primary key it points at and cascading on delete and update. It is
created and dropped by migrations like any other table, and it never appears in
a generated client: the two array fields are the only way to read or write the
relation.

Both models need a single-field primary key, since each key has one column to
land in. A model can hold a many-to-many with itself, which is the one case
where the same relation `name` appears twice inside one model:

```prisma
model Post {
  id       Int    @id
  related  Post[] @relation(name: "RelatedPost")
  relating Post[] @relation(name: "RelatedPost")
}
```

### Model Attributes

```ebnf
ModelAttribute ::= '@@' AttributeName AttributeArgs?

AttributeName ::= 'map'
                | 'id'
                | 'unique'
                | 'index'
                | 'check'

IndexArgs ::= '[' ( IndexField ( ',' IndexField )* )? ']' ( ',' IndexNamedArg )*
IndexField ::= Ident ( '(' IndexFieldArg ( ',' IndexFieldArg )* ')' )?
IndexFieldArg ::= 'sort' ':' ( 'Asc' | 'Desc' )
               | 'nulls' ':' ( 'First' | 'Last' )
IndexNamedArg ::= 'type' ':' IndexType
               | 'name' ':' String
               | 'map'  ':' String
IndexType ::= 'BTree' | 'Hash' | 'Gin' | 'Gist' | 'Brin' | 'FullText'
```

**Recognized Model Attributes:**

#### @@map("name")
Maps to physical database table name.

```prisma
model User {
  id Int @id
  @@map("users")
}
```

#### @@id([field1, field2, ...])
Composite primary key.

```prisma
model UserRole {
  userId Int
  roleId Int
  
  @@id([userId, roleId])
}
```

#### @@unique([field1, field2, ...])
Composite unique constraint.

```prisma
model User {
  email    String
  username String
  
  @@unique([email, username])
}
```

#### @@index([field1, field2, ...], type?, name?, map?, where?)
Database index. Supports optional named arguments:

| Argument | Type | Description |
|---|---|---|
| `type` | Ident | Index access method (see table below). Omit to let the DBMS choose (BTree). |
| `name` | String | Logical developer name (not used in DDL). |
| `map` | String | Physical DDL index name override (default: `idx_{table}_{cols}`). |
| `where` | BoolExpr | Partial-index predicate — index only the rows it matches. PostgreSQL and SQLite only. |

**Supported index types by database:**

| Type | PostgreSQL | MySQL | SQLite |
|---|:---:|:---:|:---:|
| `BTree` (default) | ✅ | ✅ | ✅ |
| `Hash` | ✅ | ✅ (8+) | ❌ |
| `Gin` | ✅ | ❌ | ❌ |
| `Gist` | ✅ | ❌ | ❌ |
| `Brin` | ✅ | ❌ | ❌ |
| `FullText` | ❌ | ✅ | ❌ |

Using an unsupported type for the declared datasource provider is a **validation error**.

The default name holds the table and the column names, sorted. Two `@@index`
without `map:` on the same set of fields therefore share it, and the second
would never be created: unless they declare the same index, that is a
validation error, so one of them needs `map:`. That covers fields in another
order, another direction, `type:`, `where:` or index parameters. Leaving
`type:` out and writing `type: BTree` declare the same index.

```prisma
model Post {
  authorId  Int
  createdAt DateTime
  content   String
  
  @@index([authorId, createdAt])
  @@index([authorId, createdAt], type: BTree, map: "idx_post_author_date")
  @@index([content], type: Gin)
}
```

**Partial indexes.** `where:` takes the same boolean expression language as
`@check` / `@@check` and restricts the index to the matching rows, which keeps
it small when queries only ever touch a subset of the table:

```prisma
model Task {
  id      Int     @id
  done    Boolean
  ownerId Int

  @@index([ownerId], where: done = false, map: "idx_task_open")
}
```

MySQL has no partial index syntax; declaring `where:` against a MySQL
datasource is a validation error rather than a silently widened index.

**Key order.** A field in the list may carry its order in parentheses:
`sort: Asc` (the default) or `sort: Desc`, and on PostgreSQL `nulls: First` or
`nulls: Last`. Without `nulls:`, PostgreSQL puts NULLs last in an ascending
key and first in a descending one; MySQL and SQLite have no `NULLS` clause in
an index, so `nulls:` is a validation error there.

```prisma
model Post {
  id          Int       @id
  authorId    Int
  createdAt   DateTime
  publishedAt DateTime?

  @@index([authorId, createdAt(sort: Desc)])
  @@index([publishedAt(sort: Desc, nulls: Last)])
}
```

Only B-tree indexes have a key order: `sort:` or `nulls:` together with a
`type:` other than `BTree` is a validation error. `@@unique` and `@@id` take no
order. The generated name `idx_{table}_{cols}` does not include the order, so
two `@@index` on the same fields that differ only in order need `map:` on one
of them, like any two indexes that share the name. Changing the order of an
existing index drops it and creates it again.

#### @@check(expr)
Adds a table-level SQL `CHECK` constraint.

```prisma
model Booking {
  startDate DateTime
  endDate   DateTime

  @@check(startDate < endDate)
}
```

Unlike field-level `@check`, the model-level form may reference multiple scalar fields.
It accepts the same raw quoted predicate as `@check`:

```prisma
@@check("upper(code) LIKE 'DEV%'")
```

#### @@ignore
Declares that the table exists in the database but Nautilus does not manage it.
The model is left out of the generated client, and migrations neither create nor
drop the table — it is simply not Nautilus's.

```prisma
model LegacyAudit {
  id   Int    @id
  span String @ignore

  @@map("legacy_audit")
  @@ignore
}
```

`db pull` emits `@@ignore` on a table it cannot model well enough to use: one
whose primary key, or whose required column with no default, has a database type
Nautilus has no spelling for.

A model that is *not* ignored may not declare a relation to one that is; mark the
relation field `@ignore` or drop `@@ignore` from the target.

#### @@external
Declares a table that belongs to another system, such as Supabase's `auth.users`,
so that managed models can point foreign keys at it. Migrations never create,
alter or drop the table, and the model is left out of the generated client
together with every relation field pointing at it; the foreign-key columns stay.
`db push` and `migrate` create and compare the foreign keys of those relations.

```prisma
model AuthUser {
  id Uuid @id

  @@map("users")
  @@schema("auth")
  @@external
}

model Profile {
  id   Uuid     @id
  user AuthUser @relation(fields: [id], references: [id], onDelete: Cascade)
}
```

On PostgreSQL, `@@schema` on an external model may name a schema missing from the
datasource `schemas` list, or be used when there is no list: that schema is never
inspected, so its other tables are left alone. The opposite relation field on the
external model is optional, and it needs no primary key: declaring the referenced
columns `@unique` is enough.

An external model declares only what its table already has. `@default`,
`@updatedAt`, `@computed`, `@check`, `@store`, `@omit`, `@@index` and `@@check` are
rejected, as are a relation with `fields:` on the external side and an implicit
many-to-many with it. `@@external` cannot be combined with `@@ignore` or used on a
`view`. It can declare `@@trigger`: Nautilus then manages those triggers on the
table, and nothing else (see [@@trigger](#trigger)). `db pull` writes an
`@@external` model for every foreign key into a table it did not inspect, with
the referenced columns marked `@unique`.

#### @@rls
Sets PostgreSQL row-level security on the table. `@@rls` turns it on (`ENABLE ROW
LEVEL SECURITY`), `@@rls(force: true)` also applies the policies to the table owner
(`FORCE ROW LEVEL SECURITY`), and `@@rls(false)` turns it off. `@@rls(true)` is the
same as `@@rls`, and `format` writes it that way.

```prisma
model Post {
  id       Int    @id
  authorId String

  @@rls
}

model Secret {
  id Int @id

  @@rls(force: true)
}
```

The attribute owns both settings: `force:` defaults to `false`, so `@@rls` removes a
`FORCE` the table has in the database. A model without `@@rls` keeps whatever the
database has, so row-level security turned on elsewhere (the Supabase dashboard, a
hand-written migration) is never turned off by `db push`; neither are the join
tables of implicit many-to-many relations. Turning row-level security off, or
removing `FORCE`, needs the same confirmation as a change that loses data
(`--accept-data-loss`). On a new table it is turned on right after `CREATE TABLE`.
`db pull` writes `@@rls` for a table that has it on.

With `@@rls`, in any form, the table's policies belong to Nautilus too: see
`@@policy`.

PostgreSQL only. It is an error on a `view`, an `@@external` or an `@@ignore` model,
written twice, or as `@@rls(false, force: true)`.

#### @@policy
Declares a PostgreSQL row-level security policy of the table (`CREATE POLICY`).

```prisma
model Post {
  id     Int    @id
  userId Uuid   @map("user_id")
  status String

  @@rls
  @@policy("owner reads", for: Select, to: [authenticated], using: "auth.uid() = user_id")
  @@policy("owner writes", for: Insert, to: [authenticated], check: "auth.uid() = user_id")
  @@policy("published only", as: Restrictive, to: [anon], using: "status = 'published'")
}
```

The first argument is the policy name. The others are optional and follow
PostgreSQL's defaults:

- `as:` — `Permissive` (default) or `Restrictive`.
- `for:` — `All` (default), `Select`, `Insert`, `Update` or `Delete`.
- `to:` — the roles. A name that is not an identifier is written as a string
  (`to: ["ops-team"]`). Left out, the policy applies to `public`, every role.
- `using:` — the rows a role may see, update or delete. Not with `for: Insert`.
- `check:` — the rows a role may insert or update to. Not with `for: Select` or
  `for: Delete`.

`using:` and `check:` are SQL text and use the database's column names (`user_id`,
not `userId`), like `dbgenerated(...)`. PostgreSQL rewrites them when it stores a
policy, adding parentheses and casts; `db push` has PostgreSQL rewrite the declared
text the same way, on a temporary copy of the table in a transaction it rolls back,
and compares the results. When it cannot (a read-only connection), the declared
text is compared as written, so a policy may show up as changed.

Only a model with `@@rls` may declare policies, and on such a model the declared
ones are all the policies the table has: `db push` drops the others, which needs
the same confirmation as a change that loses data (`--accept-data-loss`). A model
without `@@rls` keeps whatever policies the table has. A changed policy is altered
in place (`ALTER POLICY`) when only its roles or expressions change, and dropped
and created again otherwise. New policies are created after every table and column
of the plan. `db pull` writes a policy with only the arguments that differ from the
defaults, and `@@rls(false)` for a table that has policies with row-level security
off.

PostgreSQL only. It is an error on a model without `@@rls`, a `view`, an `@@external`
or an `@@ignore` model, twice with the same name, with `using:` and `for: Insert`, or
with `check:` and `for: Select` or `for: Delete`. With `@@rls(false)` it is a
warning: the policies have no effect until row-level security is on.

#### @@grant
Grants PostgreSQL privileges on the table to roles of the datasource's `roles`
list.

```prisma
datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
  roles    = [anon, authenticated]
}

model Post {
  id    Int    @id @default(autoincrement())
  title String
  body  String

  @@grant([Select], to: [anon, authenticated])
  @@grant([Insert, Delete], to: [authenticated])
  @@grant([Update], to: [authenticated], fields: [title, body])
}
```

The first argument lists the privileges: `Select`, `Insert`, `Update`, `Delete`,
`Truncate`, `References`, `Trigger`, `Maintain` (PostgreSQL 17) or `All`. `to:`
lists the roles that receive them; a name that is not an identifier is written as
a string (`"ops-team"`), and `public` stands for every role. With `fields:` the
privileges apply to those columns only, and only `Select`, `Insert`, `Update`,
`References` and `All` are allowed.

`roles` makes the privileges of the listed roles part of the schema: on every
table Nautilus manages, those roles have exactly what the model's `@@grant`s give
them. A model without `@@grant` gives them nothing, and `db push` revokes the rest,
including what PostgreSQL's default privileges hand out to a new table (Supabase
gives `anon` and `authenticated` everything); a new table loses them in the same
plan that creates it. Roles not in the list are never touched. Without `roles`,
Nautilus leaves privileges alone.

A table created outside Nautilus, from an SQL editor or a script, still starts
with those default privileges. With `manage_default_privileges = true` the
listed roles receive none: `db push` revokes what `ALTER DEFAULT PRIVILEGES`
gives them on the tables, sequences and functions that the role it connects with
creates in the managed schemas (the `schemas` list, or the connection's schema
without one). Default privileges belong to the role that creates the objects, so
only that role's are changed; the defaults of other roles, and those given in
every schema at once (`ALTER DEFAULT PRIVILEGES` without `IN SCHEMA`), are left
alone. PostgreSQL itself lets `PUBLIC` execute every new function, which
`#[execute]` takes away for the declared ones only. Revoking a default is safe.
`db pull` keeps the flag from the schema it rewrites.

Privileges are compared as PostgreSQL applies them: a column privilege that the
role also holds on the whole table changes nothing. A role with `Insert` gets
`USAGE` on the sequences of the table's `autoincrement()` columns, and the other
listed roles get no privilege on them. A role with a privilege on a table gets
`USAGE` on the table's schema when it lacks it; Nautilus never revokes that. The
join table of an implicit many-to-many gives each role the table privileges both
sides give it. Granting is safe; revoking, a grant option included, needs the
same confirmation as a change that loses data (`--accept-data-loss`). `db pull`
reads the `roles` of the schema it rewrites, like `schemas`, and writes the
`@@grant`s of those roles.

PostgreSQL only. It is an error without `roles` in the datasource, with a role
that `roles` does not list, on a `view`, an `@@external` or an `@@ignore` model,
with a privilege other than `Select`, `Insert`, `Update`, `References` or `All`
and `fields:`, and with a relation field in `fields:`. A role in `roles` that does
not exist, or owns one of the tables, stops `db push` and `db pull`. A privilege
or field listed twice, `All` with other privileges, and a column privilege the
table grant already gives are warnings.

#### @@trigger
Declares a PostgreSQL trigger on the table (`CREATE TRIGGER`).

```prisma
model Post {
  id        Int      @id
  status    String
  updatedAt DateTime @map("updated_at")

  @@trigger("touch", before: [Insert, Update], execute: touch_updated_at)
  @@trigger("status log", after: [Update], of: [status], when: "OLD.status IS DISTINCT FROM NEW.status", execute: log_change, args: ["status"])
  @@trigger("wipe", after: [Truncate], each: Statement, execute: "audit.log_truncate")
}

#[language(plpgsql)]
function touch_updated_at() Trigger {
  """
  BEGIN
    NEW.updated_at := now();
    RETURN NEW;
  END;
  """
}
```

The first argument is the trigger name, unique within the table. Then:

- `before:` or `after:` — when it fires, and on which events: `Insert`, `Update`,
  `Delete`, `Truncate`. One of the two is required.
- `of:` — fires on an update of these fields only. Needs `Update` among the events.
- `each:` — `Row` (default), once per row, or `Statement`, once per statement.
- `when:` — a condition, as SQL text with the database's column names and `OLD`
  and `NEW` for the row, like the expressions of `@@policy`.
- `execute:` — the function it runs: the name of a `function … () Trigger` block of
  the schema, or a string for a function the schema does not declare, such as
  `"extensions.moddatetime"`. A string without a schema is left to the
  `search_path`.
- `args:` — strings the function receives in `TG_ARGV`.
- `enabled:` — `false` declares the trigger turned off (`DISABLE TRIGGER`).

A declared trigger owns the table's trigger of that name: `db push` creates it,
drops and creates it again when its definition changes, and turns it back on when
it was turned off by hand. Turning it off with `enabled: false` needs the same
confirmation as a change that loses data (`--accept-data-loss`). The table's other
triggers are left alone, and removing an `@@trigger` leaves its trigger in the
database. With `manage_triggers = true` in the datasource, the managed tables hold
exactly the declared triggers: `db push` drops the others, which needs
`--accept-data-loss`. The internal triggers of foreign keys never count, and the
join tables of implicit many-to-many relations are never touched.

An `@@external` model declares triggers too, such as an `AFTER INSERT` trigger on
Supabase's `auth.users` that creates the app's row for each new user. Its table
stays external: Nautilus manages the declared triggers and nothing else, and
needs only the `TRIGGER` privilege on the table, not to own it. It creates and
changes them with `CREATE OR REPLACE TRIGGER`, and drops one by pointing it at a
temporary function that it then drops with `CASCADE`, since `DROP TRIGGER` needs
the table's owner. With `manage_triggers`, the undeclared triggers it drops there
are only those that run a function of a managed schema, so the triggers of the
table's owner, which run its own functions, are never touched. When the role
lacks `TRIGGER` on the table, or the table does not exist, `db push` stops before
applying anything and names the table. Turning such a trigger off with
`enabled: false` still needs the table's owner.

PostgreSQL rewrites a `when:` condition when it stores the trigger; `db push` has
it rewrite the declared one the same way, on a temporary copy of the table in a
transaction it rolls back, as for `@@policy`. Triggers that change or go are
handled before columns are dropped or change type; new triggers are created after
every table, column and function of the plan.

`db pull` writes a trigger with only the arguments that differ from the defaults,
and `execute:` as an identifier when it writes the function's block. A trigger
the language cannot declare becomes a `//` comment that gives the reason: a
constraint trigger, transition tables (`REFERENCING`), or a trigger that fires
in replica sessions (`ENABLE REPLICA`, `ENABLE ALWAYS`). It keeps
`manage_triggers` from the schema it rewrites. On the `@@external` model of a
table that foreign keys reference, it writes the triggers that run a function of
a managed schema.

PostgreSQL only. These are errors:

- `@@trigger` on MySQL or SQLite, on a `view` or an `@@ignore` model, or in a
  composite type;
- an empty name, a name longer than 63 bytes, or the same name twice in a model;
- both `before:` and `after:`, or neither, or no events;
- `of:` without `Update` among the events, or naming a relation field or a field
  the model lacks;
- `Truncate` without `each: Statement`;
- an empty `when:`;
- an `execute:` identifier that no `function` block declares, or that names a
  procedure, a function with arguments or one that does not return `Trigger`, or
  a name declared in more than one schema;
- an `execute:` string other than `"name"` or `"schema.name"`.

An event or a field listed twice is a warning.

## Expressions

```ebnf
Expr ::= Literal
       | FunctionCall
       | Array
       | Ident

Literal ::= String
          | ('+' | '-')? Number
          | Boolean

Boolean ::= 'true' | 'false'

FunctionCall ::= Ident '(' ArgumentList? ')'

Array ::= '[' ( Expr ( ',' Expr )* )? ']'
```

**Examples:**
```prisma
"string literal"           // String
42                         // Number
3.14                       // Number
true                       // Boolean
false                      // Boolean
autoincrement()            // Function call
uuid()                     // Function call
uuidv7()                   // Function call (PostgreSQL)
now()                      // Function call
cuid(2)                    // Function call with a number argument
dbgenerated("random()")    // Function call with a string argument
env("DATABASE_URL")        // Function call with argument
[userId]                   // Array with single element
[email, username]          // Array with multiple elements
```

### Named Arguments

Used in `@relation` and potentially other attributes:

```ebnf
NamedArg ::= Ident ':' Expr
```

**Example:**
```prisma
@relation(
  name: "PostAuthor",
  fields: [userId],
  references: [id],
  onDelete: Cascade
)
```

## Referential Actions

Used with `@relation` for foreign key constraints:

```ebnf
ReferentialAction ::= 'Cascade'
                    | 'Restrict'
                    | 'NoAction'
                    | 'SetNull'
                    | 'SetDefault'
```

**Example:**
```prisma
user User @relation(
  fields: [userId],
  references: [id],
  onDelete: Cascade,
  onUpdate: SetNull
)
```

## Lexical Grammar

### Tokens

Reference: See [`token.rs`](src/token.rs) for complete token definitions.

```ebnf
Token ::= Keyword
        | Ident
        | String
        | Number
        | Punctuation
        | Attribute
        | Newline
        | EOF

Keyword ::= 'datasource' | 'generator' | 'model' | 'view' | 'enum'
          | 'type' | 'import' | 'true' | 'false'

Ident ::= [a-zA-Z_][a-zA-Z0-9_]*

String ::= '"' StringChar* '"'
         | '"""' [ \t]* Newline RawChar* '"""'
StringChar ::= [^"\\\n] | EscapeSeq
EscapeSeq ::= '\\' ( '"' | 'n' | 't' | 'r' | '\\' )

Number ::= Digit+ ( '.' Digit+ )? ( ('e' | 'E') ('+' | '-')? Digit+ )?
Digit ::= [0-9]

Punctuation ::= '{' | '}' | '[' | ']' | '(' | ')'
              | ',' | ':' | '=' | '?' | '!'
              | '*' | '+' | '-' | '/' | '%'
              | '<' | '>' | '|' | '||' | '#'

Attribute ::= '@' | '@@'

Comment ::= LineComment | BlockComment
LineComment ::= '//' [^\n]* '\n'
BlockComment ::= '/*' ( [^*] | '*' [^/] )* '*/'
```

A `"""` string is raw text: escapes are not processed. It starts on the line
after its opening quotes and ends at the closing quotes. Line breaks become
`\n`, trailing whitespace is dropped, and the indentation that the non-blank
lines share is removed. When the closing quotes stand on their own line, that
line is not part of the value. It can be used wherever a string can.

### Whitespace

Whitespace (spaces, tabs) is ignored except for newlines, which are significant for statement termination.

### Comments

Both single-line (`//`) and multi-line (`/* */`) comments are supported and ignored by the parser.

## AST Mapping

Each grammar production maps to a node type in the [AST module](src/ast/mod.rs).

| Grammar Production | AST Type |
|-------------------|----------|
| `Schema` | [`Schema`](src/ast/mod.rs) |
| `Declaration` | [`Declaration`](src/ast/mod.rs) enum |
| `DatasourceDecl` | [`DatasourceDecl`](src/ast/config.rs) |
| `GeneratorDecl` | [`GeneratorDecl`](src/ast/config.rs) |
| `ModelDecl` | [`ModelDecl`](src/ast/model.rs) |
| `EnumDecl` | [`EnumDecl`](src/ast/model.rs) |
| `RoutineDecl` | [`FunctionDecl`](src/ast/function.rs) |
| `JobDecl` | [`JobDecl`](src/ast/job.rs) |
| `FieldDecl` | [`FieldDecl`](src/ast/model.rs) |
| `FieldType` | [`FieldType`](src/ast/types.rs) enum |
| `FieldAttribute` | [`FieldAttribute`](src/ast/attributes.rs) enum |
| `ModelAttribute` | [`ModelAttribute`](src/ast/attributes.rs) enum |
| `Expr` | [`Expr`](src/ast/expr.rs) enum |
| `Literal` | [`Literal`](src/ast/expr.rs) enum |

## Visitor Pattern

The AST supports traversal via the Visitor pattern. See [`visitor.rs`](src/visitor.rs) for details.

**Example visitor implementation:**

```rust
use nautilus_schema::visitor::{Visitor, walk_model};
use nautilus_schema::ast::*;
use nautilus_schema::Result;

struct ModelCounter {
    count: usize,
}

impl Visitor for ModelCounter {
    fn visit_model(&mut self, model: &ModelDecl) -> Result<()> {
        self.count += 1;
        walk_model(self, model) // Continue traversing
    }
}
```

## Grammar Ambiguities and Precedence

### Statement Termination

Newlines are used to terminate field declarations and configuration fields. Multiple newlines are allowed and ignored.

### Optional vs. Required vs. Not-Null

- Fields without any modifier are implicitly required (NOT NULL in SQL)
- Fields with `!` are **explicitly** NOT NULL — identical SQL/codegen behaviour to no modifier, but self-documenting
- Fields with `?` are optional (nullable — no NOT NULL constraint in SQL, wrapped in `Option<T>` / `T | null`)
- Fields with `[]` are arrays (one-to-many relations or lists). A list column accepts NULL; `[]?` says so explicitly and behaves the same
- Lists with `[]!` are NOT NULL columns, required in create inputs unless they have a `@default`
- `!` cannot be used on relation fields (NOT NULL is a column-level constraint and relations have no column), nor can `[]?` and `[]!`

### User Types vs. Keywords

Field type names like `String`, `Int`, etc., are treated as keywords in type position. Other identifiers in type position are treated as references to user-defined models or enums.

## Error Recovery

The parser implements error recovery at declaration boundaries. If a parse error occurs within a declaration, the parser will:

1. Report the error
2. Skip tokens until the next declaration keyword (`datasource`, `generator`, `model`, `enum`)
3. Continue parsing

This allows multiple errors to be reported in a single parse run.

## Examples

### Complete Schema Example

```prisma
datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
  extensions = [pgcrypto, "uuid-ossp"]
  preserve_extensions = true
}

generator client {
  provider = "nautilus-client-rs"
  output   = "../generated"
}

enum Role {
  USER
  ADMIN
}

model User {
  id        Uuid     @id @default(uuid()) @map("user_id")
  email     String   @unique
  role      Role     @default(USER)
  createdAt DateTime @default(now()) @map("created_at")
  
  posts     Post[]
  
  @@map("users")
}

model Post {
  id        BigInt   @id @default(autoincrement())
  userId    Uuid     @map("user_id")
  title     String
  rating    Decimal(10, 2)
  published Boolean  @default(false)
  createdAt DateTime @default(now())
  
  user      User     @relation(
    fields: [userId],
    references: [id],
    onUpdate: Cascade,
    onDelete: Cascade
  )
  
  @@map("posts")
  @@index([userId, createdAt])
}
```

## Validation

This grammar specifies only **syntax**. Semantic validation (checking that referenced models exist, types are valid, etc.) is performed in Phase 9.1.4 and is not part of the parser.

The parser produces a syntax-valid AST even if the schema has semantic errors like:
- References to non-existent models
- Invalid default values for field types
- Circular dependencies
- Missing required attributes

## Implementation Notes

The [parser module](src/parser/mod.rs) implements recursive descent parsing with the following features.

- **One-token lookahead**: Uses `peek()` to make parsing decisions
- **Error recovery**: Attempts to continue after errors
- **Span tracking**: Every AST node includes source location
- **No left recursion**: Grammar is designed to avoid left recursion
- **No backtracking**: Predictive parsing with single lookahead

## Future Extensions

Grammar features planned for future phases:

- View declarations
- Advanced constraint syntax
- Custom type definitions
- Native database types (`@db.VarChar(255)`)

---

- [Parser implementation](src/parser/mod.rs)
- [AST definitions](src/ast/mod.rs)
- [Visitor pattern](src/visitor.rs)
- [Lexer implementation](src/lexer.rs)
- [Token definitions](src/token.rs)
