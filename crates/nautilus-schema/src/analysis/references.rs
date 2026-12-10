//! Every place a schema declares or mentions a name.
//!
//! References, rename and definition all start from the same question — which
//! declaration does the name under the cursor stand for — and answer it from
//! one index of occurrences. A name counts only once it resolves: a field type
//! naming nothing, or `fields: [missing]`, is a diagnostic, not a reference.

use std::collections::{HashMap, HashSet};

use super::{AnalysisResult, analyze};
use crate::ast::{
    Declaration, EnumDecl, Expr, FieldAttribute, FieldDecl, FieldType, Ident, ModelAttribute,
    Schema, SignatureType, TriggerFunctionRef,
};
use crate::span::Span;
use crate::token::{Token, TokenKind};

/// A name a schema declares.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Symbol {
    /// A `model` or `view`.
    Model(String),
    /// An `enum`.
    Enum(String),
    /// A composite `type`.
    CompositeType(String),
    /// A field of the model, view or composite type named `owner`.
    Field {
        /// The declaration the field belongs to.
        owner: String,
        /// The field name.
        name: String,
    },
    /// A variant of the enum named `owner`.
    EnumVariant {
        /// The enum the variant belongs to.
        owner: String,
        /// The variant name.
        name: String,
    },
    /// A `function` or `procedure` name, with every overload of it.
    Function(String),
}

impl Symbol {
    /// The name as written in the schema.
    pub fn name(&self) -> &str {
        match self {
            Symbol::Model(name)
            | Symbol::Enum(name)
            | Symbol::CompositeType(name)
            | Symbol::Function(name) => name,
            Symbol::Field { name, .. } | Symbol::EnumVariant { name, .. } => name,
        }
    }
}

/// Where a symbol is declared and where it is mentioned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct References {
    /// The symbol the lookup resolved to.
    pub symbol: Symbol,
    /// Span of the name in the declaration.
    pub declaration: Span,
    /// Span of every other mention, in source order.
    pub references: Vec<Span>,
}

/// One appearance of a symbol's name in the source.
#[derive(Debug, Clone)]
pub(crate) struct Occurrence {
    pub(crate) span: Span,
    pub(crate) symbol: Symbol,
    pub(crate) is_declaration: bool,
}

/// The declaration and the mentions of the symbol at `offset`.
pub fn references(source: &str, offset: usize) -> Option<References> {
    references_with_analysis(&analyze(source), offset)
}

/// The declaration and the mentions of the symbol at `offset`, using a
/// previously computed [`AnalysisResult`].
///
/// `offset` may sit anywhere on the name, or just past its last character.
pub fn references_with_analysis(result: &AnalysisResult, offset: usize) -> Option<References> {
    let ast = result.ast.as_ref()?;
    let occurrences = occurrences(ast, &result.tokens);
    let target = occurrence_at(&occurrences, offset)?;
    let declaration = occurrences
        .iter()
        .find(|o| o.is_declaration && o.symbol == target.symbol)?
        .span;
    let references = occurrences
        .iter()
        .filter(|o| !o.is_declaration && o.symbol == target.symbol)
        .map(|o| o.span)
        .collect();
    Some(References {
        symbol: target.symbol.clone(),
        declaration,
        references,
    })
}

/// The occurrence whose name covers `offset`, preferring one the offset is
/// inside over one it merely touches at the end.
pub(crate) fn occurrence_at(occurrences: &[Occurrence], offset: usize) -> Option<&Occurrence> {
    occurrences
        .iter()
        .find(|o| o.span.start <= offset && offset < o.span.end)
        .or_else(|| occurrences.iter().find(|o| o.span.end == offset))
}

