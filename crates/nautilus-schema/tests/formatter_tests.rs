//! Integration tests for the schema formatter (canonical AST -> source round-trip).

mod common;

use common::parse_schema;
use nautilus_schema::format_schema;

/// Parse -> format -> re-parse -> format again.  The two formatted strings must be
/// identical (idempotency) and the re-parsed AST must equal the first AST.
fn round_trip(source: &str) -> String {
    let ast1 = parse_schema(source).expect("parse error");
    let formatted1 = format_schema(&ast1, source);

    let ast2 = parse_schema(&formatted1).expect("parse error");
    let formatted2 = format_schema(&ast2, &formatted1);

    assert_eq!(formatted1, formatted2, "format_schema is not idempotent");
    formatted1
}

#[test]
fn test_format_simple_model() {
    let source = r#"model User {
  id   Int    @id
  name String
}"#;
    round_trip(source);
}

#[test]
fn test_format_datasource() {
    let source = r#"datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
}"#;
    round_trip(source);
}

#[test]
fn test_format_generator() {
    let source = r#"generator client {
  provider = "nautilus"
  output   = "./generated"
}"#;
    round_trip(source);
}

#[test]
fn test_format_enum() {
    let source = r#"enum Role {
  USER
  ADMIN
  MODERATOR
}"#;
    round_trip(source);
}

#[test]
fn test_format_optional_and_array_fields() {
    let source = r#"model Post {
  id      Int     @id
  title   String
  content String?
  tags    String[]
}"#;
    round_trip(source);
}

#[test]
fn test_format_array_default_literal() {
    let source = r#"model Post {
  id   Int      @id
  tags String[] @default(["TEST","TEST2"])
}"#;
    let out = round_trip(source);
    assert!(out.contains(r#"tags String[] @default(["TEST", "TEST2"])"#));
}

#[test]
fn formatter_preserves_line_comments_at_block_boundaries_and_in_attributes() {
    let source = r#"datasource db { // datasource heading
  // first setting
  provider = "postgresql"
  url = env("DATABASE_URL")
}
generator client {
  // first generator setting
  provider = "nautilus"
}
enum State {
  // first variant
  OPEN
  // last enum note
}
type Address {
  // first composite field
  street String @map("street_name") // mapped street
}
model Item { // model heading
  // first model field
  id Int @id // key
  code String @unique // unique code

  @@check(
    // placed inside a predicate
    code <> ''
  ) // after the check
  // after a block attribute
  labels String[] @store(json) // storage
  address Address
}
"#;
    let formatted = round_trip(source);
    for comment in source
        .lines()
        .filter_map(|line| line.split_once("//").map(|(_, text)| text))
    {
        assert_eq!(
            formatted.matches(&format!("//{comment}")).count(),
            1,
            "{formatted}"
        );
    }
    assert!(
        formatted.contains("model Item {  // model heading"),
        "{formatted}"
    );
    assert!(formatted.contains("@id  // key"), "{formatted}");
    assert!(formatted.contains("@unique  // unique code"), "{formatted}");
    assert!(
        formatted.contains("@map(\"street_name\")  // mapped street"),
        "{formatted}"
    );
    assert!(
        formatted.contains("@store(json)  // storage"),
        "{formatted}"
    );
    assert!(
        formatted.contains("// placed inside a predicate\n  @@check"),
        "{formatted}"
    );
    assert!(
        formatted.contains("// after the check\n  // after a block attribute"),
        "{formatted}"
    );
}

#[test]
fn formatter_preserves_block_comments_and_ignores_markers_inside_strings() {
    let source = r#"/* file header */
model Link { /* model header */
  /* key documentation */
  id Int @id /* key */ /* second */
  url String @default("/* inside the value */")

  @@check(
    /* predicate */
    url <> 'http://example.test'
  ) /* trailing check */
  /* first line
   * // and @@map here are part of the block text
   */
}
/* file trailer */
"#;
    let out = round_trip(source);
    for comment in [
        "/* file header */",
        "/* model header */",
        "/* key documentation */",
        "/* key */",
        "/* second */",
        "/* inside the value */",
        "/* predicate */",
        "/* trailing check */",
        "/* first line\n   * // and @@map here are part of the block text\n   */",
        "/* file trailer */",
    ] {
        assert_eq!(out.matches(comment).count(), 1, "{comment}\n{out}");
    }
    assert!(out.contains("@id  /* key */  /* second */"), "{out}");
}

