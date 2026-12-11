//! Python model generation and template context assembly.

use crate::GeneratedFile;
use crate::extension_types::ExtensionRegistry;
use crate::model_view::ModelView;
use anyhow::{Context as _, Result};
use heck::ToSnakeCase;
use nautilus_schema::ir::{ModelIr, SchemaIr};
use serde::Serialize;
use tera::Context;

use fields::{build_enum_filters, build_scalar_fields};
use relations::{build_include_fields, build_relation_fields, build_relations};
use templates::render;

mod client;
mod fields;
mod files;
mod relations;
mod routines;
mod runtime;
mod templates;
mod types;

pub(crate) use client::generate_python_client_with_routines;
pub use client::{
    generate_enums_init, generate_models_init, generate_package_init, generate_python_client,
};
pub(crate) use files::generate_python_model_files;
pub(crate) use routines::{generate_python_routines, python_routines};
pub use runtime::{
    generate_errors_init, generate_events_init, generate_internal_init, generate_transaction_init,
    python_runtime_files,
};
pub use templates::PYTHON_TEMPLATES;
pub use types::{generate_python_composite_types, generate_python_enums};

/// Generate complete Python code for a model.
///
/// `is_async` determines whether delegate methods use `async def`/`await` (`true`)
/// or synchronous `def` + `asyncio.run()` wrappers (`false`).
/// `recursive_type_depth` controls the depth of generated recursive include TypedDicts.
/// This source-only API keeps one complete module; command-based generation
/// splits its implementation behind the same public model imports.
pub fn generate_python_model(
    model: &ModelIr,
    ir: &SchemaIr,
    is_async: bool,
    recursive_type_depth: usize,
) -> Result<GeneratedFile> {
    let extensions = ExtensionRegistry::from_schema(ir);
    generate_python_model_with_registry(model, ir, is_async, recursive_type_depth, &extensions)
}

fn generate_python_model_with_registry(
    model: &ModelIr,
    ir: &SchemaIr,
    is_async: bool,
    recursive_type_depth: usize,
    extensions: &ExtensionRegistry,
) -> Result<GeneratedFile> {
    let view = ModelView::new(model, ir, extensions);
    let context = model_context(&view, ir, is_async, recursive_type_depth, extensions)?;
    let model_code = render("model_file.py.tera", &context)
        .with_context(|| format!("Failed to generate Python model '{}'", model.logical_name))?;
    Ok((format!("{}.py", view.snake_name()), model_code))
}

fn model_context(
    view: &ModelView<'_>,
    ir: &SchemaIr,
    is_async: bool,
    recursive_type_depth: usize,
    extensions: &ExtensionRegistry,
) -> Result<Context> {
    crate::names::check_model_name(
        view.model,
        "Python",
        &[
            "Any",
            "BaseModel",
            "Dict",
            "EventPhase",
            "Field",
            "List",
            "Nautilus",
            "Optional",
            "Tuple",
            "TypedDict",
            "UUID",
            "Union",
        ],
    )?;
    crate::names::check_field_names(view.model, "Python", |name| {
        crate::names::python_ident(&name.to_snake_case())
    })?;
    let mut context = Context::new();
    crate::template::insert_protocol_version(&mut context);
    insert_derived_names(&mut context, view);
    context.insert(
        "delegate_property",
        &client::python_delegate_property(
            view.logical_name(),
            &view.model_modules,
            &view.routine_namespaces,
        ),
    );

    context.insert(
        "comparable_field_names",
        &view
            .scalars
            .iter()
            .filter(|field| field.is_comparable())
            .map(|field| crate::names::python_ident(&field.snake_name()))
            .collect::<Vec<_>>(),
    );

    let fields = build_scalar_fields(view, ir, extensions);

    context.insert("has_float", &fields.has_float);
    context.insert("has_datetime", &fields.has_datetime);
    context.insert("has_date", &fields.has_date);
    context.insert("has_time", &fields.has_time);
    context.insert("has_interval", &fields.has_interval);
    context.insert("has_inet", &fields.has_inet);
    context.insert("has_cidr", &fields.has_cidr);
    context.insert("has_uuid", &fields.has_uuid);
    context.insert("has_decimal", &fields.has_decimal);
    context.insert("has_bytes", &fields.has_bytes);
    context.insert("has_dict", &fields.has_dict);
    for (flag, value) in extensions.template_flags() {
        context.insert(&flag, &value);
    }
    context.insert("has_enums", &!view.enum_imports.is_empty());
    context.insert("enum_imports", &view.enum_imports);
    context.insert("enum_filters", &build_enum_filters(&view.enum_imports));
    context.insert("list_types", &fields.list_types);
    context.insert(
        "has_composite_types",
        &!view.composite_type_imports.is_empty(),
    );
    context.insert("composite_type_imports", &view.composite_type_imports);

    let extension_imports = build_extension_imports(view);
    context.insert("has_extension_types", &!extension_imports.is_empty());
    context.insert("extension_imports", &extension_imports);
    context.insert("has_relations", &!view.relation_imports.is_empty());
    context.insert("relation_imports", &view.relation_imports);

    context.insert("needs_typeddict", &true);
    insert_typed_dict_syntax(&mut context, has_keyword_keys(view));
    context.insert("where_input_fields", &fields.where_input);
    context.insert("create_input_fields", &fields.create_input);
    context.insert("update_input_fields", &fields.update_input);
    context.insert("order_by_fields", &fields.order_by);
    context.insert(
        "has_dotted_order_by_fields",
        &!view.dotted_order_by.is_empty(),
    );
    let include_fields = build_include_fields(view);
    // Several relations may load the same model. Their shared argument type
    // is declared once and supports pagination if any is a list relation.
    let mut include_arg_fields: Vec<relations::IncludeFieldContext> = Vec::new();
    for field in &include_fields {
        if let Some(existing) = include_arg_fields
            .iter_mut()
            .find(|existing| existing.target_model == field.target_model)
        {
            existing.is_array |= field.is_array;
        } else {
            include_arg_fields.push(field.clone());
        }
    }
    context.insert("include_fields", &include_fields);
    context.insert("include_arg_fields", &include_arg_fields);
    let counted_relations = view.counted_relations();
    let mut count_arg_targets: Vec<&str> = counted_relations
        .iter()
        .map(|relation| relation.target_model.as_str())
        .collect();
    count_arg_targets.sort_unstable();
    count_arg_targets.dedup();
    context.insert("counted_relations", &counted_relations);
    context.insert("count_arg_targets", &count_arg_targets);
    context.insert("has_includes", &!view.relations.is_empty());
    context.insert("numeric_fields", &fields.numeric);
    context.insert("min_max_fields", &fields.min_max);
    context.insert("object_value_db_fields", &view.object_value_db_names);
    context.insert("has_numeric_fields", &!fields.numeric.is_empty());
    context.insert("has_min_max_fields", &!fields.min_max.is_empty());
    context.insert("has_vector_fields", &!view.vector_field_names.is_empty());
    context.insert("vector_field_names", &view.vector_field_names);
    context.insert("has_sources", &view.has_sources);

    context.insert("scalar_fields", &fields.scalar);
    context.insert(
        "relation_fields",
        &build_relation_fields(view, ir, extensions),
    );
    context.insert("create_fields", &fields.create);
    context.insert("relations", &build_relations(view));
    context.insert("is_async", &is_async);
    context.insert("recursive_type_depth", &recursive_type_depth);

    Ok(context)
}

