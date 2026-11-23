//! Type mapping helpers for code generation.

use nautilus_schema::ir::DefaultValue;
use nautilus_schema::ir::{CompositeFieldIr, FieldIr, ResolvedFieldType, ScalarType};

use crate::extension_types::ExtensionRegistry;

/// Convert a `ScalarType` to its Rust type string. When the backing extension
/// for the scalar is declared in the schema, the generated wrapper path is
/// returned; otherwise the native scalar mapping is used.
pub(crate) fn scalar_to_rust_type(scalar: &ScalarType, extensions: &ExtensionRegistry) -> String {
    extensions
        .type_for_scalar(scalar)
        .map(|ty| ty.rust_type_path())
        .unwrap_or_else(|| native_rust_type(scalar).to_string())
}

/// The Rust type a scalar maps to when no extension wrapper claims it.
fn native_rust_type(scalar: &ScalarType) -> &'static str {
    match scalar {
        ScalarType::String => "String",
        ScalarType::Boolean => "bool",
        ScalarType::Int => "i32",
        ScalarType::BigInt => "i64",
        ScalarType::SmallInt => "i16",
        ScalarType::Float => "f64",
        ScalarType::Float4 => "f32",
        ScalarType::Decimal { .. } => "rust_decimal::Decimal",
        ScalarType::DateTime => "time::PrimitiveDateTime",
        ScalarType::DateTimeTz => "time::OffsetDateTime",
        ScalarType::Date => "time::Date",
        ScalarType::Time => "time::Time",
        ScalarType::Interval => "nautilus_core::Interval",
        ScalarType::Inet => "nautilus_core::Inet",
        ScalarType::Cidr => "nautilus_core::Cidr",
        ScalarType::Bytes => "Vec<u8>",
        ScalarType::Json => "serde_json::Value",
        ScalarType::Uuid => "uuid::Uuid",
        ScalarType::Citext | ScalarType::Ltree => "String",
        ScalarType::Hstore => "std::collections::BTreeMap<String, Option<String>>",
        ScalarType::Geometry => "nautilus_core::Geometry",
        ScalarType::Geography => "nautilus_core::Geography",
        ScalarType::Vector { .. } => "Vec<f32>",
        ScalarType::Jsonb => "serde_json::Value",
        ScalarType::Xml | ScalarType::Char { .. } | ScalarType::VarChar { .. } => "String",
    }
}

/// Get the base Rust type for a field without optional / nullability wrappers.
pub(crate) fn field_to_rust_base_type(field: &FieldIr, extensions: &ExtensionRegistry) -> String {
    let base_type = match &field.field_type {
        ResolvedFieldType::Scalar(scalar) => scalar_to_rust_type(scalar, extensions),
        ResolvedFieldType::Enum { enum_name, .. } => enum_name.clone(),
        ResolvedFieldType::CompositeType { type_name, .. } => type_name.clone(),
        ResolvedFieldType::Relation(rel) => rel.target_model.clone(),
    };

    if field.is_array && !matches!(field.field_type, ResolvedFieldType::Relation(_)) {
        format!("Vec<{}>", base_type)
    } else {
        base_type
    }
}

/// Returns true when a resolved field type can participate in classic ORDER BY
/// inputs. The MIN and MAX inputs follow [`FieldIr::has_min_and_max`] instead.
pub(crate) fn is_orderable_resolved_type(field_type: &ResolvedFieldType) -> bool {
    match field_type {
        ResolvedFieldType::Enum { .. } => true,
        ResolvedFieldType::Scalar(
            ScalarType::Boolean
            | ScalarType::Json
            | ScalarType::Jsonb
            | ScalarType::Hstore
            | ScalarType::Geometry
            | ScalarType::Geography
            | ScalarType::Vector { .. }
            | ScalarType::Xml
            | ScalarType::Bytes,
        ) => false,
        ResolvedFieldType::Scalar(_) => true,
        ResolvedFieldType::CompositeType { .. } | ResolvedFieldType::Relation(_) => false,
    }
}

/// Returns true when a model field can be ordered directly.
pub(crate) fn is_orderable_model_field(field: &FieldIr) -> bool {
    !field.is_array && is_orderable_resolved_type(&field.field_type)
}

/// Returns true when a field inside a composite can be ordered by path.
pub(crate) fn is_orderable_composite_field(field: &CompositeFieldIr) -> bool {
    !field.is_array && is_orderable_resolved_type(&field.field_type)
}

/// `JsonPathCast` variant needed by generated Rust helpers when a composite is
/// stored as JSON.
pub(crate) fn json_path_cast_variant(field_type: &ResolvedFieldType) -> &'static str {
    match field_type {
        ResolvedFieldType::Scalar(ScalarType::Int | ScalarType::BigInt | ScalarType::SmallInt) => {
            "Signed"
        }
        ResolvedFieldType::Scalar(ScalarType::Float | ScalarType::Float4) => "Double",
        ResolvedFieldType::Scalar(ScalarType::Decimal { .. }) => "Decimal",
        _ => "None",
    }
}

/// Get the Rust type for a field, including `Option` / `Box` wrappers.
pub fn field_to_rust_type(field: &FieldIr, extensions: &ExtensionRegistry) -> String {
    let base_type = field_to_rust_base_type(field, extensions);

    if matches!(field.field_type, ResolvedFieldType::Relation(_)) {
        return if field.is_array {
            format!("Vec<{}>", base_type)
        } else {
            format!("Option<Box<{}>>", base_type)
        };
    }

    if !field.is_required && !field.is_array {
        format!("Option<{}>", base_type)
    } else {
        base_type
    }
}

/// Get the Rust type used by `SUM()` outputs for a numeric field.
pub(crate) fn field_to_rust_sum_type(field: &FieldIr, extensions: &ExtensionRegistry) -> String {
    match &field.field_type {
        ResolvedFieldType::Scalar(ScalarType::Int | ScalarType::BigInt | ScalarType::SmallInt) => {
            "i64".to_string()
        }
        ResolvedFieldType::Scalar(ScalarType::Float | ScalarType::Float4) => "f64".to_string(),
        ResolvedFieldType::Scalar(ScalarType::Decimal { .. }) => {
            "rust_decimal::Decimal".to_string()
        }
        _ => field_to_rust_base_type(field, extensions),
    }
}

/// Get the Rust type used by `AVG()` outputs for a numeric field.
pub(crate) fn field_to_rust_avg_type(field: &FieldIr) -> String {
    match &field.field_type {
        ResolvedFieldType::Scalar(ScalarType::Decimal { .. }) => {
            "rust_decimal::Decimal".to_string()
        }
        _ => "f64".to_string(),
    }
}

/// Check if a field should be auto-generated (excluded from create builders).
pub fn is_auto_generated(field: &FieldIr) -> bool {
    if field.computed.is_some() {
        return true;
    }
    if let Some(default) = &field.default_value {
        matches!(
            default,
            DefaultValue::Function(func)
                if matches!(func.name.as_str(), "autoincrement" | "uuid" | "uuidv7")
        )
    } else {
        false
    }
}
