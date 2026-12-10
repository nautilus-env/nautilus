//! Renaming a declared name everywhere the schema mentions it, without
//! renaming anything in the database.
//!
//! A model's table, a field's column, a composite type's PostgreSQL type and an
//! enum variant's stored label all default to the logical name, so renaming the
//! name alone would make the next migration drop and recreate them. The rename
//! therefore writes the old name into `@@map` or `@map` when the declaration
//! has none. Enums have no `@@map`: on PostgreSQL their type follows the new
//! name.
//!
//! A rename is refused when the text does not parse, since names inside the
//! part that failed would be missed, and when the renamed schema has more
//! errors than the original or moves the join table of an implicit
//! many-to-many relation.

use std::collections::BTreeSet;
use std::fmt;

use super::references::{Symbol, occurrence_at, occurrences};
use super::{AnalysisResult, analyze};
use crate::Lexer;
use crate::ast::{FieldAttribute, FieldDecl, FieldType, ModelAttribute, Schema};
use crate::diagnostic::{Diagnostic, Severity};
use crate::ir::{ResolvedFieldType, SchemaIr};
use crate::span::Span;
use crate::token::{Token, TokenKind};

/// Replace `span` with `new_text`; an empty span inserts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameEdit {
    /// The text to replace.
    pub span: Span,
    /// What replaces it.
    pub new_text: String,
}

/// Why a rename was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameError {
    message: String,
    span: Option<Span>,
    first_definition: Option<Span>,
}

impl RenameError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            span: None,
            first_definition: None,
        }
    }

    /// The explanation to show to the user.
    pub fn message(&self) -> &str {
        &self.message
    }

    /// Explain the refusal using locations in the original, unedited schema.
    pub fn format_with_locations(&self, locate: impl Fn(Span) -> Option<String>) -> String {
        let mut message = self.message.clone();
        if let Some(first) = self.first_definition.and_then(&locate) {
            message.push_str(&format!(" (first defined at {first})"));
        }
        if let Some(location) = self.span.and_then(locate) {
            message.push_str(&format!(" at {location}"));
        }
        message
    }
}

impl fmt::Display for RenameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for RenameError {}

/// The span of the name a rename at `offset` would change, or `None` when the
/// offset is not on a declared name.
///
/// Fails when the source has syntax errors, so the editor can say so before
/// asking for the new name.
pub fn prepare_rename_with_analysis(
    source: &str,
    result: &AnalysisResult,
    offset: usize,
) -> Result<Option<Span>, RenameError> {
    let Some(ast) = result.ast.as_ref() else {
        return Ok(None);
    };
    let occurrences = occurrences(ast, &result.tokens);
    let Some(target) = occurrence_at(&occurrences, offset) else {
        return Ok(None);
    };
    check_syntax(source)?;
    Ok(Some(target.span))
}

/// The edits that rename the symbol at `offset` to `new_name`.
pub fn rename(source: &str, offset: usize, new_name: &str) -> Result<Vec<RenameEdit>, RenameError> {
    rename_with_analysis(source, &analyze(source), offset, new_name)
}

/// The edits that rename the symbol at `offset` to `new_name`, using the
/// [`AnalysisResult`] of `source`.
///
/// The edits are sorted by position and do not overlap.
pub fn rename_with_analysis(
    source: &str,
    result: &AnalysisResult,
    offset: usize,
    new_name: &str,
) -> Result<Vec<RenameEdit>, RenameError> {
    let nothing_here =
        || RenameError::new("There is no model, enum, type, field, variant or function here");
    let ast = result.ast.as_ref().ok_or_else(nothing_here)?;
    let occurrences = occurrences(ast, &result.tokens);
    let symbol = occurrence_at(&occurrences, offset)
        .ok_or_else(nothing_here)?
        .symbol
        .clone();
    check_syntax(source)?;
    check_name(&symbol, new_name)?;
    if new_name == symbol.name() {
        return Ok(Vec::new());
    }

    let mut edits: Vec<RenameEdit> = occurrences
        .iter()
        .filter(|o| o.symbol == symbol)
        .map(|o| RenameEdit {
            span: o.span,
            new_text: new_name.to_string(),
        })
        .collect();
    if let Some(insert) = keep_database_name(ast, &result.tokens, source, &symbol) {
        match edits.iter_mut().find(|e| e.span.end == insert.span.start) {
            Some(edit) => edit.new_text.push_str(&insert.new_text),
            None => edits.push(insert),
        }
    }
    edits.sort_by_key(|e| e.span.start);

    check_outcome(source, &edits, &symbol, new_name)?;
    Ok(edits)
}