/// Every resolved occurrence in `ast`, sorted by position.
pub(crate) fn occurrences(ast: &Schema, tokens: &[Token]) -> Vec<Occurrence> {
    let mut collector = Collector {
        names: Names::new(ast),
        tokens,
        found: Vec::new(),
    };
    let mut routines: HashSet<&str> = HashSet::new();
    for decl in &ast.declarations {
        match decl {
            Declaration::Model(model) => {
                collector.declare(&model.name, Symbol::Model(model.name.value.clone()));
                collector.fields(&model.name.value, &model.fields);
                for attr in &model.attributes {
                    collector.model_attribute(&model.name.value, attr);
                }
            }
            Declaration::Type(type_decl) => {
                collector.declare(
                    &type_decl.name,
                    Symbol::CompositeType(type_decl.name.value.clone()),
                );
                collector.fields(&type_decl.name.value, &type_decl.fields);
            }
            Declaration::Enum(enum_decl) => {
                collector.declare(&enum_decl.name, Symbol::Enum(enum_decl.name.value.clone()));
                for variant in &enum_decl.variants {
                    collector.declare(
                        &variant.name,
                        Symbol::EnumVariant {
                            owner: enum_decl.name.value.clone(),
                            name: variant.name.value.clone(),
                        },
                    );
                }
            }
            Declaration::Function(function) => {
                let symbol = Symbol::Function(function.name.value.clone());
                if routines.insert(function.name.value.as_str()) {
                    collector.declare(&function.name, symbol);
                } else {
                    collector.mention(function.name.span, symbol);
                }
                let types = function
                    .params
                    .iter()
                    .map(|param| &param.ty)
                    .chain(function.returns.as_ref());
                for ty in types {
                    collector.signature_type(ty);
                }
            }
            Declaration::Import(_)
            | Declaration::Datasource(_)
            | Declaration::Generator(_)
            | Declaration::Job(_) => {}
        }
    }
    collector.found.sort_by_key(|o| o.span.start);
    collector.found
}

/// The declarations of a schema by name, for resolving what a name refers to.
struct Names<'a> {
    models: HashMap<&'a str, &'a [FieldDecl]>,
    types: HashMap<&'a str, &'a [FieldDecl]>,
    enums: HashMap<&'a str, &'a EnumDecl>,
    functions: HashSet<&'a str>,
}

impl<'a> Names<'a> {
    fn new(ast: &'a Schema) -> Self {
        Self {
            models: ast
                .models()
                .map(|m| (m.name.value.as_str(), m.fields.as_slice()))
                .collect(),
            types: ast
                .types()
                .map(|t| (t.name.value.as_str(), t.fields.as_slice()))
                .collect(),
            enums: ast.enums().map(|e| (e.name.value.as_str(), e)).collect(),
            functions: ast.functions().map(|f| f.name.value.as_str()).collect(),
        }
    }

    /// The declaration a field type names, in the order semantic tokens
    /// resolve it.
    fn type_symbol(&self, name: &str) -> Option<Symbol> {
        if self.types.contains_key(name) {
            Some(Symbol::CompositeType(name.to_string()))
        } else if self.models.contains_key(name) {
            Some(Symbol::Model(name.to_string()))
        } else if self.enums.contains_key(name) {
            Some(Symbol::Enum(name.to_string()))
        } else {
            None
        }
    }

    fn fields_of(&self, owner: &str) -> Option<&'a [FieldDecl]> {
        self.models
            .get(owner)
            .or_else(|| self.types.get(owner))
            .copied()
    }

    fn field(&self, owner: &str, name: &str) -> Option<&'a FieldDecl> {
        self.fields_of(owner)?.iter().find(|f| f.name.value == name)
    }

    fn has_variant(&self, enum_name: &str, variant: &str) -> bool {
        self.enums
            .get(enum_name)
            .is_some_and(|e| e.variants.iter().any(|v| v.name.value == variant))
    }

    /// The enum a field of `owner` is typed with.
    fn enum_of(&self, owner: &str, field: &str) -> Option<&'a str> {
        match &self.field(owner, field)?.field_type {
            FieldType::UserType(name) => {
                self.enums.get(name.as_str()).map(|e| e.name.value.as_str())
            }
            _ => None,
        }
    }
}

struct Collector<'a> {
    names: Names<'a>,
    tokens: &'a [Token],
    found: Vec<Occurrence>,
}

