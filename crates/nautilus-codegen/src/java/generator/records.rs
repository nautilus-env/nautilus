//! Java enum, model and composite records.

use crate::java::type_mapper::{composite_field_to_java_type, field_to_java_type};
use anyhow::Result;
use nautilus_schema::ir::{CompositeTypeIr, EnumIr, ModelIr};
use serde::Serialize;
use std::collections::BTreeSet;
use tera::Context;

use super::config::JavaConfig;
use super::readers::{generate_composite_field_read, generate_model_field_read};
use super::templates::render;
use crate::model_view::CountedRelation;
use crate::names::java_ident;

#[derive(Debug, Serialize)]
struct EnumTemplateContext {
    package_name: String,
    name: String,
    variants: Vec<String>,
}

#[derive(Debug, Serialize)]
struct RecordComponentContext {
    ty: String,
    /// The Java identifier of the component.
    name: String,
    doc_comment: String,
    /// The key the component has in a JSON row.
    #[serde(skip)]
    wire_name: String,
}

#[derive(Debug, Serialize)]
struct RecordTemplateContext {
    package_name: String,
    imports: Vec<String>,
    name: String,
    components: Vec<RecordComponentContext>,
    reads: Vec<String>,
    writes: Vec<String>,
    ctor_args: Vec<String>,
    static_delegate: Option<String>,
    static_delegate_accessor: Option<String>,
    implements_type: String,
}

/// Per-field render artifacts collected by [`build_record_context`].
struct RecordField {
    component: RecordComponentContext,
    imports: BTreeSet<String>,
    read: String,
    ctor_arg: String,
}

pub(super) fn generate_enum_file(config: &JavaConfig, enum_ir: &EnumIr) -> Result<String> {
    let context = Context::from_serialize(&EnumTemplateContext {
        package_name: config.root_package.clone(),
        name: enum_ir.logical_name.clone(),
        variants: enum_ir.variants.clone(),
    })
    .expect("Java enum context should serialize");
    render("java_enum.tera", &context)
}

/// Shared imports every Java record template (composite, model) needs for
/// Jackson serialization helpers plus the crate-local `JsonSupport`.
fn base_record_imports(root_package: &str) -> BTreeSet<String> {
    let mut imports = BTreeSet::new();
    imports.insert(format!("{root_package}.internal.JsonSupport"));
    imports.insert("com.fasterxml.jackson.databind.JsonNode".to_string());
    imports.insert("com.fasterxml.jackson.databind.node.ObjectNode".to_string());
    imports
}

/// Render the per-field `toJsonNode` write guard used by composite and model
/// records, which both serialize a field under its logical name.
fn format_record_field_write(component: &RecordComponentContext) -> String {
    let RecordComponentContext {
        name, wire_name, ..
    } = component;
    format!(
        "        if (this.{name} != null) {{\n            node.set(\"{wire_name}\", JsonSupport.toJsonNode(this.{name}));\n        }}\n",
    )
}

/// Assemble the Tera [`Context`] shared by `composite.java.tera` and
/// `model.java.tera`. Callers supply the record name, the extra imports
/// (beyond the Jackson/JsonSupport base set), the per-field renderer, and the
/// optional static-delegate accessor that only models emit.
#[allow(clippy::too_many_arguments)]
fn build_record_context<I, F>(
    config: &JavaConfig,
    name: String,
    extra_imports: impl IntoIterator<Item = String>,
    fields: I,
    mut per_field: F,
    trailing_fields: Vec<RecordField>,
    implements_type: String,
    static_delegate: Option<(String, String)>,
) -> Context
where
    I: IntoIterator,
    F: FnMut(I::Item) -> RecordField,
{
    let mut imports = base_record_imports(&config.root_package);
    imports.extend(extra_imports);

    let mut components = Vec::new();
    let mut reads = Vec::new();
    let mut writes = Vec::new();
    let mut ctor_args = Vec::new();
    for rendered in fields
        .into_iter()
        .map(&mut per_field)
        .chain(trailing_fields)
    {
        imports.extend(rendered.imports);
        writes.push(format_record_field_write(&rendered.component));
        components.push(rendered.component);
        reads.push(rendered.read);
        ctor_args.push(rendered.ctor_arg);
    }

    let (static_delegate, static_delegate_accessor) = match static_delegate {
        Some((delegate, accessor)) => (Some(delegate), Some(accessor)),
        None => (None, None),
    };

    Context::from_serialize(&RecordTemplateContext {
        package_name: config.root_package.clone(),
        imports: imports.into_iter().collect(),
        name,
        components,
        reads,
        writes,
        ctor_args,
        static_delegate,
        static_delegate_accessor,
        implements_type,
    })
    .expect("Java record context should serialize")
}