fn check_syntax(source: &str) -> Result<(), RenameError> {
    crate::parse_schema_source(source)
        .map(|_| ())
        .map_err(|error| RenameError {
            message: format!("Fix the syntax errors before renaming: {error}"),
            span: error.span(),
            first_definition: None,
        })
}

fn check_name(symbol: &Symbol, name: &str) -> Result<(), RenameError> {
    let mut lexer = Lexer::new(name);
    let first = lexer.next_token().ok();
    let rest = lexer.next_token().ok();
    let whole = first
        .as_ref()
        .is_some_and(|token| token.span == Span::new(0, name.len()));
    let alone = matches!(rest.map(|token| token.kind), Some(TokenKind::Eof));
    let usable = match first.map(|token| token.kind) {
        Some(TokenKind::Ident(_)) => true,
        Some(TokenKind::Type | TokenKind::Import) => matches!(symbol, Symbol::Field { .. }),
        _ => false,
    };
    if !(whole && alone && usable) {
        return Err(RenameError::new(format!("'{name}' is not a valid name")));
    }

    let names_a_type = matches!(
        symbol,
        Symbol::Model(_) | Symbol::Enum(_) | Symbol::CompositeType(_)
    );
    if names_a_type && FieldType::is_builtin_scalar_name(name) {
        return Err(RenameError::new(format!("'{name}' is a built-in type")));
    }
    Ok(())
}

/// The `@@map` or `@map` that keeps the database name of `symbol` when it
/// has none yet.
fn keep_database_name(
    ast: &Schema,
    tokens: &[Token],
    source: &str,
    symbol: &Symbol,
) -> Option<RenameEdit> {
    match symbol {
        Symbol::Model(name) => {
            let model = ast.models().find(|m| &m.name.value == name)?;
            let mapped = model
                .attributes
                .iter()
                .any(|attr| matches!(attr, ModelAttribute::Map(_)));
            (!mapped).then(|| {
                block_attribute(
                    source,
                    model.span,
                    model.fields.first().map(|field| field.name.span.start),
                    &map_attribute("@@", name),
                )
            })
        }
        Symbol::CompositeType(name) => {
            let type_decl = ast.types().find(|t| &t.name.value == name)?;
            type_decl.mapped_name().is_none().then(|| {
                let db_name = type_decl.db_type_name();
                block_attribute(
                    source,
                    type_decl.span,
                    type_decl.fields.first().map(|field| field.name.span.start),
                    &map_attribute("@@", &db_name),
                )
            })
        }
        Symbol::Enum(name) => {
            if ast.datasource().and_then(|ds| ds.provider()) != Some("postgresql") {
                return None;
            }
            let decl = ast.enums().find(|item| &item.name.value == name)?;
            decl.mapped_name.is_none().then(|| {
                block_attribute(
                    source,
                    decl.span,
                    decl.variants.first().map(|variant| variant.name.span.start),
                    &map_attribute("@@", &decl.db_type_name()),
                )
            })
        }
        Symbol::Field { owner, name } => {
            let (fields, block, in_model) = ast
                .models()
                .find(|m| &m.name.value == owner)
                .map(|m| (&m.fields, m.span, true))
                .or_else(|| {
                    ast.types()
                        .find(|t| &t.name.value == owner)
                        .map(|t| (&t.fields, t.span, false))
                })?;
            let index = fields.iter().position(|f| &f.name.value == name)?;
            let field = &fields[index];
            let mapped = field
                .attributes
                .iter()
                .any(|attr| matches!(attr, FieldAttribute::Map(_)));
            let relation = matches!(&field.field_type, FieldType::UserType(target)
                if ast.models().any(|m| &m.name.value == target));
            if mapped || (in_model && relation) {
                return None;
            }
            let limit = fields
                .get(index + 1)
                .map_or(block.end - 1, |next| next.name.span.start);
            let end = field_end(tokens, field, limit);
            Some(RenameEdit {
                span: Span::new(end, end),
                new_text: format!(" {}", map_attribute("@", name)),
            })
        }
        Symbol::EnumVariant { owner, name } => {
            let variant = ast
                .enums()
                .find(|e| &e.name.value == owner)?
                .variants
                .iter()
                .find(|v| &v.name.value == name)?;
            variant.mapped_name.is_none().then(|| {
                let end = variant.name.span.end;
                RenameEdit {
                    span: Span::new(end, end),
                    new_text: format!(" {}", map_attribute("@", name)),
                }
            })
        }
        Symbol::Function(_) => None,
    }
}

