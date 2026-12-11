//! Python model fields, write inputs, filters and aggregate types.

use crate::extension_types::{ExtensionRegistry, ExtensionType, ExtensionWireKind};
use crate::model_view::{FieldView, ModelView};
use crate::python::type_mapper::{
    get_base_python_type, get_default_value, get_filter_operators_for_field,
};
use heck::ToSnakeCase;
use nautilus_schema::ir::{ResolvedFieldType, ScalarType, SchemaIr};
use serde::Serialize;

use super::types::{
    add_none_to_python_union, exact_input_python_type, exact_output_python_type,
    input_base_python_type, output_base_python_type,
};

/// Python field types, model defaults and wire conversion expressions.
#[derive(Debug, Clone, Serialize)]
pub(super) struct PythonFieldContext {
    pub(super) name: String,
    pub(super) logical_name: String,
    pub(super) db_name: String,
    pub(super) input_name: String,
    pub(super) python_type: String,
    pub(super) input_python_type: String,
    pub(super) model_python_type: String,
    pub(super) base_type: String,
    pub(super) raw_base_type: String,
    pub(super) extension_coercer: String,
    /// The Python expression that decodes the field's wire value, empty when
    /// the JSON value is already the field's value.
    pub(super) wire_coercer: String,
    pub(super) extension_input_serializer: String,
    pub(super) is_optional: bool,
    pub(super) is_array: bool,
    pub(super) is_enum: bool,
    pub(super) has_default: bool,
    pub(super) default: String,
    pub(super) model_has_default: bool,
    pub(super) model_default: String,
    pub(super) is_pk: bool,
    /// `true` for an `@omit` field: results leave it out unless a query
    /// brings it back, so the model reads it as `None`.
    pub(super) is_omitted: bool,
    pub(super) doc_comment: String,
    pub(super) index: usize,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct FilterOperatorContext {
    suffix: String,
    python_type: String,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct WhereInputFieldContext {
    name: String,
    python_type: String,
    where_python_type: String,
    is_nullable: bool,
    is_vector: bool,
    /// Name of the filter `TypedDict` of the field's enum, empty for a field
    /// that is not a single enum value.
    enum_filter: String,
    operators: Vec<FilterOperatorContext>,
}

/// The filter and update `TypedDict`s generated for one element type of a
/// model's list fields.
#[derive(Debug, Clone, Serialize)]
pub(super) struct ListTypesContext {
    filter_name: String,
    update_name: String,
    element_type: String,
}

/// The filter `TypedDict` generated for one enum a model's fields use.
#[derive(Debug, Clone, Serialize)]
pub(super) struct EnumFilterContext {
    name: String,
    enum_name: String,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct CreateInputFieldContext {
    name: String,
    python_type: String,
    is_required: bool,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct UpdateInputFieldContext {
    name: String,
    python_type: String,
    /// Name of the operator `TypedDict` a numeric column also accepts, empty
    /// for a column whose type cannot take arithmetic.
    operator_type: String,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct OrderByFieldContext {
    name: String,
    is_dotted: bool,
}

/// Context for a scalar field used in aggregate input types (avg/sum/min/max).
#[derive(Debug, Clone, Serialize)]
pub(super) struct AggregateFieldContext {
    name: String,
    python_type: String,
}

/// The per-field template contexts and import flags a model needs, collected in
/// a single pass over its scalar fields.
#[derive(Default)]
pub(super) struct PythonFieldSets {
    pub(super) scalar: Vec<PythonFieldContext>,
    pub(super) create: Vec<PythonFieldContext>,
    pub(super) where_input: Vec<WhereInputFieldContext>,
    pub(super) create_input: Vec<CreateInputFieldContext>,
    pub(super) update_input: Vec<UpdateInputFieldContext>,
    pub(super) order_by: Vec<OrderByFieldContext>,
    pub(super) numeric: Vec<AggregateFieldContext>,
    pub(super) min_max: Vec<AggregateFieldContext>,
    /// One entry per element type of the list fields that take the list
    /// filters, in field order.
    pub(super) list_types: Vec<ListTypesContext>,
    pub(super) has_float: bool,
    pub(super) has_datetime: bool,
    pub(super) has_date: bool,
    pub(super) has_time: bool,
    pub(super) has_interval: bool,
    pub(super) has_inet: bool,
    pub(super) has_cidr: bool,
    pub(super) has_uuid: bool,
    pub(super) has_decimal: bool,
    pub(super) has_bytes: bool,
    pub(super) has_dict: bool,
}

/// The operator `TypedDict` that accompanies a numeric column's own type.
fn numeric_operator_type_name(base_python_type: &str) -> String {
    match base_python_type {
        "int" => "IntFieldUpdate".to_string(),
        "float" => "FloatFieldUpdate".to_string(),
        "Decimal" => "DecimalFieldUpdate".to_string(),
        _ => String::new(),
    }
}

/// The name the list `TypedDict`s of a field's element type start with, or
/// `None` for a list whose elements the list filters cannot compare.
///
/// Named after the element's scalar, and `Enum` + the enum's name for an
/// enum, as [`enum_filter_type_name`] does; the types that share a Python
/// element type share a name.
fn list_type_label(field: &nautilus_schema::ir::FieldIr) -> Option<String> {
    let label = match &field.field_type {
        ResolvedFieldType::Enum { enum_name, .. } => return Some(format!("Enum{enum_name}")),
        ResolvedFieldType::Scalar(scalar) if scalar.compares_list_elements() => match scalar {
            ScalarType::String | ScalarType::Char { .. } | ScalarType::VarChar { .. } => "String",
            ScalarType::Int | ScalarType::BigInt | ScalarType::SmallInt => "Int",
            ScalarType::Float | ScalarType::Float4 => "Float",
            ScalarType::Decimal { .. } => "Decimal",
            ScalarType::Boolean => "Bool",
            ScalarType::DateTime | ScalarType::DateTimeTz => "DateTime",
            ScalarType::Date => "Date",
            ScalarType::Time => "Time",
            ScalarType::Interval => "Interval",
            ScalarType::Uuid => "Uuid",
            ScalarType::Inet => "Inet",
            ScalarType::Cidr => "Cidr",
            ScalarType::Citext => "Citext",
            ScalarType::Ltree => "Ltree",
            _ => return None,
        },
        _ => return None,
    };
    Some(label.to_string())
}

/// The list `TypedDict`s of `field`, added to `list_types` the first time its
/// element type appears; `None` for a list the list filters cannot compare.
fn list_types_of(
    field: &nautilus_schema::ir::FieldIr,
    element_type: &str,
    list_types: &mut Vec<ListTypesContext>,
) -> Option<ListTypesContext> {
    let label = list_type_label(field)?;
    let filter_name = format!("{label}ListFilter");
    if let Some(existing) = list_types
        .iter()
        .find(|types| types.filter_name == filter_name)
    {
        return Some(existing.clone());
    }
    let types = ListTypesContext {
        filter_name,
        update_name: format!("{label}ListUpdate"),
        element_type: element_type.to_string(),
    };
    list_types.push(types.clone());
    Some(types)
}

/// The filter `TypedDict` of an enum.
///
/// Prefixed with `Enum`, as Prisma does, so that an enum named like a scalar
/// filter (`Bool`, `Json`) does not redefine `BoolFilter` or `JsonFilter` in
/// the same module.
fn enum_filter_type_name(enum_name: &str) -> String {
    format!("Enum{enum_name}Filter")
}

/// One filter `TypedDict` for each enum the model's fields use.
pub(super) fn build_enum_filters(enum_names: &[String]) -> Vec<EnumFilterContext> {
    enum_names
        .iter()
        .map(|enum_name| EnumFilterContext {
            name: enum_filter_type_name(enum_name),
            enum_name: enum_name.clone(),
        })
        .collect()
}

pub(super) fn build_scalar_fields(
    view: &ModelView<'_>,
    ir: &SchemaIr,
    extensions: &ExtensionRegistry,
) -> PythonFieldSets {
    let mut sets = PythonFieldSets::default();

    for scalar in &view.scalars {
        let field = scalar.field;
        let extension_type = scalar.extension_type;

        if let ResolvedFieldType::Scalar(scalar_type) = &field.field_type {
            match scalar_type {
                ScalarType::Float | ScalarType::Float4 => sets.has_float = true,
                ScalarType::DateTime | ScalarType::DateTimeTz => sets.has_datetime = true,
                ScalarType::Date => sets.has_date = true,
                ScalarType::Time => sets.has_time = true,
                ScalarType::Interval => sets.has_interval = true,
                ScalarType::Inet => sets.has_inet = true,
                ScalarType::Cidr => sets.has_cidr = true,
                ScalarType::Uuid => sets.has_uuid = true,
                ScalarType::Decimal { .. } => sets.has_decimal = true,
                ScalarType::Bytes => sets.has_bytes = true,
                ScalarType::Json | ScalarType::Jsonb | ScalarType::Hstore => sets.has_dict = true,
                _ => {}
            }
        }
        if extension_type.is_some_and(|ty| ty.wire_kind == ExtensionWireKind::Hstore) {
            sets.has_dict = true;
        }

        let input_element_type = input_base_python_type(field, &ir.enums, extensions);
        let list_types = if field.is_array {
            list_types_of(field, &input_element_type, &mut sets.list_types)
        } else {
            None
        };
        let input_python_type = exact_input_python_type(field, input_element_type);
        let base_python_type = get_base_python_type(field, &ir.enums);

        let field_ctx = scalar_field_context(view.logical_name(), scalar, ir, extensions);
        sets.create.push(field_ctx.clone());
        sets.scalar.push(field_ctx);

        if !field.is_array {
            sets.where_input.push(where_input_field(
                field,
                ir,
                extension_type,
                &base_python_type,
            ));
        } else if let Some(types) = &list_types {
            sets.where_input.push(list_where_input_field(field, types));
        }

        sets.create_input.push(CreateInputFieldContext {
            name: field.logical_name.clone(),
            python_type: input_python_type.clone(),
            is_required: scalar.requires_create_value(),
        });

        let is_auto_pk = scalar.is_generated_on_insert() && scalar.is_pk;
        if !is_auto_pk {
            let operator_type = match (&list_types, scalar.numeric_scalar()) {
                (Some(types), _) => types.update_name.clone(),
                (None, Some(_)) => numeric_operator_type_name(&base_python_type),
                (None, None) => String::new(),
            };
            sets.update_input.push(UpdateInputFieldContext {
                name: field.logical_name.clone(),
                python_type: input_python_type,
                operator_type,
            });
        }

        if scalar.numeric_scalar().is_some() {
            sets.numeric.push(AggregateFieldContext {
                name: field.logical_name.clone(),
                python_type: base_python_type.clone(),
            });
        }

        if scalar.is_orderable() {
            sets.order_by.push(OrderByFieldContext {
                name: field.logical_name.clone(),
                is_dotted: false,
            });
        }
        if scalar.has_min_and_max() {
            sets.min_max.push(AggregateFieldContext {
                name: field.logical_name.clone(),
                python_type: base_python_type,
            });
        }
    }

    sets.order_by.extend(
        view.dotted_order_by
            .iter()
            .map(|dotted| OrderByFieldContext {
                name: dotted.path(),
                is_dotted: true,
            }),
    );
    sets
}

fn scalar_field_context(
    model_name: &str,
    scalar: &FieldView<'_>,
    ir: &SchemaIr,
    extensions: &ExtensionRegistry,
) -> PythonFieldContext {
    let field = scalar.field;
    let extension_type = scalar.extension_type;
    let output_base_type = output_base_python_type(field, &ir.enums, extensions);
    let python_type = exact_output_python_type(field, output_base_type.clone());
    let input_python_type =
        exact_input_python_type(field, input_base_python_type(field, &ir.enums, extensions));
    let raw_base_type = match &field.field_type {
        ResolvedFieldType::Scalar(s) => {
            crate::python::type_mapper::scalar_to_python_type(s).to_string()
        }
        ResolvedFieldType::Enum { enum_name, .. } => enum_name.clone(),
        _ => "Any".to_string(),
    };

    let mut default_val = get_default_value(field);
    if let Some(ref def) = default_val
        && let ResolvedFieldType::Enum { enum_name, .. } = &field.field_type
        && !def.contains('.')
        && !def.contains('(')
        && def != "None"
    {
        default_val = Some(format!("{}.{}", enum_name, def));
    }

    let model_python_type = if field.is_omitted && (field.is_required || field.is_array) {
        add_none_to_python_union(python_type.clone())
    } else {
        python_type.clone()
    };
    let (model_has_default, model_default) = if field.is_omitted {
        (true, "None".to_string())
    } else if field.is_array {
        (true, "Field(default_factory=list)".to_string())
    } else if !field.is_required {
        (true, "None".to_string())
    } else {
        (false, String::new())
    };

    let name = crate::names::python_ident(&field.logical_name.to_snake_case());
    let extension_coercer = extension_wire_adapter(field, extension_type, "from_wire");
    let wire_coercer = wire_coercer(
        scalar.is_enum(),
        field.is_array,
        &output_base_type,
        &extension_coercer,
        &format!("{model_name}.{name}"),
    );

    PythonFieldContext {
        name,
        logical_name: field.logical_name.clone(),
        db_name: field.db_name.clone(),
        input_name: scalar.input_name.to_string(),
        model_python_type,
        python_type,
        input_python_type,
        base_type: output_base_type,
        raw_base_type,
        extension_coercer,
        wire_coercer,
        extension_input_serializer: extension_input_serializer(field, extension_type),
        is_optional: !field.is_required,
        is_array: field.is_array,
        is_enum: scalar.is_enum(),
        model_has_default,
        model_default,
        is_pk: scalar.is_pk,
        is_omitted: field.is_omitted,
        doc_comment: scalar.doc_comment.clone(),
        has_default: default_val.is_some(),
        default: default_val.unwrap_or_default(),
        index: scalar.index,
    }
}

/// The Python expression that decodes a field's wire value: the types JSON
/// cannot carry (enums, dates, decimals, bytes, …), the float tokens of NaN
/// and the infinities, and extension types.
///
/// Empty for a value JSON already carries as it is (text, integers, JSON
/// documents), which the generated models take without conversion. A date
/// Python has no value for names `field` in its error.
pub(super) fn wire_coercer(
    is_enum: bool,
    is_array: bool,
    base_type: &str,
    extension_coercer: &str,
    field: &str,
) -> String {
    if is_enum {
        return if is_array {
            format!("lambda v: [{base_type}(item) for item in v] if isinstance(v, list) else v")
        } else {
            base_type.to_string()
        };
    }
    if !extension_coercer.is_empty() {
        return extension_coercer.to_string();
    }
    let coercer = match base_type {
        "datetime" => "_coerce_datetime_value",
        "Date" => "_coerce_date_value",
        _ => "",
    };
    if !coercer.is_empty() {
        return format!("_named_decoder({coercer}, {field:?})");
    }
    let coercer = match base_type {
        "bool" => "_coerce_boolean_value",
        "float" => "_coerce_float_value",
        "bytes" => "_coerce_bytes_value",
        "Decimal" => "_coerce_decimal_value",
        "UUID" => "_coerce_uuid_value",
        "Time" => "_coerce_time_value",
        "Interval" => "_coerce_interval_value",
        "IPvAnyInterface" => "_coerce_inet_value",
        "IPvAnyNetwork" => "_coerce_cidr_value",
        _ => "",
    };
    coercer.to_string()
}

/// The Python expression that converts a field between its wire form and its
/// extension type, mapping over the elements of an array field.
/// The input serializer of an extension field. A list's also serializes the
/// operands of its update operators and the element of `has`.
fn extension_input_serializer(
    field: &nautilus_schema::ir::FieldIr,
    extension_type: Option<ExtensionType>,
) -> String {
    match extension_type {
        Some(ty) if field.is_array => {
            format!("_list_input_serializer({}.to_wire_input)", ty.type_name)
        }
        _ => extension_wire_adapter(field, extension_type, "to_wire_input"),
    }
}

fn extension_wire_adapter(
    field: &nautilus_schema::ir::FieldIr,
    extension_type: Option<ExtensionType>,
    method: &str,
) -> String {
    extension_type
        .map(|ty| {
            if field.is_array {
                format!(
                    "lambda v: [{}.{}(item) for item in v] if isinstance(v, list) else v",
                    ty.type_name, method
                )
            } else {
                format!("{}.{}", ty.type_name, method)
            }
        })
        .unwrap_or_default()
}

/// The where-input entry of a list field: its list filter `TypedDict`.
fn list_where_input_field(
    field: &nautilus_schema::ir::FieldIr,
    types: &ListTypesContext,
) -> WhereInputFieldContext {
    WhereInputFieldContext {
        name: field.logical_name.clone(),
        python_type: types.element_type.clone(),
        where_python_type: types.filter_name.clone(),
        is_nullable: false,
        is_vector: false,
        enum_filter: String::new(),
        operators: Vec::new(),
    }
}

fn where_input_field(
    field: &nautilus_schema::ir::FieldIr,
    ir: &SchemaIr,
    extension_type: Option<ExtensionType>,
    base_python_type: &str,
) -> WhereInputFieldContext {
    let is_nullable = !field.is_required && !field.is_array;
    WhereInputFieldContext {
        name: field.logical_name.clone(),
        python_type: base_python_type.to_string(),
        where_python_type: if matches!(field.field_type, ResolvedFieldType::Scalar(ScalarType::Xml))
        {
            "NullFilter".to_string()
        } else {
            extension_type
                .map(|ty| {
                    let type_expr = ty.python_filter_input();
                    if is_nullable {
                        add_none_to_python_union(type_expr)
                    } else {
                        type_expr
                    }
                })
                .unwrap_or_default()
        },
        is_nullable,
        is_vector: field.is_vector(),
        enum_filter: match &field.field_type {
            ResolvedFieldType::Enum { enum_name, .. }
                if !field.is_array && ir.enums.contains_key(enum_name) =>
            {
                enum_filter_type_name(enum_name)
            }
            _ => String::new(),
        },
        operators: get_filter_operators_for_field(field, &ir.enums)
            .into_iter()
            .map(|op| FilterOperatorContext {
                suffix: op.suffix,
                python_type: op.type_name,
            })
            .collect(),
    }
}