/// Whether a key of the model's input `TypedDict`s, which spell fields and
/// relations as the engine does, is a Python keyword.
fn has_keyword_keys(view: &ModelView<'_>) -> bool {
    view.scalars
        .iter()
        .map(|scalar| scalar.logical_name().to_string())
        .chain(
            view.relations
                .iter()
                .flat_map(|relation| [relation.logical_name().to_string(), relation.snake_name()]),
        )
        .any(|key| crate::names::is_python_keyword(&key))
}

/// Insert how the input `TypedDict` entries are spelled. A keyword cannot be
/// a class attribute, so a model with a keyword key declares them with the
/// functional syntax: quoted keys, and annotations as forward references.
fn insert_typed_dict_syntax(context: &mut Context, functional: bool) {
    let (key_q, type_q, entry_end) = if functional {
        ("\"", "'", "',")
    } else {
        ("", "", "")
    };
    context.insert("keyword_keys", &functional);
    context.insert("key_q", key_q);
    context.insert("type_q", type_q);
    context.insert("entry_end", entry_end);
}

/// Insert the `{Model}Delegate` / `{Model}FindMany` / … class names the
/// templates refer to.
fn insert_derived_names(context: &mut Context, view: &ModelView<'_>) {
    let name = view.logical_name();
    context.insert("model_name", name);
    context.insert("snake_name", &view.snake_name());
    context.insert("table_name", view.db_name());
    context.insert("is_view", &view.model.is_view);
    context.insert("delegate_name", &format!("{}Delegate", name));
    context.insert("find_many_name", &format!("{}FindMany", name));
    context.insert("create_name", &format!("{}Create", name));
    context.insert("create_many_name", &format!("{}CreateMany", name));
    context.insert("update_name", &format!("{}Update", name));
    context.insert("delete_name", &format!("{}Delete", name));
}

fn build_extension_imports(view: &ModelView<'_>) -> Vec<ExtensionImportContext> {
    view.extension_import_views()
        .into_iter()
        .map(|import| {
            let mut symbols = import.types.clone();
            symbols.extend(import.input_types.iter().cloned());
            ExtensionImportContext {
                module: import.module,
                symbols,
                types: import.types,
                input_types: import.input_types,
            }
        })
        .collect()
}

#[derive(Debug, Clone, Serialize)]
struct ExtensionImportContext {
    module: String,
    symbols: Vec<String>,
    types: Vec<String>,
    input_types: Vec<String>,
}

/// Generate all Python models.
///
/// `is_async` is forwarded to every [`generate_python_model`] call.
/// `recursive_type_depth` controls the depth of generated recursive include TypedDicts.
pub fn generate_all_python_models(
    ir: &SchemaIr,
    is_async: bool,
    recursive_type_depth: usize,
) -> Result<Vec<GeneratedFile>> {
    let extensions = ExtensionRegistry::from_schema(ir);
    generate_all_python_models_with_registry(ir, is_async, recursive_type_depth, &extensions)
}

pub(crate) fn generate_all_python_models_with_registry(
    ir: &SchemaIr,
    is_async: bool,
    recursive_type_depth: usize,
    extensions: &ExtensionRegistry,
) -> Result<Vec<GeneratedFile>> {
    ir.models
        .values()
        .map(|model| {
            generate_python_model_with_registry(
                model,
                ir,
                is_async,
                recursive_type_depth,
                extensions,
            )
        })
        .collect()
}
