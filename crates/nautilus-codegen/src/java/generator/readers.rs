//! Java expressions that decode database rows and composite values.

use crate::extension_types::ExtensionRegistry;
use nautilus_schema::ir::{CompositeFieldIr, FieldIr, ModelIr, ResolvedFieldType, ScalarType};

use super::config::JavaConfig;
use crate::names::java_ident;

pub(super) fn generate_model_field_read(
    config: &JavaConfig,
    model: &ModelIr,
    field: &FieldIr,
) -> String {
    match &field.field_type {
        ResolvedFieldType::Relation(rel) => {
            if field.is_array {
                format!(
                    "        List<{target}> {name} = JsonSupport.asList(JsonSupport.firstPresent(row, \"{logical}_json\"), {target}::fromJsonNode);\n",
                    target = rel.target_model,
                    name = java_ident(&field.logical_name),
                    logical = field.logical_name,
                )
            } else {
                format!(
                    "        {target} {name} = JsonSupport.asObject(JsonSupport.firstPresent(row, \"{logical}_json\"), {target}::fromJsonNode);\n",
                    target = rel.target_model,
                    name = java_ident(&field.logical_name),
                    logical = field.logical_name,
                )
            }
        }
        _ => generate_regular_field_read(
            config,
            &model.logical_name,
            &field.logical_name,
            &field.db_name,
            Some(&model.db_name),
            &field.field_type,
            field.is_array,
        ),
    }
}

pub(super) fn generate_composite_field_read(
    config: &JavaConfig,
    composite_name: &str,
    field: &CompositeFieldIr,
) -> String {
    generate_regular_field_read(
        config,
        composite_name,
        &field.logical_name,
        &field.db_name,
        None,
        &field.field_type,
        field.is_array,
    )
}

fn generate_regular_field_read(
    config: &JavaConfig,
    owner: &str,
    logical_name: &str,
    db_name: &str,
    table_name: Option<&str>,
    field_type: &ResolvedFieldType,
    is_array: bool,
) -> String {
    let name = java_ident(logical_name);
    let label = format!("{owner}.{logical_name}");
    let source = match table_name {
        Some(table) => format!(
            "JsonSupport.firstPresent(row, \"{}__{}\", \"{}\")",
            table, db_name, logical_name
        ),
        None => format!(
            "JsonSupport.firstPresent(node, \"{}\", \"{}\")",
            db_name, logical_name
        ),
    };

    if is_array {
        // A model row that does not carry a list leaves it `null`; a NULL list reads empty.
        let as_list = if table_name.is_some() {
            "JsonSupport.asListIfPresent"
        } else {
            "JsonSupport.asList"
        };
        match field_type {
            ResolvedFieldType::Scalar(scalar) => {
                if let Some(ext) = config.extensions.type_for_scalar(scalar) {
                    return format!(
                        "        List<{ty}> {name} = {as_list}({source}, {ty}::fromJsonNode);\n",
                        ty = ext.type_name,
                        as_list = as_list,
                    );
                }
                let reader = array_element_reader(scalar, &label);
                format!(
                    "        List<{ty}> {name} = {as_list}({source}, {reader});\n",
                    ty = base_java_type_name(field_type, &config.extensions),
                    as_list = as_list,
                )
            }
            ResolvedFieldType::Enum { enum_name, .. } => format!(
                "        List<{enum_name}> {name} = {as_list}({source}, value -> JsonSupport.asEnum(value, {enum_name}.class));\n",
                as_list = as_list,
            ),
            ResolvedFieldType::CompositeType { type_name, .. } => format!(
                "        List<{type_name}> {name} = {as_list}({source}, {type_name}::fromJsonNode);\n",
                as_list = as_list,
            ),
            ResolvedFieldType::Relation(_) => unreachable!(),
        }
    } else {
        match field_type {
            ResolvedFieldType::Scalar(scalar) => {
                if let Some(ext) = config.extensions.type_for_scalar(scalar) {
                    return format!(
                        "        {ty} {name} = {ty}.fromJsonNode({source});\n",
                        ty = ext.type_name,
                    );
                }
                format!(
                    "        {ty} {name} = {read};\n",
                    ty = base_java_type_name(field_type, &config.extensions),
                    read = scalar_read_call(scalar, &source, &label),
                )
            }
            ResolvedFieldType::Enum { enum_name, .. } => format!(
                "        {enum_name} {name} = JsonSupport.asEnum({source}, {enum_name}.class);\n",
            ),
            ResolvedFieldType::CompositeType { type_name, .. } => format!(
                "        {type_name} {name} = JsonSupport.asObject({source}, {type_name}::fromJsonNode);\n",
            ),
            ResolvedFieldType::Relation(_) => unreachable!(),
        }
    }
}