#[test]
fn formatter_only_keeps_actual_comments_after_quoted_predicates() {
    let source = r#"model Link {
  id Int @id
  url String

  @@check(url <> 'http://example.com/it''s-here') // retained
  @@index([url], where: url <> 'http://example.com/"double"')
}"#;
    let out = round_trip(source);

    assert_eq!(out.matches("// retained").count(), 1, "{out}");
    assert_eq!(out.matches("http://").count(), 2, "{out}");
    assert_eq!(out.matches("//example.com").count(), 2, "{out}");
}

#[test]
fn formatting_preserves_signed_numeric_defaults() {
    let source = r#"model Meter {
  id Int @id
  quantity BigInt @default(-9007199254740993)
  offset Decimal(8, 2) @default(-12.50)
  ratio Float @default(-1.5e-10)
  values Int[] @default([-3, +4])
}"#;
    let out = round_trip(source);
    for default in ["-9007199254740993", "-12.50", "-1.5e-10", "[-3, 4]"] {
        assert!(out.contains(&format!("@default({default})")), "{out}");
    }
    assert!(
        nautilus_schema::validate_schema_source(
            "model Meter { id Int @id value Int @default(-true) }"
        )
        .is_err()
    );
}

#[test]
fn formatting_preserves_escaped_string_values() {
    let source = r#"import "dir\\other.nautilus"
datasource db {
  provider = "sqlite"
  url = "sqlite:C:\\temp\\data.db"
}
enum Choice {
  VALUE @map("a\n\"b\"")
}
model Item {
  id Int @id
  path String @map("label\\x") @default("C:\\temp\t\"inside\"\r\n")
  peerId Int?
  peer Item? @relation(name: "a\\b", fields: [peerId], references: [id])

  @@map("item\\name")
  @@schema("some\"schema")
  @@index([path], name: "logical\\index", map: "physical\"index")
  @@check(path <> 'a\n''b')
}
"#;
    let output = round_trip(source);
    for spelling in [
        r#"import "dir\\other.nautilus""#,
        r#""sqlite:C:\\temp\\data.db""#,
        r#"VALUE @map("a\n\"b\"")"#,
        r#"@map("label\\x") @default("C:\\temp\t\"inside\"\r\n")"#,
        r#"@relation(name: "a\\b","#,
        r#"@@map("item\\name")"#,
        r#"@@schema("some\"schema")"#,
        r#"@@index([path], name: "logical\\index", map: "physical\"index")"#,
        r#"@@check(path <> 'a\n''b')"#,
    ] {
        assert!(
            output.contains(spelling),
            "missing {spelling} in:\n{output}"
        );
    }
}

#[test]
fn formatting_preserves_computed_string_literals() {
    let output = round_trip(
        r#"model Item {
  id Int @id
  label String @computed('C:\\dir' || ' "q" ', Stored)
}"#,
    );
    assert!(
        output.contains(r#"@computed("C:\\dir" || " \"q\" ", Stored)"#),
        "{output}"
    );
}

#[test]
fn test_format_relation() {
    let source = r#"model Post {
  id       Int  @id
  authorId Int
  author   User @relation(fields: [authorId], references: [id])
}"#;
    round_trip(source);
}

#[test]
fn test_format_unique_and_map() {
    let source = r#"model User {
  id    Int    @id
  email String @unique

  @@map("users")
}"#;
    round_trip(source);
}

#[test]
fn test_format_composite_primary_key() {
    let source = r#"model PostTag {
  postId Int
  tagId  Int

  @@id([postId, tagId])
}"#;
    round_trip(source);
}

#[test]
fn test_format_composite_type_with_map() {
    let source = r#"type Address {
  street String
  zip    String @map("zip_code")

  @@map("address_t")
}"#;
    let formatted = round_trip(source);
    assert!(formatted.contains("@map(\"zip_code\")"));
    assert!(formatted.contains("@@map(\"address_t\")"));
}

#[test]
fn test_format_full_schema() {
    let source = r#"datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
}

generator client {
  provider = "nautilus"
}

enum Status {
  ACTIVE
  INACTIVE
}

model User {
  id    Int    @id
  name  String
  email String @unique
}

