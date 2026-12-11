import { test } from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { createRequire } from "node:module";
import oniguruma from "vscode-oniguruma";
import textmate from "vscode-textmate";

const require = createRequire(import.meta.url);
const grammarPath = new URL("../syntaxes/nautilus.tmLanguage.json", import.meta.url);

const wasm = await readFile(require.resolve("vscode-oniguruma/release/onig.wasm"));
await oniguruma.loadWASM(wasm.buffer.slice(wasm.byteOffset, wasm.byteOffset + wasm.byteLength));

const registry = new textmate.Registry({
  onigLib: Promise.resolve({
    createOnigScanner: (patterns) => new oniguruma.OnigScanner(patterns),
    createOnigString: (text) => new oniguruma.OnigString(text),
  }),
  loadGrammar: async (scopeName) => {
    if (scopeName !== "source.nautilus") return null;
    return textmate.parseRawGrammar(await readFile(grammarPath, "utf8"), grammarPath.pathname);
  },
});
const grammar = await registry.loadGrammar("source.nautilus");

/** Tokenizes a whole document and returns one `{ line, text, scopes }` entry per token. */
function tokenize(source) {
  const tokens = [];
  let stack = textmate.INITIAL;
  source.split("\n").forEach((line, index) => {
    const result = grammar.tokenizeLine(line, stack);
    for (const token of result.tokens) {
      tokens.push({
        line: index,
        text: line.slice(token.startIndex, token.endIndex),
        scopes: token.scopes,
      });
    }
    stack = result.ruleStack;
  });
  return tokens;
}

/** Asserts that the `occurrence`-th token whose trimmed text is `text` carries `scope`. */
function expectScope(tokens, text, scope, occurrence = 0) {
  const matches = tokens.filter((token) => token.text.trim() === text);
  assert.ok(matches.length > occurrence, `no token ${JSON.stringify(text)} (#${occurrence})`);
  const { scopes, line } = matches[occurrence];
  assert.ok(
    scopes.includes(scope),
    `${JSON.stringify(text)} on line ${line} has [${scopes.join(", ")}], expected ${scope}`,
  );
}

test("block keywords, names and config keys", () => {
  const tokens = tokenize(
    [
      'import "./enums.nautilus"',
      "datasource db {",
      '  provider = "postgresql"',
      '  url      = env("DATABASE_URL")',
      "}",
      "model User {",
      "}",
    ].join("\n"),
  );
  expectScope(tokens, "import", "keyword.control.import.nautilus");
  expectScope(tokens, "datasource", "keyword.control.nautilus");
  expectScope(tokens, "db", "entity.name.type.nautilus");
  expectScope(tokens, "provider", "support.type.property-name.nautilus");
  expectScope(tokens, "postgresql", "support.constant.property-value.nautilus");
  expectScope(tokens, "url", "support.type.property-name.nautilus");
  expectScope(tokens, "env", "support.function.nautilus");
  expectScope(tokens, "User", "entity.name.type.nautilus");
});

test("fields, scalar types, modifiers and relation arguments", () => {
  const tokens = tokenize(
    [
      "model Post {",
      "  id       Int      @id @default(autoincrement())",
      "  title    String?",
      "  tags     String[]",
      "  labels   String[]!",
      "  authorId Int",
      "  author   User     @relation(fields: [authorId], references: [id], onDelete: Cascade)",
      "}",
    ].join("\n"),
  );
  expectScope(tokens, "id", "variable.other.property.nautilus");
  expectScope(tokens, "Int", "support.type.primitive.nautilus");
  expectScope(tokens, "@id", "entity.name.function.nautilus");
  expectScope(tokens, "autoincrement", "support.function.nautilus");
  expectScope(tokens, "?", "storage.modifier.optional.nautilus");
  expectScope(tokens, "[]", "storage.modifier.array.nautilus");
  expectScope(tokens, "[]", "storage.modifier.array.nautilus", 1);
  expectScope(tokens, "!", "storage.modifier.not-null.nautilus");
  expectScope(tokens, "User", "constant.language.nautilus");
  expectScope(tokens, "fields", "variable.parameter.nautilus");
  expectScope(tokens, "authorId", "variable.other.property.nautilus", 1);
  expectScope(tokens, "Cascade", "constant.language.nautilus");
});