impl Collector<'_> {
    fn declare(&mut self, ident: &Ident, symbol: Symbol) {
        self.found.push(Occurrence {
            span: ident.span,
            symbol,
            is_declaration: true,
        });
    }

    fn mention(&mut self, span: Span, symbol: Symbol) {
        self.found.push(Occurrence {
            span,
            symbol,
            is_declaration: false,
        });
    }

    /// A mention of the field `name` of `owner`, when `owner` has one.
    fn field_mention(&mut self, owner: &str, name: &str, span: Span) {
        if self.names.field(owner, name).is_some() {
            self.mention(
                span,
                Symbol::Field {
                    owner: owner.to_string(),
                    name: name.to_string(),
                },
            );
        }
    }

    fn variant_mention(&mut self, enum_name: &str, ident: &Ident) {
        if self.names.has_variant(enum_name, &ident.value) {
            self.mention(
                ident.span,
                Symbol::EnumVariant {
                    owner: enum_name.to_string(),
                    name: ident.value.clone(),
                },
            );
        }
    }

    fn fields(&mut self, owner: &str, fields: &[FieldDecl]) {
        for field in fields {
            self.declare(
                &field.name,
                Symbol::Field {
                    owner: owner.to_string(),
                    name: field.name.value.clone(),
                },
            );
            if let FieldType::UserType(type_name) = &field.field_type
                && let Some(symbol) = self.names.type_symbol(type_name)
                && let Some(span) = self.type_name_span(field, type_name)
            {
                self.mention(span, symbol);
            }
            for attr in &field.attributes {
                self.field_attribute(owner, field, attr);
            }
        }
    }

    /// A mention of the model, enum or composite type a signature names.
    fn signature_type(&mut self, ty: &SignatureType) {
        let SignatureType::Field {
            ty: FieldType::UserType(name),
            span,
            ..
        } = ty
        else {
            return;
        };
        let Some(symbol) = self.names.type_symbol(name) else {
            return;
        };
        let first = self.tokens.partition_point(|t| t.span.start < span.start);
        if let Some(token) = self.tokens.get(first)
            && token_name(&token.kind).as_deref() == Some(name.as_str())
        {
            self.mention(token.span, symbol);
        }
    }

    /// The span of the type name written after `field`'s name.
    fn type_name_span(&self, field: &FieldDecl, type_name: &str) -> Option<Span> {
        let index = self
            .tokens
            .partition_point(|t| t.span.start < field.name.span.start);
        let token = self.tokens.get(index + 1)?;
        (token_name(&token.kind).as_deref() == Some(type_name)).then_some(token.span)
    }

    fn field_attribute(&mut self, owner: &str, field: &FieldDecl, attr: &FieldAttribute) {
        match attr {
            FieldAttribute::Relation {
                fields, references, ..
            } => {
                for ident in fields.iter().flatten() {
                    self.field_mention(owner, &ident.value, ident.span);
                }
                if let FieldType::UserType(target) = &field.field_type
                    && self.names.models.contains_key(target.as_str())
                {
                    for ident in references.iter().flatten() {
                        self.field_mention(target, &ident.value, ident.span);
                    }
                }
            }
            FieldAttribute::Default(expr, _) => {
                if let Some(enum_name) = self.names.enum_of(owner, &field.name.value) {
                    let values: &[Expr] = match expr {
                        Expr::Array { elements, .. } => elements,
                        other => std::slice::from_ref(other),
                    };
                    for value in values {
                        if let Expr::Ident(ident) = value {
                            self.variant_mention(enum_name, ident);
                        }
                    }
                }
            }
            FieldAttribute::Check { span, .. } => {
                let tokens = parenthesized(self.tokens, *span);
                self.predicate(owner, tokens);
            }
            FieldAttribute::Computed { span, .. } => {
                let tokens = parenthesized(self.tokens, *span);
                let expression = &tokens[..top_level_comma(tokens).unwrap_or(tokens.len())];
                self.sql_expression(owner, expression);
            }
            _ => {}
        }
    }

    fn model_attribute(&mut self, owner: &str, attr: &ModelAttribute) {
        match attr {
            ModelAttribute::Id(fields) | ModelAttribute::Unique(fields) => {
                for ident in fields {
                    self.field_mention(owner, &ident.value, ident.span);
                }
            }
            ModelAttribute::Index { fields, span, .. } => {
                for ident in fields {
                    self.field_mention(owner, &ident.value, ident.span);
                }
                let tokens = parenthesized(self.tokens, *span);
                if let Some(predicate) = named_argument(tokens, "where") {
                    self.predicate(owner, predicate);
                }
            }
            ModelAttribute::Check { span, .. } => {
                let tokens = parenthesized(self.tokens, *span);
                self.predicate(owner, tokens);
            }
            ModelAttribute::Grant(grant) => {
                for ident in grant.fields.iter().flatten() {
                    self.field_mention(owner, &ident.value, ident.span);
                }
            }
            ModelAttribute::Trigger(trigger) => {
                for ident in trigger.columns.iter().flatten() {
                    self.field_mention(owner, &ident.value, ident.span);
                }
                if let TriggerFunctionRef::Declared(ident) = &trigger.function
                    && self.names.functions.contains(ident.value.as_str())
                {
                    self.mention(ident.span, Symbol::Function(ident.value.clone()));
                }
            }
            _ => {}
        }
    }

    /// The fields and enum variants a `@check`-style predicate mentions: a
    /// name is a field, except inside `field IN [...]`, where it is a variant
    /// of that field's enum.
    fn predicate(&mut self, owner: &str, tokens: &[Token]) {
        let mut i = 0;
        while i < tokens.len() {
            let Some(name) = token_name(&tokens[i].kind) else {
                i += 1;
                continue;
            };
            if name.eq_ignore_ascii_case("IN")
                && matches!(
                    tokens.get(i + 1).map(|t| &t.kind),
                    Some(TokenKind::LBracket)
                )
            {
                let tested = i
                    .checked_sub(1)
                    .and_then(|j| token_name(&tokens[j].kind))
                    .and_then(|field| self.names.enum_of(owner, &field));
                i += 2;
                while i < tokens.len() && tokens[i].kind != TokenKind::RBracket {
                    if let (Some(enum_name), Some(variant)) = (tested, token_name(&tokens[i].kind))
                    {
                        let ident = Ident::new(variant.into_owned(), tokens[i].span);
                        self.variant_mention(enum_name, &ident);
                    }
                    i += 1;
                }
                continue;
            }
            let is_operator = ["AND", "OR", "NOT", "TRUE", "FALSE"]
                .iter()
                .any(|keyword| name.eq_ignore_ascii_case(keyword));
            if !is_operator {
                self.field_mention(owner, &name, tokens[i].span);
            }
            i += 1;
        }
    }

    /// The fields a `@computed` expression mentions: every name that is not
    /// called as a function.
    fn sql_expression(&mut self, owner: &str, tokens: &[Token]) {
        for (i, token) in tokens.iter().enumerate() {
            let called = matches!(tokens.get(i + 1).map(|t| &t.kind), Some(TokenKind::LParen));
            if let Some(name) = token_name(&token.kind)
                && !called
            {
                self.field_mention(owner, &name, token.span);
            }
        }
    }
}

