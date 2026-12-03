//! Rust scalar field contexts, read hints and aggregate types.

use crate::extension_types::ExtensionRegistry;
use crate::model_view::{FieldView, ModelView};
use crate::names::rust_ident;
use crate::type_helpers::{
    field_to_rust_avg_type, field_to_rust_base_type, field_to_rust_sum_type, field_to_rust_type,
    scalar_to_rust_type,
};
use heck::ToPascalCase;
use nautilus_schema::ast::StorageStrategy;
use nautilus_schema::ir::{DefaultValue, FieldIr, IdGenerator, ResolvedFieldType, ScalarType};
use serde::Serialize;

/// Rust field types, column markers and decoding expressions for the templates.
#[derive(Debug, Clone, Serialize)]
pub(super) struct FieldContext {
    /// The Rust identifier of the field: its snake_case name, escaped when
    /// that is a keyword.
    pub(super) name: String,
    /// The field's snake_case name as select keys spell it.
    pub(super) snake_name: String,
    pub(super) logical_name: String,
    pub(super) db_name: String,
    pub(super) rust_type: String,
    /// The field's type on the model struct: `rust_type`, or `Option` of it
    /// for an `@omit` field, which a model result never carries.
    pub(super) model_rust_type: String,
    pub(super) base_rust_type: String,
    pub(super) column_type: String,
    pub(super) read_hint_expr: String,
    pub(super) variant_name: String,
    pub(super) is_array: bool,
    pub(super) index: usize,
    pub(super) is_pk: bool,
    /// `true` when the field maps to an `Option<T>` Rust type
    /// (i.e. the schema field is not required and is not a relation).
    pub(super) is_optional: bool,
    /// `true` when the field has `@updatedAt` — auto-defaults to `now()` if not provided.
    pub(super) is_updated_at: bool,
    /// `true` when the field is `@omit`: left out of every model result.
    pub(super) is_omitted: bool,
    /// `true` when the field is a `@computed` generated column (read-only from client side).
    pub(super) is_computed: bool,
    /// `true` when the column's type lets an update derive the new value from
    /// the current one, which is what the `increment` / `decrement` /
    /// `multiply` / `divide` operators need. Mirrors the engine's own rule.
    pub(super) accepts_arithmetic: bool,
    /// The `Value` constructor the field's Rust value goes through: `from`,
    /// or `float4_list` for a `Float4[]`, whose `Vec<f32>` would otherwise
    /// become a pgvector value.
    pub(super) value_ctor: &'static str,
    /// Whether direct writes need to bind this field as native composite records.
    pub(super) native_composite_array: bool,
    /// `true` for a list whose update takes `ListUpdate`: its elements are
    /// ones the list filters compare.
    pub(super) takes_list_filters: bool,
    /// The Rust type of one element of a list, the field's own type otherwise.
    pub(super) element_rust_type: String,
    /// The PostgreSQL element type a native array column's accessor names,
    /// where it differs from the type its elements bind as; empty otherwise.
    /// See `Column::with_array_element_type`.
    pub(super) array_element_type: &'static str,
    /// What `unwrap_or_else` calls for the field's `cuid()`, `nanoid()` or
    /// `ulid()` default when a create leaves it out and no engine runs the
    /// insert; empty for any other field.
    pub(super) generated_id: String,
    pub(super) doc_comment: String,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct AggregateFieldContext {
    name: String,
    logical_name: String,
    rust_type: String,
    avg_rust_type: String,
    sum_rust_type: String,
    variant_name: String,
}

/// The per-field template contexts a model needs, collected in a single pass
/// over the shared [`ModelView`].
#[derive(Default)]
pub(super) struct ScalarFieldContexts {
    pub(super) scalar: Vec<FieldContext>,
    pub(super) create: Vec<FieldContext>,
    pub(super) updated_at: Vec<FieldContext>,
    pub(super) numeric: Vec<AggregateFieldContext>,
    pub(super) min_max: Vec<AggregateFieldContext>,
}

fn field_read_hint_expr(field: &FieldIr) -> String {
    let json_list = field.is_array && field.storage_strategy == Some(StorageStrategy::Json);
    if let ResolvedFieldType::Enum {
        enum_name,
        variant_mappings,
        ..
    } = &field.field_type
        && !variant_mappings.is_empty()
    {
        return format!(
            "Some(crate::ValueHint::MappedEnum {{ type_name: {:?}, mappings: &{:?}, json_list: {json_list} }})",
            enum_name.to_lowercase(),
            variant_mappings,
        );
    }
    if json_list {
        return "Some(crate::ValueHint::Json)".to_string();
    }

    match &field.field_type {
        ResolvedFieldType::Scalar(ScalarType::Decimal { .. }) => {
            "Some(crate::ValueHint::Decimal)".to_string()
        }
        ResolvedFieldType::Scalar(ScalarType::DateTime) => {
            "Some(crate::ValueHint::DateTime)".to_string()
        }
        ResolvedFieldType::Scalar(ScalarType::DateTimeTz) => {
            "Some(crate::ValueHint::DateTimeTz)".to_string()
        }
        ResolvedFieldType::Scalar(ScalarType::Date) => "Some(crate::ValueHint::Date)".to_string(),
        ResolvedFieldType::Scalar(ScalarType::Time) => "Some(crate::ValueHint::Time)".to_string(),
        ResolvedFieldType::Scalar(ScalarType::Interval) => {
            "Some(crate::ValueHint::Interval)".to_string()
        }
        ResolvedFieldType::Scalar(ScalarType::Float4) => {
            "Some(crate::ValueHint::Float4)".to_string()
        }
        ResolvedFieldType::Scalar(ScalarType::Json | ScalarType::Jsonb) => {
            "Some(crate::ValueHint::Json)".to_string()
        }
        ResolvedFieldType::Scalar(ScalarType::Uuid) => "Some(crate::ValueHint::Uuid)".to_string(),
        ResolvedFieldType::Scalar(ScalarType::Geometry) => {
            "Some(crate::ValueHint::Geometry)".to_string()
        }
        ResolvedFieldType::Scalar(ScalarType::Geography) => {
            "Some(crate::ValueHint::Geography)".to_string()
        }
        ResolvedFieldType::CompositeType { .. }
            if field.storage_strategy == Some(StorageStrategy::Json) =>
        {
            "Some(crate::ValueHint::Json)".to_string()
        }
        _ => "None".to_string(),
    }
}

pub(super) fn build_scalar_fields(
    view: &ModelView<'_>,
    extensions: &ExtensionRegistry,
) -> ScalarFieldContexts {
    let mut contexts = ScalarFieldContexts::default();

    for scalar in &view.scalars {
        let field = scalar.field;
        let field_ctx = scalar_field_context(scalar, extensions);
        let base_rust_type = field_ctx.base_rust_type.clone();

        contexts.create.push(field_ctx.clone());
        if field.is_updated_at {
            contexts.updated_at.push(field_ctx.clone());
        }
        contexts.scalar.push(field_ctx);

        if scalar.numeric_scalar().is_some() {
            contexts.numeric.push(AggregateFieldContext {
                name: rust_ident(&scalar.snake_name()),
                logical_name: field.logical_name.clone(),
                rust_type: base_rust_type.clone(),
                avg_rust_type: field_to_rust_avg_type(field),
                sum_rust_type: field_to_rust_sum_type(field, extensions),
                variant_name: rust_ident(&field.logical_name.to_pascal_case()),
            });
        }

        if scalar.has_min_and_max() {
            contexts.min_max.push(AggregateFieldContext {
                name: rust_ident(&scalar.snake_name()),
                logical_name: field.logical_name.clone(),
                rust_type: base_rust_type,
                avg_rust_type: String::new(),
                sum_rust_type: String::new(),
                variant_name: rust_ident(&field.logical_name.to_pascal_case()),
            });
        }
    }

    contexts
}

pub(super) fn scalar_field_context(
    scalar: &FieldView<'_>,
    extensions: &ExtensionRegistry,
) -> FieldContext {
    let field = scalar.field;
    let element_type = match &field.field_type {
        ResolvedFieldType::Scalar(scalar) => scalar_to_rust_type(scalar, extensions),
        ResolvedFieldType::Enum { enum_name, .. } => enum_name.clone(),
        ResolvedFieldType::CompositeType { type_name, .. } => type_name.clone(),
        _ => String::new(),
    };
    let column_type = if field.is_array {
        format!("Vec<{element_type}>")
    } else {
        element_type.clone()
    };
    let native_array = field.is_array && field.storage_strategy != Some(StorageStrategy::Json);
    let rust_type = field_to_rust_type(field, extensions);
    let is_optional = !field.is_required && !field.is_array;

    let snake_name = scalar.snake_name();
    FieldContext {
        name: rust_ident(&snake_name),
        snake_name,
        logical_name: field.logical_name.clone(),
        db_name: field.db_name.clone(),
        model_rust_type: if field.is_omitted && !is_optional {
            format!("Option<{rust_type}>")
        } else {
            rust_type.clone()
        },
        rust_type,
        base_rust_type: field_to_rust_base_type(field, extensions),
        column_type,
        read_hint_expr: field_read_hint_expr(field),
        variant_name: rust_ident(&field.logical_name.to_pascal_case()),
        is_array: field.is_array,
        index: scalar.index,
        is_pk: scalar.is_pk,
        is_optional,
        is_updated_at: field.is_updated_at,
        is_omitted: field.is_omitted,
        is_computed: field.computed.is_some(),
        accepts_arithmetic: scalar.accepts_arithmetic(),
        value_ctor: if field.is_array
            && matches!(
                field.field_type,
                ResolvedFieldType::Scalar(ScalarType::Float4)
            ) {
            "float4_list"
        } else {
            "from"
        },
        native_composite_array: native_array
            && matches!(field.field_type, ResolvedFieldType::CompositeType { .. }),
        takes_list_filters: scalar.takes_list_filters(),
        element_rust_type: element_type,
        array_element_type: match &field.field_type {
            ResolvedFieldType::Scalar(ScalarType::SmallInt) if native_array => "int2",
            ResolvedFieldType::Scalar(ScalarType::VarChar { .. }) if native_array => "varchar",
            ResolvedFieldType::Scalar(ScalarType::Char { .. }) if native_array => "bpchar",
            _ => "",
        },
        generated_id: generated_id_call(field),
        doc_comment: scalar.doc_comment.clone(),
    }
}

/// See [`FieldContext::generated_id`].
fn generated_id_call(field: &FieldIr) -> String {
    let Some(DefaultValue::Function(call)) = &field.default_value else {
        return String::new();
    };
    match call.id_generator() {
        Some(IdGenerator::Cuid) => "nautilus_engine::ids::cuid".to_string(),
        Some(IdGenerator::Cuid2) => "nautilus_engine::ids::cuid2".to_string(),
        Some(IdGenerator::Nanoid { length }) => {
            format!("|| nautilus_engine::ids::nanoid({length})")
        }
        Some(IdGenerator::Ulid) => "nautilus_engine::ids::ulid".to_string(),
        None => String::new(),
    }
}