test("default functions", () => {
  const functions = ["uuid", "uuidv7", "now", "cuid", "nanoid", "ulid", "dbgenerated"];
  const tokens = tokenize(
    [
      "model Sample {",
      "  a String @default(uuid())",
      "  b String @default(uuidv7())",
      "  c DateTime @default(now())",
      "  d String @default(cuid(2))",
      "  e String @default(nanoid(10))",
      "  f String @default(ulid())",
      '  g String @default(dbgenerated("lower(hex(randomblob(8)))"))',
      "}",
    ].join("\n"),
  );
  for (const name of functions) {
    expectScope(tokens, name, "support.function.nautilus");
  }
});

test("date, time, network and narrow numeric scalars", () => {
  const types = ["SmallInt", "Float4", "DateTimeTz", "DateTime", "Date", "Time", "Interval", "Inet", "Cidr"];
  const tokens = tokenize(
    ["model Sample {", ...types.map((type, index) => `  f${index} ${type}?`), "}"].join("\n"),
  );
  for (const type of types) {
    expectScope(tokens, type, "support.type.primitive.nautilus");
  }
});

test("the type: argument of @@index is not a block keyword", () => {
  const tokens = tokenize('  @@index([embedding], type: Hnsw, opclass: vector_cosine_ops, map: "idx")');
  expectScope(tokens, "@@index", "entity.name.function.nautilus");
  expectScope(tokens, "type", "variable.parameter.nautilus");
  expectScope(tokens, "vector_cosine_ops", "constant.language.nautilus");
});

test("enum variants and enum defaults in any case", () => {
  const tokens = tokenize(
    [
      "enum Side {",
      "  Buy",
      '  sell @map("SELL")',
      "}",
      "model Order {",
      "  side Side @default(Buy)",
      "  open Boolean @default(true)",
      "}",
    ].join("\n"),
  );
  expectScope(tokens, "Buy", "variable.other.property.nautilus");
  expectScope(tokens, "sell", "variable.other.property.nautilus");
  expectScope(tokens, "Buy", "variable.other.property.nautilus", 1);
  expectScope(tokens, "true", "constant.language.boolean.nautilus");
});

test("@check expressions nest groups and read IN lists, operators and booleans", () => {
  const tokens = tokenize("  @@check((age >= 18 AND status IN [ACTIVE, Pending]) or not banned = TRUE)");
  expectScope(tokens, "@@check", "entity.name.function.nautilus");
  expectScope(tokens, "(", "punctuation.section.parens.begin.nautilus", 1);
  expectScope(tokens, "age", "variable.other.property.nautilus");
  expectScope(tokens, ">=", "keyword.operator.comparison.nautilus");
  expectScope(tokens, "18", "constant.numeric.nautilus");
  expectScope(tokens, "AND", "keyword.operator.expression.logical.nautilus");
  expectScope(tokens, "or", "keyword.operator.expression.logical.nautilus");
  expectScope(tokens, "IN", "keyword.operator.expression.in.nautilus");
  expectScope(tokens, "Pending", "variable.other.property.nautilus");
  expectScope(tokens, "TRUE", "constant.language.boolean.nautilus");
  const last = tokens.at(-1);
  assert.equal(last.text, ")");
  assert.ok(last.scopes.includes("punctuation.definition.parameters.end.nautilus"));
});

test("@computed reads function calls, concatenation and the storage kind", () => {
  const tokens = tokenize("  fullName String @computed(upper(first) || ' ' || last, Stored)");
  expectScope(tokens, "@computed", "entity.name.function.nautilus");
  expectScope(tokens, "upper", "support.function.nautilus");
  expectScope(tokens, "||", "keyword.operator.concatenation.nautilus");
  expectScope(tokens, "Stored", "constant.language.nautilus");
});

