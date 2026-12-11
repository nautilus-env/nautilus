//! Per-field metadata: name maps, column markers and decoding hints.

use std::collections::HashMap;

use nautilus_core::{ColumnMarker, ColumnRef};
use nautilus_schema::ast::StorageStrategy;
use nautilus_schema::ir::{CompositeTypeIr, FieldIr, ModelIr, ResolvedFieldType, ScalarType};

use crate::conversion::ValueHint;
use crate::filter::{FieldTypeMap, FilterFieldType, OmitMap};

#[derive(Debug, Clone)]
pub(crate) struct ScalarFieldMetadata {
    logical_name: String,
    db_name: String,
    marker: ColumnMarker,
    hint: Option<ValueHint>,
    omitted: bool,
}

impl ScalarFieldMetadata {
    /// Describe every scalar field of `model` in declaration order.
    pub(crate) fn collect(
        model: &ModelIr,
        composite_types: &HashMap<String, CompositeTypeIr>,
        native_composites: bool,
    ) -> Vec<Self> {
        model
            .scalar_fields()
            .map(|field| Self {
                logical_name: field.logical_name.clone(),
                db_name: field.db_name.clone(),
                marker: ColumnMarker::new(&model.db_name, &field.db_name),
                hint: field_value_hint(field, composite_types, native_composites),
                omitted: field.is_omitted,
            })
            .collect()
    }

    pub(crate) fn logical_name(&self) -> &str {
        &self.logical_name
    }

    pub(crate) fn db_name(&self) -> &str {
        &self.db_name
    }

    pub(crate) fn marker(&self) -> &ColumnMarker {
        &self.marker
    }

    pub(crate) fn hint(&self) -> Option<ValueHint> {
        self.hint.clone()
    }

    /// Whether the schema marks the field `@omit`.
    pub(crate) fn is_omitted(&self) -> bool {
        self.omitted
    }

    /// Whether a result asked for with `omit` leaves the field out: the
    /// query's choice, by field or column name, or else the schema's `@omit`.
    pub(crate) fn is_left_out(&self, omit: &OmitMap) -> bool {
        omit.get(&self.logical_name)
            .or_else(|| omit.get(&self.db_name))
            .copied()
            .unwrap_or(self.omitted)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct PrimaryKeyFieldMetadata {
    logical_name: String,
    db_name: String,
    column: ColumnRef,
}

impl PrimaryKeyFieldMetadata {
    /// Describe the primary-key fields of `model`, in key order, skipping any
    /// key part that has no scalar field backing it.
    pub(crate) fn collect(model: &ModelIr, scalar_fields: &[ScalarFieldMetadata]) -> Vec<Self> {
        model
            .primary_key
            .fields()
            .into_iter()
            .filter_map(|logical_name| {
                scalar_fields
                    .iter()
                    .find(|field| field.logical_name() == logical_name)
                    .map(|field| Self {
                        logical_name: field.logical_name.clone(),
                        db_name: field.db_name.clone(),
                        column: ColumnRef::qualified(&model.db_name, field.db_name()),
                    })
            })
            .collect()
    }

    pub(crate) fn logical_name(&self) -> &str {
        &self.logical_name
    }

    pub(crate) fn db_name(&self) -> &str {
        &self.db_name
    }

    /// The key column, qualified by the model's table.
    pub(crate) fn column(&self) -> &ColumnRef {
        &self.column
    }
}

pub(crate) fn build_field_type_map(model: &ModelIr) -> FieldTypeMap {
    let mut fields = FieldTypeMap::new();
    for field in model.scalar_fields() {
        let metadata = FilterFieldType {
            field_type: field.field_type.clone(),
            is_array: field.is_array,
            stored_as_json: field.is_array && field.storage_strategy == Some(StorageStrategy::Json),
        };
        if field.db_name != field.logical_name {
            fields
                .entry(field.db_name.clone())
                .or_insert_with(|| metadata.clone());
        }
        fields.insert(field.logical_name.clone(), metadata);
    }
    fields
}

pub(crate) fn build_logical_to_db_map(model: &ModelIr) -> HashMap<String, String> {
    let mut columns = HashMap::new();
    for field in model.scalar_fields() {
        columns.insert(field.logical_name.clone(), field.db_name.clone());
        if field.db_name != field.logical_name {
            columns
                .entry(field.db_name.clone())
                .or_insert_with(|| field.db_name.clone());
        }
    }
    columns
}

pub(crate) fn resolve_scalar_field<'a>(model: &'a ModelIr, name: &str) -> Option<&'a FieldIr> {
    model
        .find_field(name)
        .filter(|field| !matches!(field.field_type, ResolvedFieldType::Relation(_)))
        .or_else(|| model.scalar_fields().find(|field| field.db_name == name))
}

