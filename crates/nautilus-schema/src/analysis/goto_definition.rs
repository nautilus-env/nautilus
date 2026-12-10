//! Goto-definition support for `.nautilus` schema files.

use super::references::{Symbol, occurrence_at, occurrences};
use super::{AnalysisResult, analyze, span_contains};
use crate::ast::{Declaration, FieldType, Schema};
use crate::span::Span;

/// Returns the span of the declaration that the symbol at `offset` refers to.
///
/// Handles:
/// - A name that mentions a declaration — a field type, a field named in an
///   attribute or an expression, an enum variant in a default or a check —
///   resolves to the model, enum, type, field or variant it names.
/// - Anywhere else on a field typed with a model, enum or composite type,
///   its name included — resolves to that type's declaration.
///
/// Returns `None` if the offset does not sit on a resolvable reference.
pub fn goto_definition(source: &str, offset: usize) -> Option<Span> {
    let result = analyze(source);
    goto_definition_with_analysis(&result, offset)
}

/// Returns the span of the declaration that the symbol at `offset` refers to
/// using a previously computed [`AnalysisResult`].
pub fn goto_definition_with_analysis(result: &AnalysisResult, offset: usize) -> Option<Span> {
    let ast = result.ast.as_ref()?;

    let occurrences = occurrences(ast, &result.tokens);
    if let Some(found) = occurrence_at(&occurrences, offset)
        && !found.is_declaration
    {
        return declaration_span(ast, &found.symbol);
    }

    for decl in &ast.declarations {
        match decl {
            Declaration::Model(model) => {
                for field in &model.fields {
                    if span_contains(field.span, offset)
                        && let FieldType::UserType(ref name) = field.field_type
                    {
                        return find_declaration_span(ast, name);
                    }
                }
            }
            Declaration::Type(type_decl) => {
                for field in &type_decl.fields {
                    if span_contains(field.span, offset)
                        && let FieldType::UserType(ref name) = field.field_type
                    {
                        return find_declaration_span(ast, name);
                    }
                }
            }
            _ => {}
        }
    }

    None
}

/// The span of the whole declaration of `symbol`.
fn declaration_span(ast: &Schema, symbol: &Symbol) -> Option<Span> {
    match symbol {
        Symbol::Model(name) | Symbol::Enum(name) | Symbol::CompositeType(name) => {
            find_declaration_span(ast, name)
        }
        Symbol::Field { owner, name } => ast
            .models()
            .map(|m| (&m.name, &m.fields))
            .chain(ast.types().map(|t| (&t.name, &t.fields)))
            .find(|(declared, _)| &declared.value == owner)?
            .1
            .iter()
            .find(|field| &field.name.value == name)
            .map(|field| field.span),
        Symbol::EnumVariant { owner, name } => ast
            .enums()
            .find(|e| &e.name.value == owner)?
            .variants
            .iter()
            .find(|variant| &variant.name.value == name)
            .map(|variant| variant.span),
        Symbol::Function(name) => ast
            .functions()
            .find(|function| &function.name.value == name)
            .map(|function| function.span),
    }
}

/// Find the span of a model or enum declaration with the given name.
fn find_declaration_span(ast: &Schema, name: &str) -> Option<Span> {
    for decl in &ast.declarations {
        match decl {
            Declaration::Model(m) if m.name.value == name => return Some(m.span),
            Declaration::Enum(e) if e.name.value == name => return Some(e.span),
            Declaration::Type(t) if t.name.value == name => return Some(t.span),
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::goto_definition;

    #[test]
    fn names_in_attributes_lead_to_the_field_or_variant_they_mention() {
        let source = "enum Role {\n  USER\n  ADMIN\n}\n\nmodel User {\n  id   Int  @id\n  role Role @default(ADMIN)\n  posts Post[]\n}\n\nmodel Post {\n  id       Int  @id\n  authorId Int\n  author   User @relation(fields: [authorId], references: [id])\n}\n";

        let at = |text: &str, skip: usize| source.find(text).unwrap() + skip;
        let target = |offset| {
            let span = goto_definition(source, offset).expect("definition");
            &source[span.start..span.end]
        };

        assert_eq!(target(at("[authorId]", 1)), "authorId Int");
        assert!(target(at("references: [id]", 13)).starts_with("id   Int"));
        assert_eq!(target(at("@default(ADMIN)", 9)), "ADMIN");
        assert!(
            target(at("author   User", 0)).starts_with("model User"),
            "the name of a relation field still leads to the model it points at"
        );
    }
}