test("the key order of an @@index field", () => {
  const tokens = tokenize("  @@index([authorId, createdAt(sort: Desc, nulls: Last), id(sort: Asc)])");
  expectScope(tokens, "authorId", "variable.other.property.nautilus");
  expectScope(tokens, "createdAt", "variable.other.property.nautilus");
  expectScope(tokens, "sort", "variable.parameter.nautilus");
  expectScope(tokens, "Desc", "constant.language.nautilus");
  expectScope(tokens, "nulls", "variable.parameter.nautilus");
  expectScope(tokens, "Last", "constant.language.nautilus");
  expectScope(tokens, "id", "variable.other.property.nautilus");
  expectScope(tokens, "Asc", "constant.language.nautilus");
});

test("the arguments of @@rls", () => {
  const tokens = tokenize("  @@rls(false, force: true)");
  expectScope(tokens, "@@rls", "entity.name.function.nautilus");
  expectScope(tokens, "false", "constant.language.boolean.nautilus");
  expectScope(tokens, "force", "variable.parameter.nautilus");
  expectScope(tokens, "true", "constant.language.boolean.nautilus");
});

test("the arguments of @@policy", () => {
  const tokens = tokenize('  @@policy("owner", as: Restrictive, for: Select, to: [authenticated, "ops-team"], using: "user_id = 1")');
  expectScope(tokens, "@@policy", "entity.name.function.nautilus");
  expectScope(tokens, "owner", "string.quoted.double.nautilus");
  expectScope(tokens, "as", "variable.parameter.nautilus");
  expectScope(tokens, "Restrictive", "constant.language.nautilus");
  expectScope(tokens, "for", "variable.parameter.nautilus");
  expectScope(tokens, "Select", "constant.language.nautilus");
  expectScope(tokens, "to", "variable.parameter.nautilus");
  expectScope(tokens, "authenticated", "variable.other.property.nautilus");
  expectScope(tokens, "ops-team", "string.quoted.double.nautilus");
  expectScope(tokens, "using", "variable.parameter.nautilus");
  expectScope(tokens, "user_id = 1", "string.quoted.double.nautilus");
});

test("the arguments of @@grant", () => {
  const tokens = tokenize('  @@grant([Select, Update], to: [anon, "ops-team"], fields: [title, body])');
  expectScope(tokens, "@@grant", "entity.name.function.nautilus");
  expectScope(tokens, "Select", "constant.language.nautilus");
  expectScope(tokens, "Update", "constant.language.nautilus");
  expectScope(tokens, "to", "variable.parameter.nautilus");
  expectScope(tokens, "anon", "variable.other.property.nautilus");
  expectScope(tokens, "ops-team", "string.quoted.double.nautilus");
  expectScope(tokens, "fields", "variable.parameter.nautilus");
  expectScope(tokens, "title", "variable.other.property.nautilus");
  expectScope(tokens, "body", "variable.other.property.nautilus");
});

test("the arguments of @@trigger", () => {
  const tokens = tokenize(
    '  @@trigger("touch", before: [Insert, Update], of: [status], each: Statement, when: "OLD.status <> NEW.status", execute: touch_updated_at, args: ["a"], enabled: false)',
  );
  expectScope(tokens, "@@trigger", "entity.name.function.nautilus");
  expectScope(tokens, "touch", "string.quoted.double.nautilus");
  expectScope(tokens, "before", "variable.parameter.nautilus");
  expectScope(tokens, "Insert", "constant.language.nautilus");
  expectScope(tokens, "Update", "constant.language.nautilus");
  expectScope(tokens, "of", "variable.parameter.nautilus");
  expectScope(tokens, "status", "variable.other.property.nautilus");
  expectScope(tokens, "Statement", "constant.language.nautilus");
  expectScope(tokens, "OLD.status <> NEW.status", "string.quoted.double.nautilus");
  expectScope(tokens, "execute", "variable.parameter.nautilus");
  expectScope(tokens, "touch_updated_at", "entity.name.function.nautilus");
  expectScope(tokens, "false", "constant.language.boolean.nautilus");

  const external = tokenize('  @@trigger("t", after: [Delete], execute: "extensions.moddatetime")');
  expectScope(external, "after", "variable.parameter.nautilus");
  expectScope(external, "Delete", "constant.language.nautilus");
  expectScope(external, "extensions.moddatetime", "string.quoted.double.nautilus");
});

