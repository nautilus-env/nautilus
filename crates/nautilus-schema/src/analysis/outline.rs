//! The outline of a schema file: its blocks and what each one declares.

use crate::ast::{
    ConfigField, Declaration, FieldDecl, FunctionDecl, ModelAttribute, RoutineKind, Schema,
};
use crate::formatter::format_expr;
use crate::span::Span;

/// What a [`DocumentSymbol`] declares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocumentSymbolKind {
    /// A `datasource` block.
    Datasource,
    /// A `generator` block.
    Generator,
    /// A `key = value` line of a datasource or generator.
    ConfigField,
    /// A `model` block.
    Model,
    /// A `view` block.
    View,
    /// A composite `type` block.
    CompositeType,
    /// An `enum` block.
    Enum,
    /// A field of a model, view or composite type.
    Field,
    /// A variant of an enum.
    EnumVariant,
    /// A `function` block.
    Function,
    /// A `procedure` block.
    Procedure,
    /// An argument of a function or procedure.
    Argument,
    /// A `job` block.
    Job,
}

/// One entry of the outline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentSymbol {
    /// The declared name.
    pub name: String,
    /// A short description shown next to the name: a field's type, a mapped
    /// database name, a configuration value.
    pub detail: Option<String>,
    /// What the entry declares.
    pub kind: DocumentSymbolKind,
    /// The whole declaration.
    pub span: Span,
    /// The name inside the declaration.
    pub name_span: Span,
    /// What the declaration contains.
    pub children: Vec<DocumentSymbol>,
}

/// The outline of `ast`, one entry per block in source order, imports left
/// out.
pub fn document_symbols(ast: &Schema) -> Vec<DocumentSymbol> {
    ast.declarations
        .iter()
        .filter_map(|decl| match decl {
            Declaration::Import(_) => None,
            Declaration::Function(function) => Some(routine(function)),
            Declaration::Job(job) => Some(DocumentSymbol {
                name: job.name.name.clone(),
                detail: job.schedule().map(|(schedule, _)| schedule.to_string()),
                kind: DocumentSymbolKind::Job,
                span: job.span,
                name_span: job.name.span,
                children: Vec::new(),
            }),
            Declaration::Datasource(ds) => Some(DocumentSymbol {
                name: ds.name.value.clone(),
                detail: ds.provider().map(str::to_string),
                kind: DocumentSymbolKind::Datasource,
                span: ds.span,
                name_span: ds.name.span,
                children: config_fields(&ds.fields),
            }),
            Declaration::Generator(generator) => Some(DocumentSymbol {
                name: generator.name.value.clone(),
                detail: None,
                kind: DocumentSymbolKind::Generator,
                span: generator.span,
                name_span: generator.name.span,
                children: config_fields(&generator.fields),
            }),
            Declaration::Model(model) => Some(DocumentSymbol {
                name: model.name.value.clone(),
                detail: model.attributes.iter().find_map(|attr| match attr {
                    ModelAttribute::Map(table) => Some(table.clone()),
                    _ => None,
                }),
                kind: if model.is_view {
                    DocumentSymbolKind::View
                } else {
                    DocumentSymbolKind::Model
                },
                span: model.span,
                name_span: model.name.span,
                children: fields(&model.fields),
            }),
            Declaration::Type(type_decl) => Some(DocumentSymbol {
                name: type_decl.name.value.clone(),
                detail: type_decl.mapped_name().map(str::to_string),
                kind: DocumentSymbolKind::CompositeType,
                span: type_decl.span,
                name_span: type_decl.name.span,
                children: fields(&type_decl.fields),
            }),
            Declaration::Enum(enum_decl) => Some(DocumentSymbol {
                name: enum_decl.name.value.clone(),
                detail: None,
                kind: DocumentSymbolKind::Enum,
                span: enum_decl.span,
                name_span: enum_decl.name.span,
                children: enum_decl
                    .variants
                    .iter()
                    .map(|variant| DocumentSymbol {
                        name: variant.name.value.clone(),
                        detail: variant.mapped_name.clone(),
                        kind: DocumentSymbolKind::EnumVariant,
                        span: variant.span,
                        name_span: variant.name.span,
                        children: Vec::new(),
                    })
                    .collect(),
            }),
        })
        .collect()
}

