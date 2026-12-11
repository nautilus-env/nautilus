# Nautilus

[![CI](https://github.com/nautilus-env/nautilus/actions/workflows/ci.yml/badge.svg)](https://github.com/nautilus-env/nautilus/actions/workflows/ci.yml)

Nautilus is a schema-first ORM toolkit built around a Rust query engine.

This repository currently includes:

- a `.nautilus` schema language
- generators for Rust, Python, JavaScript/TypeScript, and Java clients
- a `nautilus` CLI for validate/format/generate/db/migrate workflows plus Studio app management
- a JSON-RPC engine over stdin/stdout
- an LSP server and a VS Code extension
- PostgreSQL, MySQL, and SQLite support

## Workspace map

| Component | Role |
| --- | --- |
| [crates/nautilus-cli](crates/nautilus-cli/README.md) | `nautilus` CLI (`generate`, `validate`, `format`, `db`, `migrate`, `engine`, `python`, `studio`) |
| [crates/nautilus-schema](crates/nautilus-schema/README.md) | Lexer, parser, validator, formatter, editor analysis for `.nautilus` |
| [crates/nautilus-codegen](crates/nautilus-codegen/README.md) | Rust / Python / JS / Java client generation |
| [crates/nautilus-events-macros](crates/nautilus-events-macros/README.md) | Attribute parsing, diagnostics and registration code for generated Rust client events |
| [crates/nautilus-engine](crates/nautilus-engine/README.md) | JSON-RPC engine runtime |
| [crates/nautilus-protocol](crates/nautilus-protocol/README.md) | Wire-format types and method contracts |
| [crates/nautilus-core](crates/nautilus-core/README.md) | Query AST, expressions, typed columns, values |
| [crates/nautilus-dialect](crates/nautilus-dialect/README.md) | SQL rendering for Postgres / MySQL / SQLite |
| [crates/nautilus-connector](crates/nautilus-connector/README.md) | sqlx-backed executors and connector client |
| [crates/nautilus-migrate](crates/nautilus-migrate/README.md) | Schema diffing, DDL generation, migration execution |
| [crates/nautilus-lsp](crates/nautilus-lsp/README.md) | LSP server for schema files |
| [tools/vscode-nautilus-schema](tools/vscode-nautilus-schema/README.md) | VS Code extension wiring syntax + LSP |

See the [contributor guide](CONTRIBUTING.md) for the modules involved in adding
a scalar type, query operation or schema attribute. The [test map](TESTING.md)
links each feature to its coverage, fixtures and focused test commands.

### Dependency graph

Arrows point from a crate to its direct workspace dependencies in
`[dependencies]`; development dependencies and generated packages are excluded.
Node labels use the source-directory names from the table above.

```mermaid
graph LR
  core[nautilus-core]
  dialect[nautilus-dialect]
  connector[nautilus-connector]
  schema[nautilus-schema]
  codegen[nautilus-codegen]
  events[nautilus-events-macros]
  migrate[nautilus-migrate]
  lsp[nautilus-lsp]
  protocol[nautilus-protocol]
  engine[nautilus-engine]
  cli[nautilus-cli]

  dialect --> core
  connector --> dialect
  connector --> core

  codegen --> schema
  codegen --> protocol
  migrate --> schema
  migrate --> core
  lsp --> schema

  engine --> connector
  engine --> protocol
  engine --> core
  engine --> dialect
  engine --> migrate
  engine --> schema

  cli --> schema
  cli --> codegen
  cli --> migrate
  cli --> engine
```

`nautilus-events-macros` has no workspace dependencies. Generated Rust clients
depend on it for attribute expansion and on the runtime crates listed in their
[manifest template](crates/nautilus-codegen/templates/rust/Cargo.toml.tpl),
all taken from crates.io at the generator's version. Those emitted dependencies
are separate from the generator's own dependencies.

## Installation

### Python

The PyPI package and generated clients require Python 3.11 or later.

```bash
pip install nautilus-orm
```

Generated clients parse the engine's replies with [orjson](https://pypi.org/project/orjson/)
when it is installed (`pip install "nautilus-orm[orjson]"`), and with the standard `json`
module otherwise.

### JavaScript / TypeScript

```bash
npm install @y0gm4/nautilus-orm
```

### Rust

```bash
cargo install nautilus-orm
```

### CLI (all platforms)

```bash
# macOS / Linux
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/nautilus-env/nautilus/releases/latest/download/nautilus-orm-installer.sh | sh

# Windows
powershell -ExecutionPolicy ByPass -c "irm https://github.com/nautilus-env/nautilus/releases/latest/download/nautilus-orm-installer.ps1 | iex"
```

### Updating

`nautilus update` updates the CLI with the channel that installed it (pip, pipx,
uv, npm, `cargo install`, the installer scripts or Homebrew), to the latest
release or to the version it is given, and updates `nautilus-lsp` with it when
the same channel installed both. An install that a project's lock file pins
(npm or Python dependencies of a project) and the MSI only get the command
printed. `nautilus update --check` shows what would run.


## Define your schema

Create a file `*.nautilus` and define your schema such as:

```prisma
datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
}

generator client {
  provider  = "nautilus-client-py"  // or "nautilus-client-rs", "nautilus-client-js", "nautilus-client-java"
  output    = "db"
  interface = "async"               // "sync" is the default for Python; the examples below are async
}

enum Role {
  USER
  ADMIN
  MODERATOR
}

enum OrderStatus {
  PENDING
  CONFIRMED
  SHIPPED
  DELIVERED
  CANCELLED
}

type Address {
  street  String
  city    String
  zip     String
  country String
}

model User {
  id        Uuid        @id @default(uuid())
  email     String      @unique
  username  VarChar(30) @unique
  name      String
  role      Role        @default(USER)
  bio       String?
  tags      String[]
  address   Address?
  createdAt DateTime    @default(now()) @map("created_at")
  updatedAt DateTime    @updatedAt @map("updated_at")
  profile   Profile?
  orders    Order[]

  @@index([email], type: Hash)
  @@index([createdAt], type: Brin, map: "idx_users_created")
  @@map("users")
}

model Profile {
  id      Int           @id @default(autoincrement())
  userId  Uuid          @unique @map("user_id")
  avatar  String?
  website VarChar(255)?
  user    User          @relation(fields: [userId], references: [id], onDelete: Cascade)

  @@map("profiles")
}

model Product {
  id          BigInt         @id @default(autoincrement())
  name        String
  slug        VarChar(100)   @unique
  description String?
  price       Decimal(10, 2) @check(price > 0)
  discount    Decimal(5, 2)  @default(0)
  finalPrice  Decimal(10, 2) @computed(price - discount, Stored) @map("final_price")
  stock       Int            @default(0) @check(stock >= 0)
  tags        String[]
  metadata    Json?
  active      Boolean        @default(true)
  createdAt   DateTime       @default(now()) @map("created_at")
  updatedAt   DateTime       @updatedAt @map("updated_at")
  orderItems  OrderItem[]

  @@index([tags], type: Gin)
  @@index([name, slug])
  @@map("products")
}

model Order {
  id          BigInt         @id @default(autoincrement())
  userId      Uuid           @map("user_id")
  status      OrderStatus    @default(PENDING)
  totalAmount Decimal(12, 2) @map("total_amount")
  note        String?
  createdAt   DateTime       @default(now()) @map("created_at")
  updatedAt   DateTime       @updatedAt @map("updated_at")
  user        User           @relation(fields: [userId], references: [id], onDelete: Restrict)
  items       OrderItem[]

  @@check(totalAmount > 0)
  @@index([userId, status])
  @@index([userId, createdAt(sort: Desc)])
  @@index([createdAt], type: Brin, map: "idx_orders_created")
  @@map("orders")
}

model OrderItem {
  id        BigInt         @id @default(autoincrement())
  orderId   BigInt         @map("order_id")
  productId BigInt         @map("product_id")
  quantity  Int            @check(quantity > 0)
  unitPrice Decimal(10, 2) @map("unit_price")
  lineTotal Decimal(12, 2) @computed(quantity * unitPrice, Stored) @map("line_total")
  order     Order          @relation(fields: [orderId], references: [id], onDelete: Cascade)
  product   Product        @relation(fields: [productId], references: [id], onDelete: Restrict)

  @@unique([orderId, productId])
  @@map("order_items")
}
```

Then validate, push, and generate:

```bash
nautilus validate --schema schema.nautilus
nautilus db push --schema schema.nautilus
nautilus generate --schema schema.nautilus
```

`nautilus db push` regenerates the client when the schema declares a `generator` block. Pass `--no-generate` to skip generation.
If `--schema` is omitted, schema-based commands look for a `.nautilus` root in
the current directory. They prefer a root that declares a datasource and use
alphabetical order to break ties.

A list field such as `tags String[]` is a column that accepts NULL; `String[]?`
says the same explicitly. Write `String[]!` for a NOT NULL column: the clients
then require the list in a create unless the field has a `@default`. Relation
lists such as `orders Order[]` take neither modifier.

On PostgreSQL, an enum's `@@map("OrderStatus")` sets its exact database type
name. Without `@@map`, Nautilus uses the lowercase form of the enum name.
`db pull` adds this mapping when adopting an existing type with a different spelling.

Enums sort in the order their variants are declared, on every provider: in
`orderBy` and cursor pages, in `gt`, `gte`, `lt` and `lte` filters, and in
`_min` and `_max`. SQLite and MySQL would compare the stored labels as text, so
there a sort by an enum ranks each value by its position and does not use an
index on the column.

PostgreSQL also stores values that JSON cannot represent, and the clients read them as follows:

- A `Float` NaN or infinity reads as a NaN or infinite float, separate from `NULL`.
- A `Decimal` `NaN`, `Infinity` or `-Infinity` reads as a `Decimal` in Python and as text in JavaScript. Java and Rust raise an error that names the field.
- An infinite `DateTime`, `DateTimeTz` or `Date` reads as the `MAX` or `MIN` of its type in Java, as the PostgreSQL JDBC driver reads it, and in Rust.
- Years past 9999 and before 1 read as dates in Java, JavaScript and Rust.
- Python raises an error that names the field for an infinite date and for a year outside 1–9999. JavaScript does the same for an infinite `DateTime`, and keeps a `Date`, which it reads as text, as `infinity`.

A schema may be split across files: point `--schema` at a directory to assemble
every `.nautilus` file in it, or have one file pull in the others with `import`.

```prisma
import "./enums.nautilus"
import "../shared"
```

The path is relative to the file that declares it and may name a `.nautilus`
file or a directory containing `.nautilus` files; imports are followed
transitively and each file is joined once. Inside the quotes, language-server
completion offers directories as targets or for navigation, plus `.nautilus`
files. A missing path, a file with another extension, or a directory without
schema files is reported on the `import` line. This is also what tells the
language server which files belong together — see
[crates/nautilus-schema/GRAMMAR.md](crates/nautilus-schema/GRAMMAR.md#imports).

Besides `String`, `Int`, `BigInt`, `Float`, `Decimal`, `Boolean`, `DateTime`,
`Bytes`, `Json` and `Uuid`, the schema has `SmallInt`, `Float4`, `Date`,
`Time`, `DateTimeTz` (an instant, `timestamptz` on PostgreSQL) and, on
PostgreSQL, `Interval`, `Inet` and `Cidr`; the full list, with the column type
each gets on every database, is in
[crates/nautilus-schema/GRAMMAR.md](crates/nautilus-schema/GRAMMAR.md#field-types).

### Many-to-many relations

A relation declared as an array on both sides, with neither side naming a
foreign key, is a many-to-many. Nautilus owns the join table:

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

`db push` creates `_PostToTag` with one column per side, a foreign key each that
cascades on delete, and a composite primary key over the pair. The table never
reaches a generated client — `Post` gets a `tags` list, `Tag` a `posts` list,
and the nested writes of both are how links are made:

```ts
await db.post.create({
  data: { title: 'engines', tags: { connect: [{ label: 'rust' }], create: [{ label: 'storage' }] } },
});
await db.post.update({ where: { title: 'engines' }, data: { tags: { set: [{ label: 'rust' }] } } });
```

`include`, `where: { tags: { some: ... } }`, and per-parent `take`/`skip` all
read through the join table in a single query. Both models need a single-field
primary key; a model can hold a many-to-many with itself by naming the relation
on both of its fields.

### Views

A `view` block names a read-only relation the database owns. Nautilus queries it
and never creates, alters, drops or writes to it:

```prisma
view PublishedPost {
  id     Int    @id
  title  String
  views  Int
  author String

  @@map("published_posts")
}
```

A view reads exactly like a model — `findMany`, `where`, `orderBy`, `take` /
`skip`, `count`, `aggregate`, `groupBy`, streaming and `explain` all work — and
carries no write API at all: the generated delegate has no `create`, `update`,
`delete` or `upsert`, and the engine refuses one if it is called over the wire.

Migrations leave a view alone: it never reaches DDL, `db push` neither creates
nor drops it, and `db pull` emits a `view` block for every view it finds.
Creating the view is the database's job; Nautilus only needs its shape.

A view carries no foreign key, so it cannot take part in a relation, and the
attributes that describe storage (`@@index`, `@@check`, `@default`,
`@updatedAt`, `@computed`, `@check`) are rejected on one.

### Multi-schema PostgreSQL

A PostgreSQL datasource can span several schemas. List them on the datasource
and give every block a `@@schema("...")`:

```prisma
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

Two models may share a physical table name as long as they sit in different
schemas: Nautilus keys tables on `(schema, name)` everywhere — query rendering,
the migration diff, and introspection. Only the table position of a statement
carries the qualifier (`FROM "analytics"."posts"`); column references keep the
bare name, which PostgreSQL supplies as the implicit alias.

Migrations emit `CREATE SCHEMA IF NOT EXISTS` before the first `CREATE TABLE`
and never drop a schema — one can hold objects Nautilus does not manage.
`db pull` introspects exactly the declared schemas and writes both
`schemas = [...]` and `@@schema` back out.

`@@schema` is required on every block once `schemas` is declared, rather than
defaulting to the first entry: `search_path` decides where an unqualified name
lands at runtime, so a silent default would let the diff and the query planner
disagree about which table a model means. `schemas` is PostgreSQL-only.

### PostgreSQL extensions

PostgreSQL extensions can be declared directly in the datasource block. Nautilus
emits `CREATE EXTENSION IF NOT EXISTS` before enum, composite type, and table
DDL, and `db pull` serializes installed extensions back into the datasource.

```prisma
datasource db {
  provider            = "postgresql"
  url                 = env("DATABASE_URL")
  extensions          = [citext, hstore, ltree, postgis, "uuid-ossp"]
  preserve_extensions = true
}

model Account {
  id    Int    @id
  email Citext
  meta  Hstore?
  path  Ltree?
  area  Geometry?
  geo   Geography?
}
```

UUID fields can use `@default(uuid())` on all supported providers. Use
`@default(uuid(4))` to require random UUIDv4 values. PostgreSQL 18 and later
also support `@default(uuid(7))` or `@default(uuidv7())` for time-ordered UUIDv7
values generated by the database.

Text keys can default to identifiers Nautilus generates, since no database
computes them: `cuid()` (25 characters), `cuid(2)` (a CUID2, 24 characters),
`nanoid()` (21 URL-safe characters, or `nanoid(n)`) and `ulid()` (26
characters, sortable by creation time). A create that leaves such a field out
gets a fresh value, and the column has no `DEFAULT`, so rows inserted with
other tools have to supply it. `dbgenerated("…")` takes any SQL expression as
the column's `DEFAULT`; write it the way the database reports it back (what
`db pull` shows), or every `db push` sees it change.

```prisma
model Session {
  id      String @id @default(cuid())
  code    String @unique @default(nanoid(10))
  traceId String @default(ulid())
  weight  Float  @default(dbgenerated("random()")) // PostgreSQL
}
```

For PostGIS, declare the PostgreSQL extension as `postgis` and use `Geometry`
or `Geography` fields. Client APIs represent these values as text
WKT/EWKT/EWKB strings; PostgreSQL parameters are cast to `geometry` or
`geography` during query rendering.

For pgvector, declare the PostgreSQL extension as `vector` and use a sized
`Vector(dim)` field:

```prisma
datasource db {
  provider   = "postgresql"
  url        = env("DATABASE_URL")
  extensions = [vector]
}

model Embedding {
  id     Int @id
  vector Vector(1536)
}
```

The extension list is declarative: if an extension is installed in the live
database but is not listed in the datasource, `db status`/`db push` will propose
a destructive `DROP EXTENSION IF EXISTS` without `CASCADE`.
Set `preserve_extensions = true` when your database contains extensions managed
by another app or platform and Nautilus should leave those extra live extensions
alone.

#### Vector indexes (HNSW / IVFFlat)

`Vector(dim)` fields can be backed by an `Hnsw` or `Ivfflat` index using the
standard `@@index` attribute. The opclass (`vector_l2_ops`, `vector_ip_ops`, or
`vector_cosine_ops`) selects the distance metric the index is built for, and
the build-time parameters are passed through unchanged:

```prisma
model Embedding {
  id        Int       @id
  embedding Vector(1536)

  // HNSW (graph-based, fast queries, slower build)
  @@index([embedding], type: Hnsw, opclass: vector_cosine_ops, m: 16, ef_construction: 64)
}

model EmbeddingIvf {
  id        Int       @id
  embedding Vector(1536)

  // IVFFlat (list-based, faster build, requires `lists`)
  @@index([embedding], type: Ivfflat, opclass: vector_l2_ops, lists: 100)
}
```

Nautilus emits `CREATE INDEX … USING hnsw|ivfflat (col opclass)
WITH (m = …, ef_construction = …, lists = …)`. The opclass and `WITH (...)`
parameters are part of the index identity in the diff: changing any of them
produces an `IndexDropped` + `IndexAdded` pair on `db push`, so the live and
declared schemas always agree.

#### Nearest-neighbor queries

Queries on `Vector(dim)` fields support a `nearest` argument that orders
results by distance to a query vector. The metric is explicit, `take` is
mandatory, and `nearest` cannot be combined with `cursor`, `distinct`, or
backward pagination.

```ts
// JavaScript / TypeScript
const results = await db.embedding.findMany({
  nearest: {
    field: "embedding",
    query: [0.12, 0.04, /* … */],
    metric: "cosine", // "l2" | "innerProduct" | "cosine"
  },
  take: 10,
});
```

```python
# Python
results = await db.embedding.find_many(
    nearest={
        "field": "embedding",
        "query": [0.12, 0.04, ...],
        "metric": "cosine",
    },
    take=10,
)
```

```java
// Java — the generated `Nearest` builder exposes one accessor per vector
// field on the model, so on `Embedding { embedding Vector(1536) }` the call
// is `n.embedding()` rather than `n.field("embedding")`.
var results = db.embedding().findMany(args -> args
    .nearest(n -> n
        .embedding()
        .query(List.of(0.12f, 0.04f /*, … */))
        .metric(EmbeddingDsl.VectorMetric.COSINE))
    .take(10));
```

```rust
// Rust — one `{field}_nearest` constructor per vector field of the model,
// so the field name is checked at compile time.
let results = Embedding::nautilus(&client)
    .find_many(FindManyArgs {
        nearest: Some(Embedding::embedding_nearest(
            vec![0.12, 0.04 /*, … */],
            VectorMetric::Cosine,
        )),
        take: Some(10),
        ..Default::default()
    })
    .await?;
```

The `metric` value maps to the pgvector distance operator used in `ORDER BY`:
`l2` → `<->`, `innerProduct` → `<#>`, `cosine` → `<=>`. Pair the chosen metric
with the matching opclass on the index (`vector_l2_ops`, `vector_ip_ops`,
`vector_cosine_ops`) for the planner to pick the index up.

Generated clients are local build artifacts, not registry packages. If your
schema uses `output = "./db"`, the normal consumption path is to import that
directory directly, for example `from db import Nautilus` in Python or
`import { Nautilus } from "./db/index.js"` in JavaScript. For Java, configure
`package`, `group_id`, and `artifact_id`; then either depend on the generated
`output` module from Maven/Gradle or set `mode = "jar"` and use
`output/dist/{artifactId}.jar` together with `output/dist/lib/*` from plain
`javac` / `java`.

### Java generator setup

If you target Java, configure the generator block explicitly:

```prisma
generator client {
  provider    = "nautilus-client-java"
  output      = "db"
  package     = "com.example.db"
  group_id    = "com.example"
  artifact_id = "nautilus-client"
  interface   = "async"
  mode        = "jar" // optional; default is "maven"
}
```

With `mode = "maven"`, depend on the generated `db/` module from Maven or
Gradle. With `mode = "jar"`, `nautilus generate` also writes:

- `db/dist/nautilus-client.jar`
- `db/dist/lib/*.jar`

For plain Java usage, compile and run against those files directly.

POSIX:

```bash
javac --release 21 -cp "db/dist/nautilus-client.jar:db/dist/lib/*" Main.java
java -cp ".:db/dist/nautilus-client.jar:db/dist/lib/*" Main
```

Windows:

```powershell
javac --release 21 -cp "db\dist\nautilus-client.jar;db\dist\lib\*" Main.java
java -cp ".;db\dist\nautilus-client.jar;db\dist\lib\*" Main
```

## Usage Examples

### CRUD Operations

#### Python

**Async context manager**:

```python
import asyncio
from db import Nautilus

async def main():
    async with Nautilus() as client:
        # Create a user with enum, array, and composite type
        user = await client.user.create({
            "email": "alice@example.com",
            "username": "alice",
            "name": "Alice Smith",
            "role": "ADMIN",
            "tags": ["vip", "early-adopter"],
            "address": {
                "street": "123 Main St",
                "city": "Portland",
                "zip": "97201",
                "country": "US",
            },
        })

        # Find unique by @unique field
        found = await client.user.find_unique(where={"email": "alice@example.com"})

        # Find many with enum filter
        admins = await client.user.find_many(where={"role": "ADMIN"})

        # Update — updatedAt is set automatically
        updated = await client.user.update(
            where={"email": "alice@example.com"},
            data={"role": "MODERATOR", "bio": "Hello world"},
        )

        # Create a product — finalPrice is computed automatically
        product = await client.product.create({
            "name": "Mechanical Keyboard",
            "slug": "mechanical-keyboard",
            "price": 149.99,
            "discount": 20.00,
            # finalPrice = 129.99 (computed: price - discount)
            "stock": 50,
            "tags": ["electronics", "peripherals"],
            "metadata": {"weight_kg": 0.8, "color": "black"},
        })

        # Delete
        await client.user.delete(where={"email": "alice@example.com"})

asyncio.run(main())
```

**Manual connect / disconnect:**

```python
client = Nautilus()
await client.connect()

user = await client.user.create({
    "email": "alice@example.com",
    "username": "alice",
    "name": "Alice Smith",
})

await client.disconnect()
```

**Auto-register — call operations directly from model classes:**

```python
from db import Nautilus, User, Product

async with Nautilus(auto_register=True) as client:
    # No need to go through `client.user` — use User.nautilus directly
    user     = await User.nautilus.create({"email": "alice@example.com", "username": "alice", "name": "Alice Smith"})
    admins   = await User.nautilus.find_many(where={"role": "ADMIN"})
    products = await Product.nautilus.find_many(where={"active": True})
```

#### JavaScript / TypeScript

```typescript
import { Nautilus } from './db/index.js';

async function main() {
    const client = new Nautilus();
    await client.connect();

    // Create with enum, array, and composite type
    const user = await client.user.create({
        data: {
            email: 'alice@example.com',
            username: 'alice',
            name: 'Alice Smith',
            role: 'ADMIN',
            tags: ['vip', 'early-adopter'],
            address: {
                street: '123 Main St',
                city: 'Portland',
                zip: '97201',
                country: 'US',
            },
        },
    });

    // Find unique
    const found = await client.user.findUnique({
        where: { email: 'alice@example.com' },
    });

    // Find many with enum filter
    const admins = await client.user.findMany({
        where: { role: 'ADMIN' },
    });

    // Update — updatedAt is set automatically
    const updated = await client.user.update({
        where: { email: 'alice@example.com' },
        data: { role: 'MODERATOR', bio: 'Hello world' },
    });

    // Create a product — finalPrice is computed automatically
    const product = await client.product.create({
        data: {
            name: 'Mechanical Keyboard',
            slug: 'mechanical-keyboard',
            price: 149.99,
            discount: 20.0,
            stock: 50,
            tags: ['electronics', 'peripherals'],
            metadata: { weight_kg: 0.8, color: 'black' },
        },
    });

    // Delete
    await client.user.delete({
        where: { email: 'alice@example.com' },
    });

    await client.disconnect();
}

main();
```

#### Java

Assume `provider = "nautilus-client-java"` and `interface = "async"` in the
generator block.

```java
import com.example.db.client.Nautilus;
import com.example.db.client.NautilusOptions;
import com.example.db.enums.Role;
import com.example.db.model.User;
import java.math.BigDecimal;
import java.util.List;

public final class App {
    public static void main(String[] args) {
        try (var client = new Nautilus(new NautilusOptions().autoRegister(true))) {
            User user = client.user().create(u -> u
                .email("alice@example.com")
                .username("alice")
                .name("Alice Smith")
                .role(Role.ADMIN)
                .tags(List.of("vip", "early-adopter"))
            ).join();

            User found = client.user().findUnique(q -> q
                .where(w -> w.email("alice@example.com"))
            ).join();

            List<User> admins = User.nautilus().findMany(q -> q
                .where(w -> w.role(Role.ADMIN))
            ).join();

            client.user().update(q -> q
                .where(w -> w.email("alice@example.com"))
                .data(u -> u
                    .role(Role.MODERATOR)
                    .bio("Hello world")
                )
            ).join();

            client.product().create(p -> p
                .name("Mechanical Keyboard")
                .slug("mechanical-keyboard")
                .price(new BigDecimal("149.99"))
                .discount(new BigDecimal("20.00"))
                .stock(50)
                .tags(List.of("electronics", "peripherals"))
            ).join();

            client.user().delete(q -> q
                .where(w -> w.email("alice@example.com"))
            ).join();
        }
    }
}
```

If you generate `interface = "sync"`, the same API shape returns plain values
instead of `CompletableFuture`, so you can drop `.join()`.

#### Rust

Assume `provider = "nautilus-client-rs"`, `interface = "async"` and
`output = "db"` in the generator block. `nautilus generate` writes a crate named
`nautilus-client` to `db/` and adds it to the members of the Cargo workspace
that contains it; the crates that use it depend on it by path:

```toml
[dependencies]
db = { package = "nautilus-client", path = "../db" }
```

```rust
use db::{
    Address, Client, Product, ProductCreateInput, Role, User, UserCreateInput, UserDeleteArgs,
    UserUpdateArgs, UserUpdateInput,
};
use db::nautilus_core::{FindManyArgs, FindUniqueArgs, IncludeRelation};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let client = Client::postgres(&std::env::var("DATABASE_URL")?).await?;

    // Create with enum, array, and composite type
    let user = User::nautilus(&client)
        .create(UserCreateInput {
            email: Some("alice@example.com".into()),
            username: Some("alice".into()),
            name: Some("Alice Smith".into()),
            role: Some(Role::Admin),
            tags: Some(vec!["vip".into(), "early-adopter".into()]),
            address: Some(Some(Address {
                street: "123 Main St".into(),
                city: "Portland".into(),
                zip: "97201".into(),
                country: "US".into(),
            })),
            ..Default::default()
        })
        .await?;

    // Find unique with eager-loaded relations
    let found = User::nautilus(&client)
        .find_unique(
            FindUniqueArgs::new(User::email().eq("alice@example.com"))
                .with_include("orders", IncludeRelation::plain()),
        )
        .await?;

    // Find many with enum filter
    let admins = User::nautilus(&client)
        .find_many(FindManyArgs {
            where_: Some(User::role().eq(Role::Admin)),
            ..Default::default()
        })
        .await?;

    // Update — updatedAt is set automatically
    let updated = User::nautilus(&client)
        .update(UserUpdateArgs {
            where_: Some(User::email().eq("alice@example.com")),
            data: UserUpdateInput {
                role: Some(Role::Moderator),
                bio: Some(Some("Hello world".into())),
                ..Default::default()
            },
        })
        .await?;

    // Create a product — finalPrice is computed automatically
    let product = Product::nautilus(&client)
        .create(ProductCreateInput {
            name: Some("Mechanical Keyboard".into()),
            slug: Some("mechanical-keyboard".into()),
            price: Some(rust_decimal::Decimal::new(14999, 2)),
            discount: Some(rust_decimal::Decimal::new(2000, 2)),
            stock: Some(50),
            tags: Some(vec!["electronics".into(), "peripherals".into()]),
            metadata: Some(Some(serde_json::json!({
                "weight_kg": 0.8,
                "color": "black"
            }))),
            ..Default::default()
        })
        .await?;

    // Delete
    User::nautilus(&client)
        .delete(UserDeleteArgs {
            where_: Some(User::email().eq("alice@example.com")),
        })
        .await?;

    Ok(())
}
```

### Case-insensitive filters

A string filter compares text the way the database does by default:
PostgreSQL tells upper from lower case, MySQL's default collations do not, and
on SQLite `=` does while the `LIKE` behind `contains`, `startsWith` and
`endsWith` ignores the case of ASCII letters. `mode: "insensitive"` makes every
operator of the filter ignore case on every database, by lowering both sides
with `LOWER`:

```python
users = await client.user.find_many(
    where={"email": {"equals": "Alice@Example.com", "mode": "insensitive"}}
)
```

```typescript
const users = await client.user.findMany({
    where: { name: { contains: 'smith', mode: 'insensitive' } },
});
```

```java
List<User> users = client.user().findMany(q -> q
    .where(w -> w.nameContainsIgnoreCase("smith"))
).join();
```

```rust
let users = User::nautilus(&client)
    .find_many(FindManyArgs {
        where_: Some(User::name().contains_ignore_case("smith")),
        ..Default::default()
    })
    .await?;
```

The mode applies to `String`, `Char`, `VarChar` and `Citext` fields, and to
each of their operators: `equals`, `not`, `in`, `notIn`, `lt`, `lte`, `gt`,
`gte`, `contains`, `startsWith` and `endsWith`; it works in relation filters,
include filters, counts, mutations and `having` too. Java has an `…IgnoreCase`
method beside each string operator (`emailEqualsIgnoreCase`,
`nameInIgnoreCase`, …). Rust has `eq_ignore_case`, `contains_ignore_case`,
`starts_with_ignore_case` and `ends_with_ignore_case` on a string column, and
`Expr::lower` on both sides of any other comparison.

SQLite's `LOWER` folds ASCII letters only, so `É` and `é` still differ there. A
plain index on the column does not serve a folded comparison; an index on the
expression `lower(column)` does.

In a `where` filter, `AND` and `OR` accept a filter object or an array of
filter objects. `NOT: [a, b]` negates the conjunction of the listed filters,
so a row matches when it fails at least one of them. Use
`NOT: { OR: [a, b] }` to match rows that satisfy neither filter.
In a raw `like` pattern, backslash escapes the next character. The
`contains`, `startsWith` and `endsWith` operators take literal text.

### List filters and `push`

A list field (`tags String[]`) is filtered by what it holds: `has` takes one
element, `hasEvery` and `hasSome` a list of them, `isEmpty` a boolean. An
update writes the whole list, or appends to it with `push`, an element or a
list of elements; the database appends to the list the row holds when the
statement runs, so two concurrent pushes both land.

```python
posts = await client.post.find_many(
    where={"tags": {"has_some": ["rust", "go"]}, "NOT": {"tags": {"has": "draft"}}}
)
await client.post.update(where={"id": 1}, data={"tags": {"push": "release"}})
```

```typescript
const posts = await client.post.findMany({
    where: { tags: { hasEvery: ['rust', 'async'] } },
});
await client.post.update({ where: { id: 1 }, data: { tags: { push: ['a', 'b'] } } });
```

```java
List<Post> posts = client.post().findMany(q -> q
    .where(w -> w.tagsHas("rust").tagsIsEmpty(false))
).join();
client.post().update(u -> u.where(w -> w.id(1)).data(d -> d.tagsPush("release"))).join();
```

```rust
let posts = Post::nautilus(&client)
    .find_many(FindManyArgs {
        where_: Some(Post::tags().has_some(vec!["rust".into(), "go".into()])),
        ..Default::default()
    })
    .await?;
Post::nautilus(&client)
    .update(PostUpdateArgs {
        where_: Some(Post::id().eq(1)),
        data: PostUpdateInput {
            tags: Some(ListUpdate::Push(vec!["release".into()])),
            ..Default::default()
        },
    })
    .await?;
```

A list never written is NULL in the database, and every client reads it as an
empty list. The filters treat it the same way: `isEmpty` holds for it, `has`
does not and so `NOT` of `has` does, and `push` makes it the elements pushed.
`hasEvery` with no elements holds for every row, `hasSome` with none for no row.
The filters work in relation filters, include filters, counts and mutations
too.

The element filters and `push` take lists of enums and of every scalar except
`Json`, `Jsonb`, `Xml`, `Bytes`, `Hstore`, vectors and the spatial types, whose
lists take only `isEmpty` and are written whole. On PostgreSQL the filters are
`@>` and `&&` on the native array, which a GIN index on the column serves. On
SQLite and MySQL a list is the JSON array the client wrote, and its elements
compare as JSON values: a timestamp or a decimal matches only when it is spelled
as it was written, and strings compare case-sensitively.

### Relation counts

`_count` in `include` or `select` returns how many children each row has in its
to-many relations, without loading them: `True` counts every one of them, a
`select` the relations it names, each optionally with a `where` that keeps only
some children. An included relation takes `_count` in its own `include`, and
`orderBy` sorts by a count.

```python
users = await client.user.find_many(
    include={"_count": {"select": {"posts": True, "comments": {"where": {"approved": True}}}}},
    order_by=[{"posts": {"_count": "desc"}}],
)
print(users[0].relation_count.posts, users[0].relation_count.comments)
```

```typescript
const users = await client.user.findMany({
    include: { posts: { include: { _count: true } }, _count: { select: { posts: true } } },
    orderBy: { posts: { _count: 'desc' } },
});
console.log(users[0]._count?.posts, users[0].posts?.[0]._count?.comments);
const counted = await client.user.findMany({ select: { email: true, _count: true } });
```

```java
List<User> users = client.user().findMany(q -> q
    .include(i -> i.relationCount(c -> c.posts().comments(w -> w.approved(true))))
    .orderBy(o -> o.posts(r -> r.count(SortOrder.DESC)))
).join();
Long posts = users.get(0).relationCount().posts();
```

```rust
let users = User::nautilus(&client)
    .find_many(FindManyArgs {
        count: RelationCounts::None
            .with(RelationCount::new("posts"))
            .with(RelationCount::new("comments").with_filter(Comment::approved().eq(true))),
        order_by: vec![OrderBy::by_relation_count("posts", OrderDir::Desc)],
        ..Default::default()
    })
    .await?;
let posts: Option<i64> = users[0]._count.and_then(|count| count.posts);
```

Every row carries the counts under `_count`, keyed by relation name as the
schema spells it (Python reads them as `relation_count`, Java as
`relationCount()`); a relation the read did not count is missing there, `None`
or `null`. One-to-many, implicit many-to-many and self relations are counted;
a to-one relation is refused. The read stays one statement, each count a
correlated `COUNT(*)` subquery computed for the rows it returns, so an index on
the child's foreign key column keeps it cheap (PostgreSQL does not create one
for a foreign key). Ordering by a count computes it for every row of the model.
In Rust, a read that counts or orders by a count runs on the embedded engine;
`EngineMode::Never` refuses it, and the `find_*_select` projections do not
take counts.

### Creating many rows

`createMany` writes its rows in as few statements as the database's bind limit
allows. A row may leave out fields the others write: those take the column's
default, as in a `create`. `skipDuplicates` leaves out the rows that collide
with the primary key or a unique constraint, stored already or earlier in the
same call, instead of failing; the count and the returned rows cover the rows
inserted.

```python
await client.user.create_many([{"email": "a@x.io"}, {"email": "b@x.io", "name": "Bea"}])
created = await client.user.create_many(rows, skip_duplicates=True)
```

```typescript
const created = await client.user.createMany({ data: rows, skipDuplicates: true });
```

```java
List<User> created = client.user().createManySkipDuplicates(rows).join();
```

```rust
let created = User::nautilus(&client).create_many_skip_duplicates(entries).await?;
```

PostgreSQL and SQLite skip with `ON CONFLICT DO NOTHING`, which catches nothing
but uniqueness. MySQL skips with `INSERT IGNORE`, which also turns the other
errors of a row into warnings: a string cut to its column's length, a missing
required field written as `''` or `0`, a row dropped for its foreign key. The
engine reads the warnings after each statement and undoes the whole call, with
the error MySQL would otherwise have raised, unless every row left out was a
duplicate. On MySQL the Rust client runs `create_many_skip_duplicates` on the
embedded engine, so it fails with `EngineMode::Never`.

MySQL has no `RETURNING`, so there the rows a `createMany` returns are read back
after the insert: by the keys they write, or by the `AUTO_INCREMENT` values the
insert took when none writes one. Rows that mix the two, and any with
`skipDuplicates`, are inserted one at a time; pass `returnData: false`
(`return_data=False`) for a bulk import. SQLite has no `DEFAULT` inside
`VALUES`, so there each run of consecutive rows that leave out the same fields
is a statement of its own. A `createMany` that fails leaves none of its rows
behind, inside a transaction of yours too.

### Omitting fields

`@omit` on a field leaves it out of every result: reads, included rows at any
depth, streamed chunks and the rows a write returns. The engine applies it, so
every client gets it from the schema alone. The field can still be written,
filtered, sorted and grouped on.

```prisma
model User {
  id           Int    @id
  email        String @unique
  passwordHash String @omit
}
```

A query brings an `@omit` field back with `omit: {field: false}`, or by naming
it in `select`, and leaves any other field out with `omit: {field: true}`. Reads
(`findMany`, `findFirst`, `findUnique` and their `OrThrow` forms, streams), the
`include` of a relation and the writes that return rows (`create`,
`createMany`, `update`, `upsert`, `delete`, and `deleteMany` with `returnData`)
take `omit`.

```python
user = await client.user.find_unique(where={"id": 1})
user.password_hash                      # None, and not in model_fields_set
user = await client.user.find_unique(where={"id": 1}, omit={"password_hash": False})
created = await client.user.create(data, omit={"email": True})
```

```typescript
const user = await client.user.findUnique({ where: { id: 1 }, omit: { passwordHash: false } });
user?.passwordHash;                     // string: a literal omit types the result
const posts = await client.post.findMany({ include: { author: { omit: { email: true } } } });
```

```java
User user = client.user().findUnique(f -> f.where(w -> w.id(1)).omit(o -> o.passwordHash(false))).join();
User created = client.user().create(c -> c.id(2).email("b@x.io").passwordHash("…"), o -> o.email()).join();
```

```rust
// Model results never carry an @omit field; a typed projection reads it.
let user = User::nautilus(&client).find_first(args.clone()).await?.unwrap();
assert!(user.password_hash.is_none());
let hashes = User::nautilus(&client)
    .find_many_select(args, |c| (c.id(), c.password_hash()))
    .await?;
```

An omitted field reads as `None` in Python and is left out of
`model_fields_set`; TypeScript objects do not have the key, and the model type
marks an `@omit` field optional; Java reads `null`. In Rust an `@omit` field is
an `Option` on the model struct and `None` in every model result, on every
engine mode; read it with a `find_*_select` projection. `select` and `omit`
cannot be used together, and the primary key, which every result carries,
cannot be left out (`@omit` is also refused on relation fields). A column an
include or the `distinct` emulation of SQLite and MySQL needs as a key is still
read, and dropped before the result is written. Raw queries return what their
SQL selects.

### Raw SQL

`queryRaw` returns the rows a statement selects and `executeRaw` how many rows
it affected. Both are methods of the client and of a transaction's client, and
a value is always bound as a parameter, never written into the text.

A JavaScript template literal, a Python 3.14 t-string and a `Sql` send the text
around each value apart from the values. The engine puts in its database's
placeholders, so the statement runs unchanged on every provider:

```typescript
import { join, raw, sql } from './generated';

const users = await client.$queryRaw<{ id: number }>`SELECT id FROM users WHERE email = ${email}`;
const changed = await client.$executeRaw`UPDATE users SET active = ${false} WHERE id IN (${join(ids)})`;
const active = sql`active = ${true}`;
await client.$queryRaw`SELECT count(*) AS n FROM ${raw('users')} WHERE ${active}`;
```

```python
from generated import Sql, join

users = await client.query_raw(t"SELECT id FROM users WHERE email = {email}")  # Python 3.14
changed = await client.execute_raw(
    Sql(["UPDATE users SET active = ", " WHERE id IN (", ")"], [False, join(ids)])
)
```

A string carries the database's own placeholders, `$1`, `$2`, … on PostgreSQL
and `?` on MySQL and SQLite, with the values after it. In TypeScript a string
only goes to `$queryRawUnsafe` and `$executeRawUnsafe`, so one built by
concatenation never reaches the methods that take a template:

```python
users = await client.query_raw("SELECT id FROM users WHERE email = $1", email)
```

```typescript
const users = await client.$queryRawUnsafe('SELECT id FROM users WHERE email = ?', email);
```

```java
List<JsonNode> users = client.queryRaw("SELECT id FROM users WHERE email = ?", email).join();
long removed = client.executeRaw("DELETE FROM sessions WHERE expires_at < ?", OffsetDateTime.now()).join();
```

```rust
let users = client.query_raw("SELECT id FROM users WHERE email = $1", vec![email.into()]).await?;
let removed = client.execute_raw("DELETE FROM sessions WHERE id = $1", vec![Value::I64(id)]).await?;
```

`join(values)` binds a list separated by commas, and a `Sql` (a `sql` fragment
in TypeScript) inside another is spliced in. `raw("…")` writes its text into
the statement as it is, for a table name say: never pass it a value that comes
from a user.

A date, time, datetime, decimal, UUID, bytes or interval value, and a
JavaScript `bigint`, is bound as its own type, so `WHERE created_at > ${since}`
compares a timestamp on PostgreSQL, which refuses `timestamp > text`. A
JavaScript `Date` is an instant; a naive Python `datetime` and a Java
`LocalDateTime` are a `DateTime`. Any other string stays text, which
PostgreSQL does not compare with a date or a numeric column without a cast
(`${day}::date`), except that one spelled like a UUID binds as a UUID; a JSON
value is sent as text (`::jsonb`).

The count is the database's: an `UPDATE` counts the rows it matched, also on
MySQL, and SQLite answers DDL with the count of the connection's last write.
Raw statements are not kept prepared, so they pass through PgBouncer in
transaction mode. Outside a transaction the engine runs them on the
datasource's `direct_url` when it has one; the Rust client runs them on its own
connection. Their rows are what the database returns, with no `@map` or
`@omit` applied.

### PostgreSQL functions and procedures

Every `function` and `procedure` block of the schema (see
[GRAMMAR.md](crates/nautilus-schema/GRAMMAR.md#function-and-procedure)) gets a
method on the client's `functions` and `procedures` (`$functions` and
`$procedures` in TypeScript), both on the client and on a transaction's client:

```prisma
#[language(sql)]
#[volatility(Stable)]
function posts_by_mood(wanted Mood, max_rows Int = 10) Post[] {
  "SELECT * FROM posts WHERE mood = wanted ORDER BY id LIMIT max_rows"
}

#[language(plpgsql)]
procedure add_post(title String, mood Mood = dbgenerated("'Happy'")) {
  "BEGIN INSERT INTO posts (title, mood) VALUES (title, mood); END;"
}
```

```python
posts = await client.functions.posts_by_mood(wanted=Mood.Grumpy, max_rows=5)
await client.procedures.add_post(title="Hello")
```

```typescript
const posts = await client.$functions.postsByMood({ wanted: Mood.Grumpy, max_rows: 5 });
await client.$procedures.addPost({ title: 'Hello' });
```

```java
List<Post> posts = client.functions().postsByMood(Mood.Grumpy, args -> args.maxRows(5));
client.procedures().addPost("Hello");
```

```rust
let posts = client.functions().posts_by_mood(Mood::Grumpy).max_rows(5).await?;
client.procedures().add_post("Hello").await?;
```

Python and TypeScript take the arguments by name. Java and Rust take the
arguments without a default in order; Java sets the others in a
`Consumer` of the call's arguments, Rust on the call it returns before awaiting
it (`exec()` in the sync client). An argument left out, or `undefined` in
TypeScript, takes its default; `None` or `null` passes NULL. Every argument
and every result is nullable, since any function can be called with NULL or
return it. A Rust argument takes the value, an `Option` of it, or a `&str` for
a string.

A function that returns a model's rows (`Post[]`) gives a list of models, one
that returns a single row (`Post`) the model or nothing when it returns no
row. A scalar, enum or composite type comes back as the client's type for a
field of that type, an array as a list whose elements may be null, a SQL type
such as `"tsvector"` as its text, and `Void` as nothing.

A call names the overload it runs. Two routines with one name are one method
with overloads when the client's language can tell them apart: Python and
TypeScript by the names of the arguments passed, Java by the types of the
arguments without a default. Rust has no overloads. `#[client_name(name)]`
gives a routine its own method name, written in snake_case and spelled in each
client's convention; generation fails when two routines would be the same
method.

A procedure that runs `COMMIT` or `ROLLBACK` fails inside a transaction:
PostgreSQL ends a transaction only from a `CALL` made outside one. Trigger
functions have no method, and a routine that takes a table's row as an
argument has none either: generation warns, and raw SQL calls it.

The Python, TypeScript and Java clients call through the engine's
`query.callFunction` and `query.callProcedure`; a `nautilus` older than these
methods answers `Invalid method`. The Rust client runs the call itself.

#### A function as the rows of a read

A function that returns a model's rows can stand in for the model's table: the
call, not run, is the `source` of a read. The read takes its rows from the
function, and its `where`, ordering, pagination, cursor, `include`, `select`,
relation counts and aggregates apply to them:

```python
happy = client.functions.posts_by_mood.args(wanted=Mood.Happy)
posts = await client.post.find_many(source=happy, where={"title": {"startswith": "a"}}, take=10)
total = await client.post.count(source=happy)
```

```typescript
const happy = client.$functions.postsByMood.args({ wanted: Mood.Happy });
const posts = await client.post.findMany({ source: happy, where: { title: { startsWith: 'a' } }, take: 10 });
```

```java
FunctionSource<Post> happy = client.functions().postsByMood.args(Mood.Happy);
List<Post> posts = client.post().findMany(a -> a.source(happy).take(10));
```

```rust
let happy = client.functions().posts_by_mood(Mood::Happy).max_rows(50).source();
let posts = Post::nautilus(&client)
    .find_many(FindManyArgs { source: Some(happy), take: Some(10), ..Default::default() })
    .await?;
```

`find_many`, `find_first`, `stream_many`, `count`, `aggregate`, `group_by` and
`explain` take a source; `find_unique` does not. `.args(...)` takes the
arguments the call takes and picks the overload the same way; a function has
it only when an overload returns rows, and its result is typed by their model,
so a source of `Post` rows given to an `Author` read is a type error in Python,
TypeScript and Java (the engine refuses it at run time too). In Rust every
function that returns rows gives a call, awaited (or run with `exec()`) as
before, whose `source()` is the source of a read. Such a read runs on the
embedded engine, so `stream_many`, which runs without it, refuses one. A
function that returns a single row reads as no row when it returns NULL.
Sources are PostgreSQL only; a `nautilus` older than them refuses the argument.

### Query events and tracing

A query listener gets every statement the engine runs: its SQL with the
placeholders, the bound values, how long it took, when it started, whether it
succeeded, what the engine was doing (`Query`, `Insert`, `Count`, `queryRaw`, …),
the id of the call that ran it and its transaction, if any:

```typescript
const off = client.$on('query', (event) => {
  console.log(`${event.durationMs.toFixed(2)} ms  ${event.sql}`, event.params);
});
off(); // removes the listener
```

```python
@client.on_query
def log_query(event: QueryEvent) -> None:
    print(f"{event.duration_ms:.2f} ms  {event.sql}", event.params)

client.off_query(log_query)
```

```java
Consumer<QueryEvent> log = event -> System.out.printf("%.2f ms  %s%n", event.durationMs(), event.sql());
client.onQuery(log);
client.offQuery(log);
```

A listener can also be declared once for the whole application. In Python,
`on_query` and `off_query` from the generated package register one for every
client of the process, connected now or later, and `event.client` is the
client that ran the statement. In Java, a method with one `QueryEvent`
argument marked `@OnQuery`, in a package listed in
`NautilusOptions.eventPackages`, is a listener of each client that scans it,
like the CRUD event handlers: static, or called on an instance made with the
class's no-argument constructor. A method with any other argument makes the
client's constructor throw.

```python
from db import QueryEvent, on_query

@on_query
def log_query(event: QueryEvent) -> None:
    print(f"{event.duration_ms:.2f} ms  {event.sql}")
```

```java
public final class QueryLog {
    @OnQuery
    static void log(QueryEvent event) {
        System.out.printf("%.2f ms  %s%n", event.durationMs(), event.sql());
    }
}

var client = new Nautilus(new NautilusOptions().eventPackages("com.example.app.listeners"));
```

A client's engine reports statements only while the client has a listener,
its own or one of these, so without one they cost nothing. A statement is reported before the reply of the call
that ran it: when `await client.user.create(…)` returns, the listener has seen
its `INSERT`. Listeners run on the client's reader (the event loop in
JavaScript and Python, a background thread with Python's sync interface and in
Java) and must not block it; a Python coroutine function runs as a task. A
listener that throws is logged and the others still run. The values are in the
JSON shape results use: a `Decimal` as a string, bytes as base64, dates and
instants as ISO 8601 text. Transaction control (`BEGIN`, `COMMIT`) is not
reported.

**OpenTelemetry.** The released `nautilus` binaries export spans over OTLP/HTTP
(protobuf) when `OTEL_EXPORTER_OTLP_ENDPOINT` (or
`OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`) is set in the application's environment,
which the engine inherits. Each call is a span named after its method
(`query.findMany`), with a child span per statement following the database
conventions: `db.system.name`, `db.query.text` (never the values) and
`db.operation.name`, which names the span (`SELECT`); a call or statement that
fails has an error status. The headers, timeout,
sampler and resource attributes come from the usual `OTEL_*` variables;
`service.name` is `nautilus-engine` unless `OTEL_SERVICE_NAME` says otherwise,
and `OTEL_SDK_DISABLED=true` turns the export off. Only `http/protobuf` is
spoken: with `grpc` or `http/json` the engine logs a warning and exports
nothing.

The engine's spans continue the application's trace. The Python client sends
the context of the active span when `opentelemetry-api` is installed, the
JavaScript client when `@opentelemetry/api` is, and the Java client when
`io.opentelemetry.api` is on the classpath (read through reflection, so the
client adds no dependency); the Java client's async methods take the span of
the thread that called them. Spans the engine still holds when the client
disconnects are sent before it exits; the client waits up to five seconds for
that.

**Rust.** The Rust client runs each statement, on its own connection or through
the in-process engine, in a `tracing` span with the same fields, on target
`nautilus::query` at `info`, as a child of the caller's current span. A
subscriber that admits that target sees them, and `tracing-opentelemetry` in
the application exports them; the client itself has no OpenTelemetry
dependency.

### Streaming Reads

Use `findMany` / `find_many` when you want the final collection in memory and
the result set is small or medium. Use `streamMany` / `stream_many` for large
forward scans, exports, or row-by-row processing where lower time-to-first-row
and bounded client memory matter more.

| Runtime | Buffered API | Streaming API | Notes |
| --- | --- | --- | --- |
| Python | `find_many(...) -> list[Model]` | `stream_many(...) -> AsyncIterator[Model]` | Available on async clients only |
| JavaScript / TypeScript | `findMany(...) -> Promise<Model[]>` | `streamMany(...) -> AsyncIterable<Model>` | Best fit for `for await ... of` pipelines |
| Java | `findMany(...) -> List<Model>` or `CompletableFuture<List<Model>>` | `streamMany(...) -> Stream<Model>` | Close early with `try`-with-resources |
| Rust | `find_many(...) -> Result<Vec<Model>>` | `stream_many(...) -> Result<impl Stream<...>>` | Available on async clients only |

Keep `findMany` for small pages, eager-loaded relation graphs, or any path
where downstream code genuinely wants a final `Vec` / `List`. Reach for the
streaming APIs when you are exporting many rows, scanning in batches, or
stopping as soon as a predicate matches. Because streaming keeps a database
connection busy until consumption finishes, it should be used deliberately
rather than as the default for every read.

**Python (`interface = "async"`)**

```python
async for user in client.user.stream_many(
    order_by={"id": "asc"},
    chunk_size=256,
):
    print(user.id)
```

**JavaScript / TypeScript**

```typescript
for await (const user of client.user.streamMany({
    orderBy: { id: 'asc' },
    chunkSize: 256,
})) {
    console.log(user.id);
}
```

**Java**

```java
import com.example.db.enums.SortOrder;
import com.example.db.model.User;
import java.util.stream.Stream;

try (Stream<User> users = client.user().streamMany(find -> find
        .orderBy(order -> order.id(SortOrder.ASC))
        .chunkSize(256))) {
    users.limit(10).forEach(user -> System.out.println(user.id()));
}
```

**Rust (`interface = "async"`)**

```rust
use futures::TryStreamExt;
use db::{User, nautilus_core::FindManyArgs};

let users = User::nautilus(&client).stream_many(FindManyArgs {
    order_by: vec![User::id().asc()],
    ..Default::default()
})?;
let mut users = std::pin::pin!(users);

while let Some(user) = users.try_next().await? {
    println!("{}", user.id);
}
```

### Transactions

#### Python

```python
import asyncio
from db import Nautilus

async def main():
    async with Nautilus() as client:
        # Context-manager style
        async with client.transaction() as tx:
            user = await tx.user.create({
                "email": "bob@example.com",
                "username": "bob",
                "name": "Bob Jones",
            })
            order = await tx.order.create({
                "userId": user.id,
                "status": "CONFIRMED",
                "totalAmount": 149.99,
            })
            await tx.order_item.create({
                "orderId": order.id,
                "productId": 1,
                "quantity": 1,
                "unitPrice": 149.99,
                # lineTotal = 149.99 (computed: quantity * unitPrice)
            })
            # auto-committed on exit; rolled back on exception

        # Callback style
        async def promote(tx):
            sender = await tx.user.update(
                where={"email": "alice@example.com"},
                data={"role": "USER"},
            )
            receiver = await tx.user.update(
                where={"email": "bob@example.com"},
                data={"role": "ADMIN"},
            )
            return sender, receiver

        result = await client.transaction(promote, timeout_ms=10000)

asyncio.run(main())
```

#### JavaScript / TypeScript

```typescript
import { Nautilus } from './db/index.js';

async function main() {
    const client = new Nautilus();
    await client.connect();

    const result = await client.$transaction(async (tx) => {
        const user = await tx.user.create({
            data: { email: 'bob@example.com', username: 'bob', name: 'Bob Jones' },
        });
        const order = await tx.order.create({
            data: {
                userId: user!.id,
                status: 'CONFIRMED',
                totalAmount: 149.99,
            },
        });
        await tx.orderItem.create({
            data: {
                orderId: order!.id,
                productId: 1,
                quantity: 1,
                unitPrice: 149.99,
            },
        });
        return order;
    });

    await client.disconnect();
}

main();
```

#### Java

Assume `provider = "nautilus-client-java"` and `interface = "async"` in the
generator block.

```java
import com.example.db.client.Nautilus;
import com.example.db.enums.OrderStatus;
import com.example.db.model.Order;
import java.math.BigDecimal;

public final class App {
    public static void main(String[] args) {
        try (var client = new Nautilus()) {
            Order order = client.transaction(tx ->
                tx.user().create(u -> u
                    .email("bob@example.com")
                    .username("bob")
                    .name("Bob Jones")
                ).thenCompose(user ->
                    tx.order().create(o -> o
                        .userId(user.id())
                        .status(OrderStatus.CONFIRMED)
                        .totalAmount(new BigDecimal("149.99"))
                    ).thenCompose(order ->
                        tx.orderItem().create(i -> i
                            .orderId(order.id())
                            .productId(1L)
                            .quantity(1)
                            .unitPrice(new BigDecimal("149.99"))
                        ).thenApply(ignored -> order)
                    )
                )
            ).join();
        }
    }
}
```

#### Rust

```rust
use db::{
    Client, Order, OrderCreateInput, OrderItem, OrderItemCreateInput, OrderStatus,
    TransactionOptions, User, UserCreateInput,
};
use rust_decimal::Decimal;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let client = Client::postgres(&std::env::var("DATABASE_URL")?).await?;

    let order = client.transaction(TransactionOptions::default(), |tx| Box::pin(async move {
        let user = User::nautilus(&tx)
            .create(UserCreateInput {
                email: Some("bob@example.com".into()),
                username: Some("bob".into()),
                name: Some("Bob Jones".into()),
                ..Default::default()
            })
            .await?;

        let order = Order::nautilus(&tx)
            .create(OrderCreateInput {
                user_id: Some(user.id),
                status: Some(OrderStatus::Confirmed),
                total_amount: Some(Decimal::new(14999, 2)),
                ..Default::default()
            })
            .await?;

        OrderItem::nautilus(&tx)
            .create(OrderItemCreateInput {
                order_id: Some(order.id),
                product_id: Some(1),
                quantity: Some(1),
                unit_price: Some(Decimal::new(14999, 2)),
                ..Default::default()
            })
            .await?;

        Ok(order)
    })).await?;

    Ok(())
}
```

## Client targets

| Generator provider | Output | Notes |
| --- | --- | --- |
| `nautilus-client-rs` | Rust crate | Its `Cargo.toml` depends on the Nautilus crates on crates.io at the version of the generator. By default the crate joins the Cargo workspace that contains `output` (`--no-install` leaves the workspace alone); `--standalone` makes it a workspace of its own |
| `nautilus-client-py` | Python package | Default workflow: import the generated `output` package directly. `install = true` copies the same generated files into Python `site-packages/nautilus` for local convenience; it does not publish anything to PyPI. Supports `interface = "sync"` or `interface = "async"`; `recursive_type_depth` is currently Python-only |
| `nautilus-client-js` | JS runtime + `.d.ts` typings | Default workflow: import from the generated `output` directory. `install = true` copies the same generated files into the nearest `node_modules/nautilus`; it does not publish an npm package |
| `nautilus-client-java` | Generated Maven module or plain jar bundle | Default workflow: depend on the generated `output` module from your Java build. Set `mode = "jar"` to also build `output/dist/{artifactId}.jar` plus `output/dist/lib/*.jar` for plain Java usage; temporary build artifacts are cleaned before `generate` returns. `install = true` is currently ignored for Java |

`nautilus-client-rs`, `nautilus-client-py`, `nautilus-client-js`, and `nautilus-client-java` are schema
provider names that select the generator. They are not necessarily the module
or package names you import at runtime.

A relative `output` is read from the directory of the schema file that declares
the generator block, as an `import` is, whatever directory `nautilus generate`
runs in. The output directory belongs to the generator: every run replaces it
whole, so keep hand-written code outside it. Each run leaves a
`.nautilus-generated` file in it, and `generate` refuses to replace a directory
that is not empty and lacks that file, so pointing `output` at `src` stops with
an error instead of deleting your sources. A client generated before 2.0 has no
such file: delete its directory once and generate again.

## CLI surface

| Command group | What it covers |
| --- | --- |
| `generate`, `validate`, `format` | Schema validation, code generation, canonical formatting |
| `db push`, `db status`, `db pull`, `db drop`, `db reset`, `db seed` | Live-database workflows, introspection, destructive resets, seed scripts |
| `migrate generate`, `migrate apply`, `migrate rollback`, `migrate resolve`, `migrate status` | Versioned SQL migrations, baselines, and history repair |
| `engine serve` | Starts the JSON-RPC engine used by generated clients |
| `python install`, `python uninstall` | Installs or removes a Python shim so `python -m nautilus` works without pip packaging |
| `studio` | Downloads the latest platform-specific (`windows` / `linux` / `macos`) Nautilus Studio release, refreshes or uninstalls it, installs runtime deps, and starts the Next.js app |
| `update` | Updates the CLI (and `nautilus-lsp`) with the channel that installed it |

See [crates/nautilus-cli/README.md](crates/nautilus-cli/README.md) for the command-level breakdown.

## Editor support

- `nautilus-lsp` provides diagnostics, completions, hover, go-to-definition, formatting, and semantic tokens.
- A file that declares `import "…"` is analysed together with everything it imports, so cross-file references resolve in the editor and each diagnostic lands on the file that holds it.
- The VS Code extension in [tools/vscode-nautilus-schema](tools/vscode-nautilus-schema/README.md) (you can also download from vscode marketplace) bundles syntax support and can auto-download the `nautilus-lsp` binary on first activation.
- If you already manage the binary yourself, set:

```json
{
  "nautilus.lspPath": "/absolute/path/to/nautilus-lsp"
}
```

## Security

Bind values in raw SQL and build filters from validated request fields. Use
TLS for remote database connections.
