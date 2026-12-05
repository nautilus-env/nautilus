//! Composite type code generator (Rust backend).

use anyhow::Result;
use heck::ToSnakeCase;
use nautilus_schema::{
    ast::StorageStrategy,
    ir::{ResolvedFieldType, SchemaIr},
};
use serde::Serialize;
use tera::Context;

use crate::extension_types::ExtensionRegistry;
use crate::generator::TEMPLATES;
use crate::type_helpers::scalar_to_rust_type;

#[derive(Debug, Clone, Serialize)]
struct CompositeFieldContext {
    /// The Rust identifier of the field.
    name: String,
    /// The field name accepted in values written with an older client.
    legacy_name: String,
    rust_type: String,
    serde_name: Option<String>,
}

fn composite_field_rust_type(
    field_type: &ResolvedFieldType,
    is_required: bool,
    is_array: bool,
    extensions: &ExtensionRegistry,
) -> String {
    let base = match field_type {
        ResolvedFieldType::Scalar(scalar) => scalar_to_rust_type(scalar, extensions),
        ResolvedFieldType::Enum { enum_name, .. } => format!("crate::enums::{enum_name}"),
        ResolvedFieldType::CompositeType { type_name, .. } => type_name.clone(),
        ResolvedFieldType::Relation(_) => "serde_json::Value".to_string(),
    };

    if is_array {
        format!("Vec<{}>", base)
    } else if !is_required {
        format!("Option<{}>", base)
    } else {
        base
    }
}

/// Generate Rust code for all composite types in the schema.
///
/// Returns `None` when there are no composite types.
pub fn generate_all_composite_types(ir: &SchemaIr) -> Result<Option<String>> {
    let extensions = ExtensionRegistry::from_schema(ir);
    generate_all_composite_types_with_registry(ir, &extensions)
}

pub(crate) fn generate_all_composite_types_with_registry(
    ir: &SchemaIr,
    extensions: &ExtensionRegistry,
) -> Result<Option<String>> {
    if ir.composite_types.is_empty() {
        return Ok(None);
    }

    let mut output = String::new();
    output.push_str("//! Generated composite types.\n\n");

    let mut names: Vec<&String> = ir.composite_types.keys().collect();
    names.sort();

    for name in names {
        let ctype = &ir.composite_types[name];
        let mut context = Context::new();
        context.insert("type_name", &ctype.logical_name);
        context.insert("type_name_literal", &format!("{:?}", ctype.logical_name));
        context.insert("db_name_literal", &format!("{:?}", ctype.db_name));
        let native_array = ir.models.values().any(|model| {
            model.scalar_fields().any(|field| {
                field.is_array && field.storage_strategy != Some(StorageStrategy::Json)
                    && matches!(&field.field_type, ResolvedFieldType::CompositeType { type_name, .. } if type_name == name)
            })
        });
        context.insert("native_array", &native_array);

        let fields: Vec<CompositeFieldContext> = ctype
            .fields
            .iter()
            .map(|f| {
                let name = crate::names::rust_ident(&f.logical_name.to_snake_case());
                let legacy_name = name.strip_prefix("r#").unwrap_or(&name);
                CompositeFieldContext {
                    serde_name: (legacy_name != f.logical_name)
                        .then(|| format!("{:?}", f.logical_name)),
                    legacy_name: format!("{legacy_name:?}"),
                    name,
                    rust_type: composite_field_rust_type(
                        &f.field_type,
                        f.is_required,
                        f.is_array,
                        extensions,
                    ),
                }
            })
            .collect();

        context.insert("fields", &fields);

        let code = crate::template::render(&TEMPLATES, "composite_type.tera", &context)?;

        output.push_str(&code);
    }

    Ok(Some(output))
}
