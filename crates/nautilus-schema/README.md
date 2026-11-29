# nautilus-schema

`nautilus-schema` is the parser, validator, formatter, and editor-analysis crate for `.nautilus` files.

## Pipeline

1. Lex source text into typed tokens with spans.
2. Parse tokens into a syntax tree.
3. Validate the tree into a resolved `SchemaIr`.
4. Format from the AST and source; serve editor features from the analysis bundle.

## Main public APIs

| API | Purpose |
| --- | --- |
| `analyze(source)` | One-shot lexer + parser + validator + diagnostics bundle |
| `parse_schema_source(source)` | Strict parse helper for callers that want a syntax AST and want parser recovery errors to fail fast |
| `parse_schema_source_with_recovery(source)` | Parse helper for tools like formatters that need the AST plus recovered parse errors |
| `validate_schema_source(source)` | Parse + validate helper returning both AST and `SchemaIr` |
| `validate_schema(ast)` | Produces `ir::SchemaIr` from an AST |
| `format_schema(ast, source)` | Canonical formatter |
| `completion`, `hover`, `goto_definition` | LSP/editor features |
| `semantic_tokens` | Semantic-token support for editors |
| `Lexer`, `Parser` | Lower-level building blocks for callers that need stage-by-stage access |

## Supported schema constructs

- `datasource` and `generator` blocks
- PostgreSQL datasource extensions via `extensions = [citext, "uuid-ossp"]`
- `model`, `enum`, and `type` declarations
- scalar, enum, composite, relation, optional, and list field types
- mapped names via `@map` / `@@map`
- defaults such as `autoincrement()`, `uuid()`, `uuidv7()` (PostgreSQL), `now()`,
  the identifiers the engine generates (`cuid()`, `cuid(2)`, `nanoid()`, `ulid()`)
  and `dbgenerated("sql")`
- relation metadata including `fields`, `references`, and referential actions
- indexes, unique constraints, checks, and computed fields

## PostgreSQL extensions

Datasource blocks may declare PostgreSQL extensions to install before schema
DDL runs:

```prisma
datasource db {
  provider            = "postgresql"
  url                 = env("DATABASE_URL")
  extensions          = [citext, hstore, ltree, postgis, "uuid-ossp"]
  preserve_extensions = true
}
```

The field is PostgreSQL-only. Entries can be bare identifiers or string
literals, are normalized to lowercase, and are deduplicated in the validated IR.
Unknown names produce warnings rather than hard errors so custom extensions can
still be managed. Extension-backed scalar types currently include `Citext`,
`Hstore`, `Ltree`, PostGIS `Geometry`/`Geography` (declared with
`extensions = [postgis]`), and pgvector's sized `Vector(dim)` (declared with
`extensions = [vector]`); the validator warns when those types are used without
the matching datasource extension. By default extension management is declarative:
extra live extensions are diffed as destructive drops. Set
`preserve_extensions = true` to keep live extensions that are managed outside
Nautilus.

## Minimal usage

```toml
[dependencies]
nautilus_schema = { package = "nautilus-orm-schema", path = "../crates/nautilus-schema" }
```

```rust
use nautilus_schema::analyze;

let result = analyze(source);

for diagnostic in &result.diagnostics {
    eprintln!("{:?}: {}", diagnostic.severity, diagnostic.message);
}

if let Some(ir) = &result.ir {
    println!("validated {} model(s)", ir.models.len());
}
```

If you need lower-level control:

```rust
use nautilus_schema::{validate_schema, Lexer, Parser, TokenKind};

let mut lexer = Lexer::new(source);
let mut tokens = Vec::new();

loop {
    let token = lexer.next_token()?;
    let is_eof = matches!(token.kind, TokenKind::Eof);
    tokens.push(token);
    if is_eof {
        break;
    }
}

let ast = Parser::new(&tokens, source).parse_schema()?;
let ir = validate_schema(ast)?;
println!("validated {} model(s)", ir.models.len());
# Ok::<(), nautilus_schema::SchemaError>(())
```

## Where it is used

- `nautilus-cli` for validate / format / DB workflows
- `nautilus-codegen` for generation inputs
- `nautilus-engine` for runtime model metadata
- `nautilus-lsp` for diagnostics, completion, hover, definitions, formatting, and semantic tokens

## References

Paths below are relative to `src/`. Syntax and resolved data have separate
owners; Rust/Python/JS/Java output type mappings belong to codegen.

| Responsibility | Owner |
| --- | --- |
| Tokens and source spans | `lexer.rs`, `token.rs`, `span.rs` |
| Syntax tree | `ast/`: configuration, models, types, attributes and expressions |
| Parsing and recovery | `parser/`: declarations, fields/attributes, expressions and token handling |
| Semantic rules | `validator/`: names, fields, models, defaults, relations, indexes, views, composites and configuration |
| Resolved schema and lowering | `ir/` defines `SchemaIr`; `validator/ir_builder/` constructs configuration, entities and fields |
| Formatting | `formatter.rs`, consuming the AST and source |
| Completion and hover documentation | `analysis/catalog/`; cursor context and argument suggestions in `analysis/completion/` |
| Multi-file loading and diagnostics | `schema_set.rs`, `analysis/mod.rs`, `diagnostic.rs` |

Validation passes are registered once in
`validator/mod.rs::SchemaValidator::run_validation_passes`. Both `validate_schema`
and `analyze` use that order and stop after name conflicts. The former returns
the first error; the latter collects errors followed by warnings. Add a semantic
pass in its domain module under `validator/` and register it in that shared
sequence before IR construction.

- [GRAMMAR.md](GRAMMAR.md) for the language grammar
- [Contributor guide](../../CONTRIBUTING.md) for scalar and attribute changes across storage, runtime and clients
- [Test map](../../TESTING.md) for parser, validator, formatter, analysis and IR coverage

## Testing

```bash
cargo test -p nautilus-orm-schema
```