fn map_attribute(prefix: &str, name: &str) -> String {
    format!("{prefix}map(\"{name}\")")
}

/// Where the last token of `field` ends: its attributes run to the end of the
/// line, or to the next field or block attribute of a block written on one
/// line, but not through the newlines inside their own brackets.
fn field_end(tokens: &[Token], field: &FieldDecl, limit: usize) -> usize {
    let name = tokens.partition_point(|t| t.span.start < field.name.span.start);
    let mut end = field.name.span.end;
    let mut depth = 0usize;
    for token in tokens.iter().skip(name + 1) {
        let ends_field = matches!(
            token.kind,
            TokenKind::Newline | TokenKind::RBrace | TokenKind::AtAt | TokenKind::Eof
        );
        if token.span.start >= limit || (depth == 0 && ends_field) {
            break;
        }
        match token.kind {
            TokenKind::LParen | TokenKind::LBracket => depth += 1,
            TokenKind::RParen | TokenKind::RBracket => depth = depth.saturating_sub(1),
            _ => {}
        }
        end = token.span.end;
    }
    end
}

/// Insert `attribute` as the last line of the block spanning `block`, indented
/// like its first field, or before the `}` of a block written on one line.
fn block_attribute(
    source: &str,
    block: Span,
    first_member: Option<usize>,
    attribute: &str,
) -> RenameEdit {
    let close = block.end - 1;
    let line_start = source[..close].rfind('\n').map_or(0, |i| i + 1);
    if !source[line_start..close].trim().is_empty() {
        let separator = if source[..close].ends_with(char::is_whitespace) {
            ""
        } else {
            " "
        };
        return RenameEdit {
            span: Span::new(close, close),
            new_text: format!("{separator}{attribute} "),
        };
    }

    let indent = first_member
        .map(|start| {
            let line = source[..start].rfind('\n').map_or(0, |i| i + 1);
            &source[line..start]
        })
        .filter(|indent| indent.trim().is_empty())
        .unwrap_or("  ");
    let line_break = if source[..line_start].ends_with("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    RenameEdit {
        span: Span::new(line_start, line_start),
        new_text: format!("{indent}{attribute}{line_break}"),
    }
}

/// Refuse a rename whose schema has more errors than the original, or whose
/// implicit many-to-many relations would read another join table.
fn check_outcome(
    source: &str,
    edits: &[RenameEdit],
    symbol: &Symbol,
    new_name: &str,
) -> Result<(), RenameError> {
    let mut renamed = source.to_string();
    for edit in edits.iter().rev() {
        renamed.replace_range(edit.span.start..edit.span.end, &edit.new_text);
    }
    let before = analyze(source);
    let after = analyze(&renamed);
    let old_name = symbol.name();

    let errors = |diagnostics: Vec<Diagnostic>| {
        diagnostics
            .into_iter()
            .filter(|d| d.severity == Severity::Error)
            .collect::<Vec<_>>()
    };
    let (old_errors, new_errors) = (errors(before.diagnostics), errors(after.diagnostics));
    if new_errors.len() > old_errors.len() {
        let diagnostic = new_errors
            .iter()
            .find(|d| !old_errors.iter().any(|old| old.message == d.message))
            .unwrap_or(&new_errors[0]);
        let original_location = |offset| {
            let offset = original_offset(edits, offset);
            Span::new(offset, offset)
        };
        return Err(RenameError {
            message: format!(
                "Renaming '{old_name}' to '{new_name}' would make the schema invalid: {}",
                diagnostic.message
            ),
            span: Some(original_location(diagnostic.span.start)),
            first_definition: diagnostic
                .first_definition
                .map(|span| original_location(span.start)),
        });
    }

    let (Some(old_ir), Some(new_ir)) = (&before.ir, &after.ir) else {
        return Ok(());
    };
    let (old_joins, new_joins) = (join_tables(old_ir), join_tables(new_ir));
    let Some((table, _, _)) = old_joins.difference(&new_joins).next() else {
        return Ok(());
    };
    if new_joins.iter().any(|(new_table, _, _)| new_table == table) {
        return Err(RenameError::new(format!(
            "Renaming '{old_name}' to '{new_name}' would swap the columns of the join table \
             '{table}': each side of an implicit many-to-many relation keeps its keys in the \
             column its name sorts to"
        )));
    }
    Err(RenameError::new(format!(
        "Renaming '{old_name}' to '{new_name}' would move an implicit many-to-many relation \
         away from its join table '{table}'. Name the relation on both sides with \
         @relation(\"{}\") first to keep the table",
        table.trim_start_matches('_')
    )))
}