pub(crate) fn build_db_to_logical_map(model: &ModelIr) -> HashMap<String, String> {
    model
        .scalar_fields()
        .map(|field| (field.db_name.clone(), field.logical_name.clone()))
        .collect()
}

pub(crate) fn field_value_hint(
    field: &FieldIr,
    composite_types: &HashMap<String, CompositeTypeIr>,
    native_composites: bool,
) -> Option<ValueHint> {
    type_value_hint(
        &field.field_type,
        field.is_array,
        field.storage_strategy == Some(StorageStrategy::Json),
        composite_types,
        native_composites,
    )
}

/// The hint that decodes a value of `field_type`, a list of it when
/// `is_array`; `stored_as_json` for a field whose list or composite the
/// column holds as JSON.
pub(crate) fn type_value_hint(
    field_type: &ResolvedFieldType,
    is_array: bool,
    stored_as_json: bool,
    composite_types: &HashMap<String, CompositeTypeIr>,
    native_composites: bool,
) -> Option<ValueHint> {
    let json_list = is_array && stored_as_json;
    if let ResolvedFieldType::Enum {
        db_name,
        variant_mappings,
        ..
    } = field_type
        && !variant_mappings.is_empty()
    {
        return Some(ValueHint::MappedEnum {
            type_name: db_name.as_str().into(),
            mappings: variant_mappings.clone(),
            json_list,
        });
    }
    if json_list {
        return Some(ValueHint::Json);
    }

    match field_type {
        ResolvedFieldType::Scalar(ScalarType::Boolean) if !is_array => Some(ValueHint::Bool),
        ResolvedFieldType::Scalar(ScalarType::Decimal { .. }) => Some(ValueHint::Decimal),
        ResolvedFieldType::Scalar(ScalarType::DateTime) => Some(ValueHint::DateTime),
        ResolvedFieldType::Scalar(ScalarType::DateTimeTz) => Some(ValueHint::DateTimeTz),
        ResolvedFieldType::Scalar(ScalarType::Date) => Some(ValueHint::Date),
        ResolvedFieldType::Scalar(ScalarType::Time) => Some(ValueHint::Time),
        ResolvedFieldType::Scalar(ScalarType::Interval) => Some(ValueHint::Interval),
        ResolvedFieldType::Scalar(ScalarType::Float4) => Some(ValueHint::Float4),
        ResolvedFieldType::Scalar(ScalarType::Json | ScalarType::Jsonb) => Some(ValueHint::Json),
        ResolvedFieldType::Scalar(ScalarType::Uuid) => Some(ValueHint::Uuid),
        ResolvedFieldType::Scalar(ScalarType::Geometry) => Some(ValueHint::Geometry),
        ResolvedFieldType::Scalar(ScalarType::Geography) => Some(ValueHint::Geography),
        // Native PostgreSQL composites arrive as record literals; JSON-stored
        // composites round-trip as ordinary JSON.
        ResolvedFieldType::CompositeType { type_name, .. }
            if native_composites && !stored_as_json =>
        {
            composite_types
                .get(type_name)
                .map(|composite| ValueHint::Composite(std::sync::Arc::new(composite.clone())))
        }
        ResolvedFieldType::CompositeType { .. } if stored_as_json => Some(ValueHint::Json),
        _ => None,
    }
}