test("the where: predicate of a partial index ends at the next argument", () => {
  const tokens = tokenize('  @@index([email], where: deleted_at = NULL AND active, map: "live_email")');
  expectScope(tokens, "where", "variable.parameter.nautilus");
  expectScope(tokens, "AND", "keyword.operator.expression.logical.nautilus");
  expectScope(tokens, "map", "variable.parameter.nautilus");
});

test("single-quoted strings take a doubled quote and end at the end of the line", () => {
  const tokens = tokenize(["  @check(code <> 'it''s')", "  note String @default('open"].join("\n"));
  expectScope(tokens, "''", "constant.character.escape.nautilus");
  const unterminated = tokens.find((token) => token.line === 1 && token.text === "open");
  assert.ok(unterminated.scopes.includes("string.quoted.single.nautilus"));
});

test("the attributes of a routine", () => {
  const tokens = tokenize(
    [
      "#[language(plpgsql)]",
      "#[volatility(Stable)]",
      "#[security(Definer)]",
      "#[strict]",
      '#[search_path("")]',
      "#[schema(\"app\")]",
      '#[execute(to: [anon, "ops-team"])]',
      "#[client_name(search_limited)]",
    ].join("\n"),
  );
  expectScope(tokens, "#", "punctuation.definition.attribute.nautilus");
  expectScope(tokens, "language", "entity.name.function.nautilus");
  expectScope(tokens, "plpgsql", "constant.language.nautilus");
  expectScope(tokens, "Stable", "constant.language.nautilus");
  expectScope(tokens, "Definer", "constant.language.nautilus");
  expectScope(tokens, "strict", "entity.name.function.nautilus");
  expectScope(tokens, "search_path", "entity.name.function.nautilus");
  expectScope(tokens, "app", "string.quoted.double.nautilus");
  expectScope(tokens, "execute", "entity.name.function.nautilus");
  expectScope(tokens, "to", "variable.parameter.nautilus");
  expectScope(tokens, "anon", "variable.other.property.nautilus");
  expectScope(tokens, "ops-team", "string.quoted.double.nautilus");
  expectScope(tokens, "client_name", "entity.name.function.nautilus");
});

test("a routine signature, its SQL body, and what follows it", () => {
  const tokens = tokenize(
    [
      'function posts_by_mood(wanted Mood, max_rows Int = 10, label String = dbgenerated("\'x\'")) Post[] {',
      '  """',
      "  SELECT * FROM posts",
      '  """',
      "}",
      "procedure archive(",
      "  before DateTime,",
      "  keep Boolean = true",
      ") {",
      '  "DELETE FROM posts WHERE \\"at\\" < before"',
      "}",
      "function shout() Trigger {",
      '  "SELECT 1"',
      "}",
      "function latest() Account {",
      '  "SELECT 1"',
      "}",
      "model Account {",
      "  function String",
      "}",
    ].join("\n"),
  );
  expectScope(tokens, "function", "keyword.control.nautilus");
  expectScope(tokens, "posts_by_mood", "entity.name.function.nautilus");
  expectScope(tokens, "wanted", "variable.parameter.nautilus");
  expectScope(tokens, "Mood", "constant.language.nautilus");
  expectScope(tokens, "max_rows", "variable.parameter.nautilus");
  expectScope(tokens, "Int", "support.type.primitive.nautilus");
  expectScope(tokens, "10", "constant.numeric.nautilus");
  expectScope(tokens, "dbgenerated", "support.function.nautilus");
  expectScope(tokens, "Post", "constant.language.nautilus");
  expectScope(tokens, "[]", "storage.modifier.array.nautilus");
  const sql = tokens.filter((token) => token.line === 2);
  assert.ok(sql.length > 0 && sql.every((token) => token.scopes.includes("meta.embedded.block.sql")));
  expectScope(tokens, '"""', "punctuation.definition.string.end.nautilus", 1);
  expectScope(tokens, "procedure", "keyword.control.nautilus");
  expectScope(tokens, "before", "variable.parameter.nautilus");
  expectScope(tokens, "keep", "variable.parameter.nautilus");
  expectScope(tokens, "true", "constant.language.boolean.nautilus");
  const oneLine = tokens.find((token) => token.line === 9 && token.text.includes("DELETE"));
  assert.ok(oneLine.scopes.includes("meta.embedded.block.sql"), oneLine.scopes.join(", "));
  expectScope(tokens, "Trigger", "support.type.primitive.nautilus");
  expectScope(tokens, "Account", "constant.language.nautilus");
  expectScope(tokens, "model", "keyword.control.nautilus");
  expectScope(tokens, "Account", "entity.name.type.nautilus", 1);
  expectScope(tokens, "function", "variable.other.property.nautilus", 3);
});

