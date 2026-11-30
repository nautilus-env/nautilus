# nautilus-lsp

`nautilus-lsp` is the Language Server Protocol server for `.nautilus` schema files.

It is intentionally thin: almost all schema intelligence lives in `nautilus-schema`, while this crate translates between LSP messages and Nautilus analysis results.

## Capabilities

| Capability | Current behavior |
| --- | --- |
| Diagnostics | Published after open/change/save, to the file each one belongs to, tagged with the version of the text they describe |
| Completion | Schema-aware suggestions, imported declarations, and filesystem paths inside `import` |
| Hover | Uses resolved schema metadata |
| Go to definition | From a field type to its model, enum or type; from a field named in an attribute or expression (`fields`, `references`, `@@id`, `@@index`, `@check`, `@computed`) to that field; from an enum variant in a default or check to the variant; across imported files |
| References | Every mention of a model, enum, type, field or enum variant in the schema, imported files included |
| Document highlight | The mentions of the name under the cursor in the current file |
| Rename | Renames the name and every mention, across files; see below |
| Document symbols | Outline of the blocks of the file and what each declares |
| Workspace symbols | Declarations and their fields or variants in the schemas of the open files |
| Folding | Blocks and multi-line brackets, comment runs, consecutive imports, `// #region` … `// #endregion` |
| Document formatting | Whole-file canonical formatting |
| Semantic tokens | Models, enums, and composite types |
| Text sync | Incremental edits |
| Watched files | `**/*.nautilus`, so editing an imported file outside the editor refreshes analysis |

## Multi-file schemas

A document that declares `import "…"` is analysed together with the files it
imports, transitively. The assembled schema is what resolves names, so a model
referring to an enum in another file is not an error, and each diagnostic is
published to the file that holds it rather than to the open document.

Inside an import string, completion lists directories as import targets or for
navigation, plus `.nautilus` files. The import itself must resolve to a
`.nautilus` file or a directory containing schema files; a missing path,
different file extension, or directory without schema files is reported
directly on the declaration.

Open buffers win over disk: an imported file being edited in another tab is
assembled from the editor's text, and editing any file re-analyses the other
open documents that share its schema. Opening an imported file reads it inside
the schema that imports it, so a model it references from elsewhere still
resolves.

## Rename

A rename never renames anything in the database. When the renamed model,
view, composite type, field or enum variant has no `@@map` / `@map` yet, the
old name is written into one, so the table, column, PostgreSQL type or stored
label stays as it was. Enums cannot be mapped, so renaming an enum renames its
PostgreSQL type.

The server refuses a rename while the schema has syntax errors (a name in the
part that failed to parse would be missed), when the new name is not an
identifier or is a built-in type, when the renamed schema would have more
errors than before (a name already taken, for instance), and when an implicit
many-to-many relation would lose its join table or swap its `A` and `B`
columns. Naming the relation with `@relation("…")` on both sides keeps the
table under a new model name.

References and rename reach the files of the schema the current file belongs
to: a file that imports the renamed declaration but is not part of that
schema, and not open in the editor, is not edited.

## Edits and diagnostics

The server handles several messages at once, and sending diagnostics can wait
for the client to read them. Each edit is applied to the cached text as soon as
it arrives, so edits apply in order and a request sees every edit sent before
it. Diagnostics are sent one analysis at a time, in the order the analyses were
made, and an analysis that a newer edit has already replaced is not sent at
all: during a burst of typing only the latest text is reported. An edit that a
newer one replaces also stops refreshing the other open files of its schema,
which the newer edit refreshes itself.

A file nothing imports is analysed on its own: the server never joins sibling
files it was not told about, which is what keeps a directory of alternative
schemas — one per provider, say — from being merged into duplicate
declarations.

## Running from source

```bash
cargo run -p nautilus-orm-lsp
```

The server speaks stdio and is designed to be launched by an editor integration rather than directly by end users.

## Workspace usage

- The VS Code extension in `tools/vscode-nautilus-schema/` launches this server.
- The server depends on `nautilus-schema` for diagnostics, completion, hover, definitions, references, rename, outline, folding, formatting, and semantic tokens.

## Internal layout

Language rules and shared completion/hover catalogs belong to schema. Follow
the [scalar](../../CONTRIBUTING.md#add-a-scalar-type) or
[attribute](../../CONTRIBUTING.md#add-a-schema-attribute) route there; these
modules own document lifecycle and LSP adaptation. The
[test map](../../TESTING.md) links language analysis and feature coverage.

| Module | Purpose |
| --- | --- |
| `backend` | `tower-lsp` request handlers, and the analyse/publish/refresh sequence |
| `capabilities` | What the server advertises at `initialize` |
| `documents` | The open documents and the schema each is analysed inside |
| `diagnostics` | Publishing and clearing squiggles per file |
| `document` | Cached source + analysis per open document |
| `import_completion` | Filesystem-backed completion for import paths |
| `workspace` | The open file assembled with the files it imports |
| `convert` | Offset/span conversions between Nautilus and LSP |
| `main` | stdio server bootstrap |

## Testing

```bash
cargo test -p nautilus-orm-lsp
```