/// Map an offset through sorted edits in reverse. A position in replacement
/// text points to the start of the original edit.
fn original_offset(edits: &[RenameEdit], offset: usize) -> usize {
    let (mut old_end, mut new_end) = (0, 0);
    for edit in edits {
        let new_start = new_end + (edit.span.start - old_end);
        if offset < new_start {
            break;
        }
        new_end = new_start + edit.new_text.len();
        if offset < new_end {
            return edit.span.start;
        }
        old_end = edit.span.end;
    }
    old_end + (offset - new_end)
}

/// Every join table of an implicit many-to-many relation, with the column that
/// holds the keys of each table.
fn join_tables(ir: &SchemaIr) -> BTreeSet<(String, String, String)> {
    ir.models
        .values()
        .filter(|model| !model.is_join_table)
        .flat_map(|model| {
            model
                .fields
                .iter()
                .filter_map(move |field| match &field.field_type {
                    ResolvedFieldType::Relation(relation) => relation.join.as_ref().map(|join| {
                        (
                            join.table.clone(),
                            join.self_column.clone(),
                            model.db_name.clone(),
                        )
                    }),
                    _ => None,
                })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn renamed(source: &str, at: &str, new_name: &str) -> String {
        let offset = source.find(at).expect("rename target");
        let edits = rename(source, offset, new_name).expect("rename");
        let mut text = source.to_string();
        for edit in edits.iter().rev() {
            text.replace_range(edit.span.start..edit.span.end, &edit.new_text);
        }
        text
    }

    fn refused(source: &str, at: &str, new_name: &str) -> String {
        let offset = source.find(at).expect("rename target");
        rename(source, offset, new_name)
            .expect_err("rename refused")
            .to_string()
    }

    const BLOG: &str = "datasource db {\n  provider = \"postgresql\"\n  url      = env(\"DATABASE_URL\")\n}\n\nenum Status {\n  DRAFT\n  LIVE @map(\"live\")\n}\n\nmodel User {\n  id    Int    @id\n  email String @unique\n  posts Post[]\n}\n\nmodel Post {\n  id       Int    @id\n  status   Status @default(DRAFT)\n  authorId Int\n  author   User   @relation(fields: [authorId], references: [id])\n  @@index([authorId])\n}\n";

    #[test]
    fn renaming_a_model_keeps_its_table() {
        let text = renamed(BLOG, "User {", "Account");
        assert!(text.contains("model Account {"), "{text}");
        assert!(text.contains("author   Account   @relation"), "{text}");
        assert!(
            text.contains("  posts Post[]\n  @@map(\"User\")\n}"),
            "the old name becomes the table name: {text}"
        );
        assert!(analyze(&text).diagnostics.is_empty(), "{text}");
    }

    #[test]
    fn renaming_a_column_keeps_it_and_follows_every_mention() {
        let text = renamed(BLOG, "authorId Int", "writerId");
        assert!(text.contains("writerId Int @map(\"authorId\")"), "{text}");
        assert!(text.contains("fields: [writerId]"), "{text}");
        assert!(text.contains("@@index([writerId])"), "{text}");
        assert!(analyze(&text).diagnostics.is_empty(), "{text}");

        let text = renamed(BLOG, "email String", "mail");
        assert!(
            text.contains("mail String @unique @map(\"email\")"),
            "the map goes after the attributes already there: {text}"
        );
    }

    #[test]
    fn a_relation_field_has_no_column_to_keep() {
        let text = renamed(BLOG, "posts Post[]", "articles");
        assert!(text.contains("articles Post[]\n"), "{text}");
        assert!(!text.contains("@map(\"posts\")"), "{text}");
    }

    #[test]
    fn renaming_a_variant_keeps_its_label_and_its_defaults() {
        let text = renamed(BLOG, "DRAFT\n", "PENDING");
        assert!(text.contains("PENDING @map(\"DRAFT\")"), "{text}");
        assert!(text.contains("@default(PENDING)"), "{text}");
        assert!(analyze(&text).diagnostics.is_empty(), "{text}");

        let text = renamed(BLOG, "LIVE", "PUBLISHED");
        assert!(
            text.contains("PUBLISHED @map(\"live\")"),
            "a variant already mapped keeps its map: {text}"
        );
    }

    #[test]
    fn renaming_a_composite_type_keeps_its_postgres_name() {
        let source = "type Address {\n  city String\n}\n\nmodel User {\n  id   Int     @id\n  home Address\n}\n";
        let text = renamed(source, "Address {", "Location");
        assert!(text.contains("type Location {"), "{text}");
        assert!(text.contains("home Location"), "{text}");
        assert!(text.contains("@@map(\"address\")"), "{text}");
    }

    #[test]
    fn a_block_on_one_line_takes_the_map_before_its_brace() {
        let source = "model User { id Int @id }\n";
        let text = renamed(source, "User", "Account");
        assert_eq!(text, "model Account { id Int @id @@map(\"User\") }\n");
        assert!(analyze(&text).diagnostics.is_empty(), "{text}");
    }

    #[test]
    fn crlf_files_keep_their_line_breaks() {
        let source = "model User {\r\n  id Int @id\r\n}\r\n";
        let text = renamed(source, "User", "Account");
        assert_eq!(
            text,
            "model Account {\r\n  id Int @id\r\n  @@map(\"User\")\r\n}\r\n"
        );
    }

    #[test]
    fn a_name_that_breaks_the_schema_is_refused() {
        assert!(refused(BLOG, "User {", "Post").contains("invalid"));
        assert!(refused(BLOG, "authorId Int", "id").contains("invalid"));
        assert!(refused(BLOG, "User {", "two words").contains("not a valid name"));
        assert!(refused(BLOG, "User {", "model").contains("not a valid name"));
        assert!(refused(BLOG, "User {", "String").contains("built-in type"));
    }

    #[test]
    fn a_schema_that_does_not_parse_is_not_renamed() {
        let source = "model User {\n  id Int @id\n}\n\nmodel Broken {\n  id Int @@\n}\n";
        assert!(refused(source, "User", "Account").contains("syntax errors"));
        let result = analyze(source);
        assert!(
            prepare_rename_with_analysis(source, &result, source.find("User").unwrap()).is_err()
        );
    }

    #[test]
    fn renaming_a_side_of_an_implicit_many_to_many_keeps_its_join_table() {
        let source = "datasource db {\n  provider = \"postgresql\"\n  url      = env(\"DATABASE_URL\")\n}\n\nmodel Post {\n  id   Int   @id\n  tags Tag[]\n}\n\nmodel Tag {\n  id    Int    @id\n  posts Post[]\n}\n";
        assert!(analyze(source).diagnostics.is_empty());

        let message = refused(source, "Post {", "Article");
        assert!(message.contains("'_PostToTag'"), "{message}");
        assert!(message.contains("@relation(\"PostToTag\")"), "{message}");

        let named = source
            .replace("tags Tag[]", "tags Tag[] @relation(\"PostToTag\")")
            .replace("posts Post[]", "posts Post[] @relation(\"PostToTag\")");
        assert!(analyze(&named).diagnostics.is_empty());
        let text = renamed(&named, "Post {", "Article");
        assert!(text.contains("model Article {"), "{text}");

        let message = refused(&named, "Post {", "Zebra");
        assert!(message.contains("swap the columns"), "{message}");
    }

    #[test]
    fn prepare_rename_returns_the_name_under_the_cursor() {
        let result = analyze(BLOG);
        let offset = BLOG.find("references: [id]").unwrap() + "references: [".len() + 1;
        let span = prepare_rename_with_analysis(BLOG, &result, offset)
            .expect("parses")
            .expect("a field");
        assert_eq!(span.slice(BLOG), "id");
        let keyword = BLOG.find("model").unwrap();
        assert_eq!(
            prepare_rename_with_analysis(BLOG, &result, keyword),
            Ok(None)
        );
    }
}
