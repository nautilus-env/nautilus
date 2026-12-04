//! JavaScript model fields, write inputs, filters and aggregate types.

use crate::extension_types::{ExtensionRegistry, ExtensionType};
use crate::js::type_mapper::{
    get_base_ts_type, get_filter_operators_for_field, get_ts_default_value, scalar_to_ts_type,
};
use crate::model_view::ModelView;
use nautilus_schema::ir::{FieldIr, ResolvedFieldType, ScalarType, SchemaIr};
use serde::Serialize;

use super::types::{
    exact_input_ts_type, exact_output_ts_type, input_base_ts_type, output_base_ts_type,
};

#[derive(Debug, Clone, Serialize)]
pub(super) struct JsFieldContext {
    /// Logical JS field name (camelCase, same as schema logical name).
    pub(super) name: String,
    /// Logical name from the schema IR (may differ from `name` after `@map`).
    pub(super) logical_name: String,
    /// Database column name.
    pub(super) db_name: String,
    pub(super) input_name: String,
    /// Full TypeScript type, e.g. `string | null`, `number[]`.
    pub(super) ts_type: String,
    pub(super) input_ts_type: String,
    /// Inner base type without wrappers, e.g. `string`, `number`, `Date`.
    pub(super) base_type: String,
    pub(super) raw_base_type: String,
    pub(super) extension_coercer: String,
    pub(super) extension_input_serializer: String,
    /// `Float` or `Float4`, whose NaN and infinities arrive as text.
    pub(super) is_float: bool,
    pub(super) is_optional: bool,
    pub(super) is_array: bool,
    pub(super) is_enum: bool,
    pub(super) has_default: bool,
    pub(super) default: String,
    pub(super) is_pk: bool,
    /// `true` for an `@omit` field, which a model carries only when the
    /// query brings it back.
    pub(super) is_omitted: bool,
    pub(super) doc_comment: String,
    pub(super) index: usize,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct JsFilterOperatorContext {
    suffix: String,
    ts_type: String,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct JsWhereInputFieldContext {
    name: String,
    /// Base TS type used by the template to pick the right filter interface.
    base_type: String,
    ts_type: String,
    where_ts_type: String,
    is_nullable: bool,
    is_vector: bool,
    /// `EnumFilter<…>` of the field's enum, empty for a field that is not a
    /// single enum value.
    enum_filter: String,
    operators: Vec<JsFilterOperatorContext>,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct JsCreateInputFieldContext {
    name: String,
    ts_type: String,
    is_required: bool,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct JsUpdateInputFieldContext {
    name: String,
    ts_type: String,
    /// The `T | { increment: T, … }` union a numeric column accepts, empty for
    /// a column whose type cannot take arithmetic.
    operator_ts_type: String,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct JsOrderByFieldContext {
    name: String,
    is_dotted: bool,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct JsAggregateFieldContext {
    name: String,
    ts_type: String,
}

/// The per-field template contexts a model needs, collected in a single pass
/// over the shared [`ModelView`].
#[derive(Default)]
pub(super) struct JsFieldSets {
    pub(super) scalar: Vec<JsFieldContext>,
    pub(super) where_input: Vec<JsWhereInputFieldContext>,
    pub(super) create_input: Vec<JsCreateInputFieldContext>,
    pub(super) update_input: Vec<JsUpdateInputFieldContext>,
    pub(super) order_by: Vec<JsOrderByFieldContext>,
    pub(super) numeric: Vec<JsAggregateFieldContext>,
    pub(super) min_max: Vec<JsAggregateFieldContext>,
}

pub(super) fn build_scalar_fields(
    view: &ModelView<'_>,
    ir: &SchemaIr,
    extensions: &ExtensionRegistry,
) -> JsFieldSets {
    let mut sets = JsFieldSets::default();

    for scalar in &view.scalars {
        let field = scalar.field;
        let extension_type = scalar.extension_type;

        let base_type = output_base_ts_type(field, &ir.enums, extensions);
        let ts_type = exact_output_ts_type(field, base_type.clone());
        let input_element_type = input_base_ts_type(field, extensions);
        let list_element_type = scalar
            .takes_list_filters()
            .then(|| input_element_type.clone());
        let input_ts_type = exact_input_ts_type(field, input_element_type);
        let raw_base_type = get_base_ts_type(field, &ir.enums);
        let auto_generated = scalar.is_generated_on_insert();
        let default_val = get_ts_default_value(field);

        sets.scalar.push(JsFieldContext {
            name: field.logical_name.clone(),
            logical_name: field.logical_name.clone(),
            db_name: field.db_name.clone(),
            input_name: scalar.input_name.to_string(),
            ts_type: ts_type.clone(),
            input_ts_type: input_ts_type.clone(),
            base_type: base_type.clone(),
            raw_base_type: raw_base_type.clone(),
            extension_coercer: extension_wire_adapter(field, extension_type, WireAdapter::From),
            extension_input_serializer: extension_wire_adapter(
                field,
                extension_type,
                WireAdapter::ToInput,
            ),
            is_float: matches!(
                field.field_type,
                ResolvedFieldType::Scalar(ScalarType::Float | ScalarType::Float4)
            ),
            is_optional: !field.is_required,
            is_array: field.is_array,
            is_enum: scalar.is_enum(),
            has_default: default_val.is_some(),
            default: default_val.unwrap_or_default(),
            is_pk: scalar.is_pk,
            is_omitted: field.is_omitted,
            doc_comment: scalar.doc_comment.clone(),
            index: scalar.index,
        });

        if !field.is_array {
            sets.where_input.push(where_input_field(
                field,
                ir,
                extension_type,
                &raw_base_type,
                &ts_type,
            ));
        } else if let Some(element) = &list_element_type {
            sets.where_input.push(JsWhereInputFieldContext {
                name: field.logical_name.clone(),
                base_type: raw_base_type.clone(),
                ts_type: ts_type.clone(),
                where_ts_type: format!("ListFilter<{element}>"),
                is_nullable: false,
                is_vector: false,
                enum_filter: String::new(),
                operators: Vec::new(),
            });
        }

        if !auto_generated {
            sets.create_input.push(JsCreateInputFieldContext {
                name: field.logical_name.clone(),
                ts_type: input_ts_type.clone(),
                is_required: scalar.requires_create_value(),
            });
        }

        let is_auto_pk = auto_generated
            && scalar.is_pk
            && matches!(
                field.field_type,
                ResolvedFieldType::Scalar(ScalarType::Int | ScalarType::BigInt)
            );
        if !is_auto_pk {
            let list_operators = list_element_type
                .as_ref()
                .map(|element| format!("ListUpdate<{element}>"));
            let operator_ts_type = scalar
                .numeric_scalar()
                .map(|scalar_type| {
                    let operand = scalar_to_ts_type(scalar_type);
                    format!(
                        "{{ set?: {operand}; increment?: {operand}; decrement?: {operand};                          multiply?: {operand}; divide?: {operand} }}"
                    )
                })
                .or(list_operators)
                .unwrap_or_default();
            sets.update_input.push(JsUpdateInputFieldContext {
                name: field.logical_name.clone(),
                ts_type: input_ts_type,
                operator_ts_type,
            });
        }

        if let Some(scalar_type) = scalar.numeric_scalar() {
            sets.numeric.push(JsAggregateFieldContext {
                name: field.logical_name.clone(),
                ts_type: scalar_to_ts_type(scalar_type).to_string(),
            });
        }

        if scalar.is_orderable() {
            sets.order_by.push(JsOrderByFieldContext {
                name: field.logical_name.clone(),
                is_dotted: false,
            });
        }
        if scalar.has_min_and_max() {
            sets.min_max.push(JsAggregateFieldContext {
                name: field.logical_name.clone(),
                ts_type: base_type,
            });
        }
    }

    sets.order_by.extend(
        view.dotted_order_by
            .iter()
            .map(|dotted| JsOrderByFieldContext {
                name: dotted.path(),
                is_dotted: true,
            }),
    );
    sets
}

enum WireAdapter {
    From,
    ToInput,
}

/// The JavaScript expression that converts a field between its wire form and
/// its extension type, mapping over the elements of an array field.
fn extension_wire_adapter(
    field: &FieldIr,
    extension_type: Option<ExtensionType>,
    adapter: WireAdapter,
) -> String {
    let Some(ty) = extension_type else {
        return String::new();
    };
    let method = match adapter {
        WireAdapter::From => "from",
        WireAdapter::ToInput => "toWireInput",
    };
    if field.is_array && matches!(adapter, WireAdapter::ToInput) {
        // A list's input is also an update operator's operand or the element
        // of `has`.
        format!(
            "(value) => _serializeListInput(value, item => {}.{}(item))",
            ty.type_name, method
        )
    } else if field.is_array {
        format!(
            "(value) => Array.isArray(value) ? value.map(item => {}.{}(item)) : value",
            ty.type_name, method
        )
    } else {
        format!("{}.{}", ty.type_name, method)
    }
}

/// The where-input type of a scalar whose TypeScript type alone does not pick
/// its filter: XML takes only null checks, a date or a time of day is text
/// compared in order, and a network address is text compared for equality.
fn scalar_where_ts_type(field: &FieldIr, is_nullable: bool) -> Option<String> {
    let null = if is_nullable { " | null" } else { "" };
    match field.field_type {
        ResolvedFieldType::Scalar(ScalarType::BigInt) => Some(format!(
            "number | bigint{null} | ComparableFilter<number | bigint>"
        )),
        ResolvedFieldType::Scalar(ScalarType::Xml) => Some("NullFilter".to_string()),
        ResolvedFieldType::Scalar(ScalarType::Date | ScalarType::Time) => {
            Some(format!("string{null} | ComparableFilter<string>"))
        }
        ResolvedFieldType::Scalar(ScalarType::Interval) => Some(format!(
            "Interval | string{null} | ComparableFilter<Interval | string>"
        )),
        ResolvedFieldType::Scalar(ScalarType::Inet | ScalarType::Cidr | ScalarType::Uuid) => {
            Some(format!("string{null} | EqualityFilter<string>"))
        }
        ResolvedFieldType::Scalar(ScalarType::Decimal { .. }) => {
            Some(format!("string{null} | ComparableFilter<string>"))
        }
        ResolvedFieldType::Scalar(ScalarType::Ltree) => Some(format!("string{null} | LtreeFilter")),
        ResolvedFieldType::Scalar(ScalarType::Geometry | ScalarType::Geography) => {
            Some(format!("string{null} | ScalarEqualityFilter<string>"))
        }
        _ => None,
    }
}

fn where_input_field(
    field: &FieldIr,
    ir: &SchemaIr,
    extension_type: Option<ExtensionType>,
    raw_base_type: &str,
    ts_type: &str,
) -> JsWhereInputFieldContext {
    let is_nullable = !field.is_required && !field.is_array;
    JsWhereInputFieldContext {
        name: field.logical_name.clone(),
        base_type: raw_base_type.to_string(),
        ts_type: ts_type.to_string(),
        where_ts_type: extension_type
            .map(|ty| {
                let type_expr = ty.ts_filter_input();
                if is_nullable {
                    format!("{type_expr} | null")
                } else {
                    type_expr
                }
            })
            .or_else(|| scalar_where_ts_type(field, is_nullable))
            .unwrap_or_default(),
        is_nullable,
        is_vector: field.is_vector(),
        enum_filter: match &field.field_type {
            ResolvedFieldType::Enum { enum_name, .. }
                if !field.is_array && ir.enums.contains_key(enum_name) =>
            {
                format!("EnumFilter<{enum_name}>")
            }
            _ => String::new(),
        },
        operators: get_filter_operators_for_field(field, &ir.enums)
            .into_iter()
            .map(|op| JsFilterOperatorContext {
                suffix: op.suffix,
                ts_type: op.type_name,
            })
            .collect(),
    }
}
