//! `orderBy` target resolution.
//!
//! An `orderBy` entry names either a column of the model or a single path into
//! a composite field. Both spellings resolve here, so the planner only has to
//! place the resulting term and pick its direction. An enum sorts by
//! declaration on every provider, see [`EnumOrder`].

use std::collections::HashMap;

use nautilus_core::{Expr, JsonPathCast};
use nautilus_protocol::ProtocolError;
use nautilus_schema::ir::{CompositeFieldIr, ModelIr, ResolvedFieldType, ScalarType};

use crate::filter::EnumOrder;
use crate::state::EngineState;

pub(super) enum ResolvedOrderTarget {
    Column(String),
    Expr(Expr),
}

fn is_orderable_nested_field(field: &CompositeFieldIr) -> bool {
    if field.is_array {
        return false;
    }

    match &field.field_type {
        ResolvedFieldType::Enum { .. } => true,
        ResolvedFieldType::Scalar(
            ScalarType::Boolean
            | ScalarType::Json
            | ScalarType::Jsonb
            | ScalarType::Hstore
            | ScalarType::Geometry
            | ScalarType::Geography
            | ScalarType::Vector { .. }
            | ScalarType::Bytes,
        ) => false,
        ResolvedFieldType::Scalar(_) => true,
        ResolvedFieldType::CompositeType { .. } | ResolvedFieldType::Relation(_) => false,
    }
}

fn json_cast_for_nested_field(field: &CompositeFieldIr) -> JsonPathCast {
    match &field.field_type {
        ResolvedFieldType::Scalar(ScalarType::Int | ScalarType::BigInt | ScalarType::SmallInt) => {
            JsonPathCast::Signed
        }
        ResolvedFieldType::Scalar(ScalarType::Float | ScalarType::Float4) => JsonPathCast::Double,
        ResolvedFieldType::Scalar(ScalarType::Decimal { .. }) => JsonPathCast::Decimal,
        _ => JsonPathCast::None,
    }
}

/// The term that sorts the column of `model`'s field `field`: the column
/// itself, or the rank of an enum the dialect does not order by declaration.
pub(super) fn column_order_target(
    state: &EngineState,
    model: &ModelIr,
    logical_to_db: &HashMap<String, String>,
    field: &str,
) -> ResolvedOrderTarget {
    let db_col = logical_to_db
        .get(field)
        .cloned()
        .unwrap_or_else(|| field.to_string());
    let enum_order = EnumOrder::of(state.dialect());
    match crate::metadata::resolve_scalar_field(model, field)
        .filter(|found| !found.is_array && enum_order.ranks(&found.field_type))
    {
        Some(found) => ResolvedOrderTarget::Expr(enum_order.sort_key(
            &found.field_type,
            Expr::qualified_column(&model.db_name, db_col),
        )),
        None => ResolvedOrderTarget::Column(db_col),
    }
}

pub(super) fn resolve_order_target(
    state: &EngineState,
    model: &ModelIr,
    logical_to_db: &HashMap<String, String>,
    field_path: &str,
) -> Result<ResolvedOrderTarget, ProtocolError> {
    let Some((parent_name, nested_name)) = field_path.split_once('.') else {
        if crate::metadata::resolve_scalar_field(model, field_path).is_some_and(|field| {
            matches!(field.field_type, ResolvedFieldType::CompositeType { .. })
        }) {
            return Err(ProtocolError::InvalidFilter(format!(
                "Composite field '{}' cannot be ordered directly; use '{}.<field>'",
                field_path, field_path
            )));
        }

        return Ok(column_order_target(state, model, logical_to_db, field_path));
    };

    let parent_field =
        crate::metadata::resolve_scalar_field(model, parent_name).ok_or_else(|| {
            ProtocolError::InvalidFilter(format!("Unknown orderBy field '{}'", parent_name))
        })?;

    if parent_field.is_array {
        return Err(ProtocolError::InvalidFilter(format!(
            "Composite array field '{}' cannot be used with orderBy path '{}'",
            parent_name, field_path
        )));
    }

    let ResolvedFieldType::CompositeType { type_name, .. } = &parent_field.field_type else {
        return Err(ProtocolError::InvalidFilter(format!(
            "orderBy path '{}' starts with non-composite field '{}'",
            field_path, parent_name
        )));
    };

    let composite = state
        .schema()
        .get_composite_type(type_name)
        .ok_or_else(|| {
            ProtocolError::QueryPlanning(format!(
                "Composite type '{}' not found while resolving orderBy '{}'",
                type_name, field_path
            ))
        })?;

    let nested_field = composite
        .fields
        .iter()
        .find(|field| field.logical_name == nested_name || field.db_name == nested_name)
        .ok_or_else(|| {
            ProtocolError::InvalidFilter(format!(
                "Unknown orderBy composite field '{}.{}'",
                parent_name, nested_name
            ))
        })?;

    if !is_orderable_nested_field(nested_field) {
        return Err(ProtocolError::InvalidFilter(format!(
            "Field '{}' cannot be used with classic orderBy because it is not orderable",
            field_path
        )));
    }

    Ok(ResolvedOrderTarget::Expr(
        EnumOrder::of(state.dialect()).json_sort_key(
            &nested_field.field_type,
            Expr::composite_field(
                model.db_name.clone(),
                parent_field.db_name.clone(),
                nested_field.db_name.clone(),
                nested_field.logical_name.clone(),
                json_cast_for_nested_field(nested_field),
            ),
        ),
    ))
}