pub(super) fn generate_composite_file(
    config: &JavaConfig,
    composite: &CompositeTypeIr,
) -> Result<String> {
    let extra_imports = [format!("{}.internal.WireSerializable", config.root_package)];
    let context = build_record_context(
        config,
        composite.logical_name.clone(),
        extra_imports,
        &composite.fields,
        |field| {
            let (ty, field_imports) = composite_field_to_java_type(
                field,
                &config.root_package,
                &composite.logical_name,
                &config.extensions,
            );
            RecordField {
                component: RecordComponentContext {
                    ty,
                    name: java_ident(&field.logical_name),
                    doc_comment: String::new(),
                    wire_name: field.logical_name.clone(),
                },
                imports: field_imports,
                read: generate_composite_field_read(config, &composite.logical_name, field),
                ctor_arg: java_ident(&field.logical_name),
            }
        },
        Vec::new(),
        "WireSerializable".to_string(),
        None,
    );
    render("java_composite.tera", &context)
}

/// The `relationCount` component of a model with to-many relations, which
/// holds the counts a read asked for (`_count`).
fn relation_count_field(model: &ModelIr, counted: &[CountedRelation]) -> Option<RecordField> {
    if counted.is_empty() {
        return None;
    }
    let ty = format!("{}RelationCount", model.logical_name);
    Some(RecordField {
        read: format!(
            "        {ty} relationCount = JsonSupport.asObject(JsonSupport.firstPresent(row, \"_count\"), {ty}::fromJsonNode);\n"
        ),
        component: RecordComponentContext {
            ty,
            name: "relationCount".to_string(),
            doc_comment: "The relations the read counted ({@code _count}), {@code null} when it counted none.".to_string(),
            wire_name: "relationCount".to_string(),
        },
        imports: BTreeSet::new(),
        ctor_arg: "relationCount".to_string(),
    })
}

pub(super) fn generate_model_file(
    config: &JavaConfig,
    model: &ModelIr,
    counted: &[CountedRelation],
    delegate_property: &str,
) -> Result<String> {
    let extra_imports = [
        format!("{}.client.Nautilus", config.root_package),
        format!(
            "{}.client.{}Delegate",
            config.root_package, model.logical_name
        ),
        format!("{}.internal.GlobalNautilusRegistry", config.root_package),
    ];
    let context = build_record_context(
        config,
        model.logical_name.clone(),
        extra_imports,
        &model.fields,
        |field| {
            let (ty, field_imports) = field_to_java_type(
                field,
                &config.root_package,
                &model.logical_name,
                &config.extensions,
            );
            RecordField {
                component: RecordComponentContext {
                    ty,
                    name: java_ident(&field.logical_name),
                    doc_comment: crate::schema_docs::field_modifier_doc(model, field),
                    wire_name: field.logical_name.clone(),
                },
                imports: field_imports,
                read: generate_model_field_read(config, model, field),
                ctor_arg: java_ident(&field.logical_name),
            }
        },
        relation_count_field(model, counted).into_iter().collect(),
        "NautilusModel".to_string(),
        Some((
            format!("{}Delegate", model.logical_name),
            delegate_property.to_owned(),
        )),
    );
    render("java_model.tera", &context)
}

#[derive(Debug, Serialize)]
struct RelationCountTemplateContext<'a> {
    package_name: &'a str,
    name: String,
    model_name: &'a str,
    relations: &'a [CountedRelation],
}

/// `{Model}RelationCount`, the counts of a model's to-many relations.
pub(super) fn generate_relation_count_file(
    config: &JavaConfig,
    model: &ModelIr,
    counted: &[CountedRelation],
) -> Result<String> {
    let context = Context::from_serialize(&RelationCountTemplateContext {
        package_name: &config.root_package,
        name: format!("{}RelationCount", model.logical_name),
        model_name: &model.logical_name,
        relations: counted,
    })
    .expect("Java relation count context should serialize");
    render("java_relation_count.tera", &context)
}