/// The text of a token that can stand for a name: an identifier, or a keyword
/// spelled where the grammar reads it as one.
pub(crate) fn token_name(kind: &TokenKind) -> Option<std::borrow::Cow<'_, str>> {
    match kind {
        TokenKind::Ident(name) => Some(std::borrow::Cow::Borrowed(name)),
        other if other.is_keyword() => Some(std::borrow::Cow::Owned(other.to_string())),
        _ => None,
    }
}

/// The tokens between the first `(` inside `span` and the parenthesis that
/// closes it.
fn parenthesized(tokens: &[Token], span: Span) -> &[Token] {
    let first = tokens.partition_point(|t| t.span.start < span.start);
    let last = tokens.partition_point(|t| t.span.start < span.end);
    let inside = &tokens[first..last];
    let Some(open) = inside.iter().position(|t| t.kind == TokenKind::LParen) else {
        return &[];
    };
    let mut depth = 0usize;
    for (i, token) in inside.iter().enumerate().skip(open) {
        match token.kind {
            TokenKind::LParen | TokenKind::LBracket => depth += 1,
            TokenKind::RParen | TokenKind::RBracket => {
                depth -= 1;
                if depth == 0 {
                    return &inside[open + 1..i];
                }
            }
            _ => {}
        }
    }
    &inside[open + 1..]
}

/// The index of the first comma outside any bracket.
fn top_level_comma(tokens: &[Token]) -> Option<usize> {
    let mut depth = 0usize;
    for (i, token) in tokens.iter().enumerate() {
        match token.kind {
            TokenKind::LParen | TokenKind::LBracket => depth += 1,
            TokenKind::RParen | TokenKind::RBracket => depth = depth.saturating_sub(1),
            TokenKind::Comma if depth == 0 => return Some(i),
            _ => {}
        }
    }
    None
}