fn base_java_type_name(
    field_type: &ResolvedFieldType,
    extensions: &ExtensionRegistry,
) -> &'static str {
    if let ResolvedFieldType::Scalar(scalar) = field_type
        && let Some(ext) = extensions.type_for_scalar(scalar)
    {
        return ext.type_name;
    }

    match field_type {
        ResolvedFieldType::Scalar(ScalarType::String)
        | ResolvedFieldType::Scalar(ScalarType::Citext)
        | ResolvedFieldType::Scalar(ScalarType::Ltree)
        | ResolvedFieldType::Scalar(ScalarType::Geometry)
        | ResolvedFieldType::Scalar(ScalarType::Geography)
        | ResolvedFieldType::Scalar(ScalarType::Xml)
        | ResolvedFieldType::Scalar(ScalarType::Inet)
        | ResolvedFieldType::Scalar(ScalarType::Cidr)
        | ResolvedFieldType::Scalar(ScalarType::Char { .. })
        | ResolvedFieldType::Scalar(ScalarType::VarChar { .. }) => "String",
        ResolvedFieldType::Scalar(ScalarType::Hstore) => "JsonSupport.Hstore",
        ResolvedFieldType::Scalar(ScalarType::Vector { .. }) => "List<Float>",
        ResolvedFieldType::Scalar(ScalarType::Boolean) => "Boolean",
        ResolvedFieldType::Scalar(ScalarType::Int) => "Integer",
        ResolvedFieldType::Scalar(ScalarType::BigInt) => "Long",
        ResolvedFieldType::Scalar(ScalarType::SmallInt) => "Short",
        ResolvedFieldType::Scalar(ScalarType::Float) => "Double",
        ResolvedFieldType::Scalar(ScalarType::Float4) => "Float",
        ResolvedFieldType::Scalar(ScalarType::Decimal { .. }) => "BigDecimal",
        ResolvedFieldType::Scalar(ScalarType::DateTime | ScalarType::DateTimeTz) => {
            "OffsetDateTime"
        }
        ResolvedFieldType::Scalar(ScalarType::Date) => "LocalDate",
        ResolvedFieldType::Scalar(ScalarType::Time) => "LocalTime",
        ResolvedFieldType::Scalar(ScalarType::Interval) => "JsonSupport.Interval",
        ResolvedFieldType::Scalar(ScalarType::Bytes) => "byte[]",
        ResolvedFieldType::Scalar(ScalarType::Json)
        | ResolvedFieldType::Scalar(ScalarType::Jsonb) => "JsonNode",
        ResolvedFieldType::Scalar(ScalarType::Uuid) => "UUID",
        _ => "Object",
    }
}

/// The call that reads `source` as `scalar`. A decimal names `field` in the
/// error of a value `BigDecimal` has no number for, such as `NaN`.
pub(super) fn scalar_read_call(scalar: &ScalarType, source: &str, field: &str) -> String {
    match scalar {
        ScalarType::Decimal { .. } => format!("JsonSupport.asBigDecimal({source}, {field:?})"),
        _ => format!("JsonSupport.{}({source})", scalar_reader_for_type(scalar)),
    }
}

/// [`scalar_read_call`] for the elements of a list.
pub(super) fn array_element_reader(scalar: &ScalarType, field: &str) -> String {
    match scalar {
        ScalarType::Decimal { .. } => {
            format!("value -> JsonSupport.asBigDecimal(value, {field:?})")
        }
        _ => array_reader_for_scalar(scalar).to_string(),
    }
}

fn scalar_reader_for_type(scalar: &ScalarType) -> &'static str {
    match scalar {
        ScalarType::String
        | ScalarType::Citext
        | ScalarType::Ltree
        | ScalarType::Geometry
        | ScalarType::Geography
        | ScalarType::Xml
        | ScalarType::Inet
        | ScalarType::Cidr
        | ScalarType::Char { .. }
        | ScalarType::VarChar { .. } => "asString",
        ScalarType::Hstore => "asHstore",
        ScalarType::Vector { .. } => "asFloatList",
        ScalarType::Boolean => "asBoolean",
        ScalarType::Int => "asInteger",
        ScalarType::BigInt => "asLong",
        ScalarType::SmallInt => "asShort",
        ScalarType::Float => "asDouble",
        ScalarType::Float4 => "asFloat",
        ScalarType::Decimal { .. } => "asBigDecimal",
        ScalarType::DateTime | ScalarType::DateTimeTz => "asOffsetDateTime",
        ScalarType::Date => "asLocalDate",
        ScalarType::Time => "asLocalTime",
        ScalarType::Interval => "asInterval",
        ScalarType::Bytes => "asBytes",
        ScalarType::Json | ScalarType::Jsonb => "asJsonNode",
        ScalarType::Uuid => "asUuid",
    }
}

fn array_reader_for_scalar(scalar: &ScalarType) -> &'static str {
    match scalar {
        ScalarType::String
        | ScalarType::Citext
        | ScalarType::Ltree
        | ScalarType::Geometry
        | ScalarType::Geography
        | ScalarType::Xml
        | ScalarType::Inet
        | ScalarType::Cidr
        | ScalarType::Char { .. }
        | ScalarType::VarChar { .. } => "JsonSupport::asString",
        ScalarType::Hstore => "JsonSupport::asHstore",
        ScalarType::Vector { .. } => "JsonSupport::asFloatList",
        ScalarType::Boolean => "JsonSupport::asBoolean",
        ScalarType::Int => "JsonSupport::asInteger",
        ScalarType::BigInt => "JsonSupport::asLong",
        ScalarType::SmallInt => "JsonSupport::asShort",
        ScalarType::Float => "JsonSupport::asDouble",
        ScalarType::Float4 => "JsonSupport::asFloat",
        ScalarType::Decimal { .. } => "JsonSupport::asBigDecimal",
        ScalarType::DateTime | ScalarType::DateTimeTz => "JsonSupport::asOffsetDateTime",
        ScalarType::Date => "JsonSupport::asLocalDate",
        ScalarType::Time => "JsonSupport::asLocalTime",
        ScalarType::Interval => "JsonSupport::asInterval",
        ScalarType::Bytes => "JsonSupport::asBytes",
        ScalarType::Json | ScalarType::Jsonb => "JsonSupport::asJsonNode",
        ScalarType::Uuid => "JsonSupport::asUuid",
    }
}