/// A routine, its signature as the detail and its arguments as children.
fn routine(function: &FunctionDecl) -> DocumentSymbol {
    let types: Vec<String> = function
        .params
        .iter()
        .map(|param| param.ty.to_string())
        .collect();
    let mut detail = format!("({})", types.join(", "));
    if let Some(returns) = &function.returns {
        detail.push(' ');
        detail.push_str(&returns.to_string());
    }
    DocumentSymbol {
        name: function.name.value.clone(),
        detail: Some(detail),
        kind: match function.kind {
            RoutineKind::Function => DocumentSymbolKind::Function,
            RoutineKind::Procedure => DocumentSymbolKind::Procedure,
        },
        span: function.span,
        name_span: function.name.span,
        children: function
            .params
            .iter()
            .map(|param| DocumentSymbol {
                name: param.name.value.clone(),
                detail: Some(param.ty.to_string()),
                kind: DocumentSymbolKind::Argument,
                span: param.span,
                name_span: param.name.span,
                children: Vec::new(),
            })
            .collect(),
    }
}

fn config_fields(fields: &[ConfigField]) -> Vec<DocumentSymbol> {
    fields
        .iter()
        .map(|field| DocumentSymbol {
            name: field.name.value.clone(),
            detail: Some(format_expr(&field.value)),
            kind: DocumentSymbolKind::ConfigField,
            span: field.span,
            name_span: field.name.span,
            children: Vec::new(),
        })
        .collect()
}

fn fields(fields: &[FieldDecl]) -> Vec<DocumentSymbol> {
    fields
        .iter()
        .map(|field| {
            let modifier = field.modifier.suffix();
            DocumentSymbol {
                name: field.name.value.clone(),
                detail: Some(format!("{}{modifier}", field.field_type)),
                kind: DocumentSymbolKind::Field,
                span: field.span,
                name_span: field.name.span,
                children: Vec::new(),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::analyze;

    #[test]
    fn every_block_is_listed_with_what_it_declares() {
        let source = "import \"./other.nautilus\"\n\ndatasource db {\n  provider = \"sqlite\"\n  url      = \"file:dev.db\"\n}\n\nenum Role {\n  USER\n  ADMIN @map(\"admin\")\n}\n\nmodel User {\n  id    Int     @id\n  name  String?\n  roles Role[]\n  @@map(\"users\")\n}\n\nview Active {\n  id Int @id\n}\n";
        let ast = analyze(source).ast.expect("ast");
        let symbols = document_symbols(&ast);

        let outline: Vec<_> = symbols
            .iter()
            .map(|s| (s.name.as_str(), s.kind, s.detail.as_deref()))
            .collect();
        assert_eq!(
            outline,
            vec![
                ("db", DocumentSymbolKind::Datasource, Some("sqlite")),
                ("Role", DocumentSymbolKind::Enum, None),
                ("User", DocumentSymbolKind::Model, Some("users")),
                ("Active", DocumentSymbolKind::View, None),
            ]
        );

        let user = &symbols[2];
        let fields: Vec<_> = user
            .children
            .iter()
            .map(|f| (f.name.as_str(), f.detail.as_deref()))
            .collect();
        assert_eq!(
            fields,
            vec![
                ("id", Some("Int")),
                ("name", Some("String?")),
                ("roles", Some("Role[]"))
            ]
        );
        assert_eq!(user.name_span.slice(source), "User");
        assert!(user.span.slice(source).starts_with("model User {"));
        assert!(user.span.slice(source).ends_with('}'));

        let variants = &symbols[1].children;
        assert_eq!(variants[1].name, "ADMIN");
        assert_eq!(variants[1].detail.as_deref(), Some("admin"));
        assert_eq!(
            symbols[0].children[1].detail.as_deref(),
            Some("\"file:dev.db\"")
        );
    }
}