/// The value of the argument `name: …` in an attribute's argument list.
fn named_argument<'t>(tokens: &'t [Token], name: &str) -> Option<&'t [Token]> {
    let mut start = 0;
    loop {
        let rest = &tokens[start..];
        let end = top_level_comma(rest).unwrap_or(rest.len());
        let argument = &rest[..end];
        if let [key, colon, value @ ..] = argument
            && token_name(&key.kind).as_deref() == Some(name)
            && colon.kind == TokenKind::Colon
        {
            return Some(value);
        }
        if end == rest.len() {
            return None;
        }
        start += end + 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mentions(source: &str, offset: usize) -> (Symbol, &str, Vec<&str>) {
        let found = references(source, offset).expect("a symbol at the offset");
        let before = |span: Span| &source[span.start.saturating_sub(16)..span.end];
        (
            found.symbol,
            before(found.declaration),
            found.references.into_iter().map(before).collect(),
        )
    }

    const SCHEMA: &str = r#"
enum Status {
  ACTIVE
  ARCHIVED @map("archived")
}

type Address {
  city String
}

model User {
  id      Int      @id
  email   String
  status  Status   @default(ACTIVE) @check(status IN [ACTIVE, ARCHIVED])
  tags    Status[] @default([ACTIVE])
  home    Address
  posts   Post[]
  total   Int      @computed(id * 2, Stored)
  @@unique([email, status])
  @@index([email], type: Hash, where: status IN [ACTIVE] AND id > 0)
  @@check(id > 0 AND status IN [ARCHIVED])
}

model Post {
  id       Int  @id
  authorId Int
  author   User @relation(fields: [authorId], references: [id])
  @@id([id])
}
"#;

    #[test]
    fn a_model_is_mentioned_where_fields_are_typed_with_it() {
        let offset = SCHEMA.find("author   User").unwrap() + "author   ".len();
        let found = references(SCHEMA, offset).expect("model");
        assert_eq!(found.symbol, Symbol::Model("User".to_string()));
        assert_eq!(found.declaration.slice(SCHEMA), "User");
        assert_eq!(found.references.len(), 1);
        assert_eq!(found.references[0].slice(SCHEMA), "User");

        let post = SCHEMA.find("Post[]").unwrap();
        let (symbol, _, refs) = mentions(SCHEMA, post);
        assert_eq!(symbol, Symbol::Model("Post".to_string()));
        assert_eq!(refs.len(), 1);
    }

    #[test]
    fn a_field_is_mentioned_by_attributes_and_expressions() {
        let offset = SCHEMA.find("id      Int").unwrap();
        let (symbol, declaration, refs) = mentions(SCHEMA, offset);
        assert_eq!(
            symbol,
            Symbol::Field {
                owner: "User".to_string(),
                name: "id".to_string()
            }
        );
        assert!(declaration.ends_with("id"), "{declaration}");
        assert_eq!(
            refs.len(),
            4,
            "the computed expression, the index predicate, the table check and \
             `references: [id]` on Post: {refs:?}"
        );
        assert!(
            refs.iter().any(|r| r.ends_with("references: [id")),
            "{refs:?}"
        );
    }

    #[test]
    fn a_relation_scalar_is_mentioned_in_fields_and_in_the_primary_key() {
        let offset = SCHEMA.find("fields: [authorId]").unwrap() + "fields: [".len() + 2;
        let found = references(SCHEMA, offset).expect("field");
        assert_eq!(
            found.symbol,
            Symbol::Field {
                owner: "Post".to_string(),
                name: "authorId".to_string()
            }
        );
        assert_eq!(found.references.len(), 1);

        let offset = SCHEMA.find("@@id([id])").unwrap() + "@@id([".len();
        let found = references(SCHEMA, offset).expect("primary key field");
        assert_eq!(
            found.symbol,
            Symbol::Field {
                owner: "Post".to_string(),
                name: "id".to_string()
            },
            "`@@id` names a field of its own model, not of the model `references` points at"
        );
    }

    #[test]
    fn an_enum_variant_is_mentioned_by_defaults_and_in_lists() {
        let offset = SCHEMA.find("ACTIVE").unwrap();
        let (symbol, _, refs) = mentions(SCHEMA, offset);
        assert_eq!(
            symbol,
            Symbol::EnumVariant {
                owner: "Status".to_string(),
                name: "ACTIVE".to_string()
            }
        );
        assert_eq!(
            refs.len(),
            4,
            "@default, the field check, the list default and the index predicate: {refs:?}"
        );

        let offset = SCHEMA.find("ARCHIVED @map").unwrap();
        let (_, _, refs) = mentions(SCHEMA, offset);
        assert_eq!(refs.len(), 2, "{refs:?}");
    }

    #[test]
    fn the_end_of_a_name_still_resolves_it() {
        let offset = SCHEMA.find("home    Address").unwrap() + "home    Address".len();
        let found = references(SCHEMA, offset).expect("composite type");
        assert_eq!(found.symbol, Symbol::CompositeType("Address".to_string()));
        assert_eq!(found.references.len(), 1);
    }

    #[test]
    fn keywords_and_unresolved_names_are_not_symbols() {
        assert!(references(SCHEMA, SCHEMA.find("model User").unwrap() + 1).is_none());
        assert!(references(SCHEMA, SCHEMA.find("Stored").unwrap() + 1).is_none());
        assert!(references(SCHEMA, SCHEMA.find("Hash").unwrap() + 1).is_none());

        let broken = "model User {\n  id   Int @id\n  role Missing\n}\n";
        assert!(references(broken, broken.find("Missing").unwrap()).is_none());
    }

    #[test]
    fn a_field_named_like_a_keyword_is_still_found() {
        let source = "model Item {\n  id   Int    @id\n  type String\n  @@index([type])\n}\n";
        let found = references(source, source.find("type String").unwrap()).expect("field");
        assert_eq!(found.references.len(), 1);
    }
}