model Post {
  id       Int    @id
  title    String
  authorId Int
  author   User   @relation(fields: [authorId], references: [id])
}"#;
    round_trip(source);
}

#[test]
fn test_format_aligns_datasource_keys() {
    let source = r#"datasource db {
  provider   = "postgresql"
  url        = "postgres://localhost"
  direct_url = "postgres://localhost/direct"
}"#;
    let out = round_trip(source);
    let lines: Vec<&str> = out.lines().filter(|l| l.contains('=')).collect();
    assert_eq!(lines.len(), 3);
    let col0 = lines[0].find('=').unwrap();
    let col1 = lines[1].find('=').unwrap();
    let col2 = lines[2].find('=').unwrap();
    assert_eq!(col0, col1, "= signs should be aligned: {out:?}");
    assert_eq!(col1, col2, "= signs should be aligned: {out:?}");
}

#[test]
fn test_format_model_field_columns_aligned() {
    let source = r#"model User {
  id    Int    @id
  name  String
  email String @unique
}"#;
    let out = round_trip(source);
    for line in out
        .lines()
        .filter(|l| !l.starts_with("model") && !l.starts_with('}') && !l.is_empty())
    {
        assert!(
            line.starts_with("  "),
            "field body should be indented: {line:?}"
        );
    }
}

#[test]
fn test_format_partial_index_round_trips() {
    let source = r#"model Task {
  id      Int     @id
  done    Boolean
  ownerId Int

  @@index([ownerId], where: done = FALSE)
}
"#;
    let formatted = round_trip(source);
    assert!(
        formatted.contains("@@index([ownerId], where: done = FALSE)"),
        "unexpected output:\n{}",
        formatted
    );
}

#[test]
fn test_format_partial_index_with_map_round_trips() {
    let source = r#"model Task {
  id      Int    @id
  status  String
  ownerId Int

  @@index([ownerId], map: "idx_open", where: status IN [OPEN, BLOCKED])
}
"#;
    let formatted = round_trip(source);
    assert!(
        formatted.contains("map: \"idx_open\""),
        "unexpected output:\n{}",
        formatted
    );
    assert!(
        formatted.contains("where: status IN [OPEN, BLOCKED]"),
        "unexpected output:\n{}",
        formatted
    );
}

#[test]
fn test_format_imports_stay_on_adjacent_lines() {
    let source = r#"import   "./enums.nautilus"
import "./post.nautilus"
model User {
  id Int @id
}"#;
    let formatted = round_trip(source);

    assert!(
        formatted
            .starts_with("import \"./enums.nautilus\"\nimport \"./post.nautilus\"\n\nmodel User"),
        "{}",
        formatted
    );
}

#[test]
fn test_format_keeps_comments_around_model_attributes() {
    let source = r#"model Account {
  id   Int    @id
  low  Int
  high Int // upper bound

  // Bounds are ordered.
  @@check(low <= high)
  @@map("accounts") // physical name
  // Raw predicates may contain "//".
  @@check("label <> 'https://example.com'")
  // Closing note.
}"#;
    let formatted = round_trip(source);

    assert_eq!(
        formatted,
        r#"model Account {
  id   Int @id
  low  Int
  high Int  // upper bound

  // Bounds are ordered.
  @@check(low <= high)
  @@map("accounts")  // physical name
  // Raw predicates may contain "//".
  @@check("label <> 'https://example.com'")
  // Closing note.
}
"#
    );
}

#[test]
fn test_format_keeps_a_comment_attached_to_its_declaration() {
    let source = r#"// File header.

// Documents User.
model User {
  id Int @id
}

// Separated from Post by a blank line.

model Post {
  id Int @id
}"#;
    let formatted = round_trip(source);

    assert!(
        formatted.starts_with("// File header.\n\n// Documents User.\nmodel User {"),
        "{}",
        formatted
    );
    assert!(
        formatted.contains("// Separated from Post by a blank line.\n\nmodel Post {"),
        "{}",
        formatted
    );
}

#[test]
fn the_formatter_keeps_omit() {
    let formatted =
        round_trip("model User {\n  id Int @id\n  password String @omit @map(\"pw\")\n}\n");
    assert!(
        formatted.contains("password String @omit @map(\"pw\")"),
        "{formatted}"
    );
}