test("a job, its attributes and its SQL command", () => {
  const tokens = tokenize(
    [
      '#[schedule("0 3 * * *")]',
      "#[active(false)]",
      "job nightly_cleanup {",
      '  """',
      "  DELETE FROM sessions",
      '  """',
      "}",
      'job "refresh-stats" {',
      '  "CALL refresh_stats()"',
      "}",
      "model Account {",
      "  job String",
      "}",
    ].join("\n"),
  );
  expectScope(tokens, "schedule", "entity.name.function.nautilus");
  expectScope(tokens, "0 3 * * *", "string.quoted.double.nautilus");
  expectScope(tokens, "active", "entity.name.function.nautilus");
  expectScope(tokens, "false", "constant.language.boolean.nautilus");
  expectScope(tokens, "job", "keyword.control.nautilus");
  expectScope(tokens, "nightly_cleanup", "entity.name.function.nautilus");
  const sql = tokens.filter((token) => token.line === 4);
  assert.ok(sql.length > 0 && sql.every((token) => token.scopes.includes("meta.embedded.block.sql")));
  expectScope(tokens, "job", "keyword.control.nautilus", 1);
  const name = tokens.find((token) => token.line === 7 && token.text.includes("refresh-stats"));
  assert.ok(name.scopes.includes("entity.name.function.nautilus"), name.scopes.join(", "));
  const command = tokens.find((token) => token.line === 8 && token.text.includes("CALL"));
  assert.ok(command.scopes.includes("meta.embedded.block.sql"), command.scopes.join(", "));
  expectScope(tokens, "job", "variable.other.property.nautilus", 2);
});

test("a \"\"\" string outside a routine", () => {
  const tokens = tokenize(
    ['  @@policy("own", using: """', "    user_id = auth.uid()", '  """)', "  @@rls"].join("\n"),
  );
  expectScope(tokens, "user_id = auth.uid()", "string.quoted.triple.nautilus");
  expectScope(tokens, "@@rls", "entity.name.function.nautilus");
});

test("the datasource keys of roles, functions, triggers and jobs", () => {
  const tokens = tokenize(
    [
      "datasource db {",
      "  roles = [anon]",
      "  manage_functions = true",
      "  manage_triggers = true",
      "  manage_jobs = true",
      "}",
    ].join("\n"),
  );
  expectScope(tokens, "roles", "support.type.property-name.nautilus");
  expectScope(tokens, "manage_functions", "support.type.property-name.nautilus");
  expectScope(tokens, "manage_triggers", "support.type.property-name.nautilus");
  expectScope(tokens, "manage_jobs", "support.type.property-name.nautilus");
});

test("comments", () => {
  const tokens = tokenize(["// line comment", "/* block", "comment */ model A {}"].join("\n"));
  expectScope(tokens, "// line comment", "comment.line.double-slash.nautilus");
  expectScope(tokens, "comment", "comment.block.nautilus");
  expectScope(tokens, "model", "keyword.control.nautilus");
});
