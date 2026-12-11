//! Python client and package import surfaces.

use crate::GeneratedFile;
use anyhow::Result;
use heck::ToSnakeCase;
use nautilus_schema::ir::ModelIr;
use serde::Serialize;
use std::collections::HashMap;
use tera::Context;

use super::templates::render;

pub(super) fn python_delegate_property(
    name: &str,
    modules: &HashMap<&str, String>,
    routine_namespaces: &[&str],
) -> String {
    let reserved: Vec<&str> = [
        "connect",
        "disconnect",
        "engine",
        "execute_raw",
        "get_delegate",
        "get_global_instance",
        "metrics",
        "off_query",
        "on_query",
        "query_raw",
        "register_delegate",
        "schema_path",
        "sync_metrics",
        "sync_transaction",
        "sync_transaction_batch",
        "transaction",
        "transaction_batch",
    ]
    .into_iter()
    .chain(routine_namespaces.iter().copied())
    .collect();
    crate::names::delegate_property(
        modules
            .get(name)
            .cloned()
            .unwrap_or_else(|| name.to_snake_case()),
        &reserved,
        "_model",
        modules.values().cloned(),
    )
}

/// Generate Python client file with model delegates.
///
/// `is_async` determines whether the generated `Nautilus` class exposes an async
/// context manager (`async with Nautilus(...) as db`) or a sync one (`with Nautilus(...) as db`).
pub fn generate_python_client(
    models: &HashMap<String, ModelIr>,
    schema_path: &str,
    is_async: bool,
) -> Result<String> {
    generate_python_client_with_routines(models, schema_path, is_async, &[])
}

/// [`generate_python_client`] for a schema whose routines take the client
/// members `routine_namespaces` (`functions`, `procedures`).
pub(crate) fn generate_python_client_with_routines(
    models: &HashMap<String, ModelIr>,
    schema_path: &str,
    is_async: bool,
    routine_namespaces: &[&str],
) -> Result<String> {
    let mut context = Context::new();

    #[derive(Serialize)]
    struct ModelContext {
        snake_name: String,
        property: String,
        delegate_name: String,
    }

    let modules = crate::names::snake_model_names(models.keys().map(String::as_str));
    let mut model_contexts: Vec<ModelContext> = models
        .values()
        .map(|m| ModelContext {
            snake_name: modules[m.logical_name.as_str()].clone(),
            property: python_delegate_property(&m.logical_name, &modules, routine_namespaces),
            delegate_name: format!("{}Delegate", m.logical_name),
        })
        .collect();
    model_contexts.sort_by(|a, b| a.snake_name.cmp(&b.snake_name));

    context.insert("models", &model_contexts);
    context.insert("schema_path", schema_path);
    context.insert("is_async", &is_async);
    context.insert("has_functions", &routine_namespaces.contains(&"functions"));
    context.insert(
        "has_procedures",
        &routine_namespaces.contains(&"procedures"),
    );

    render("client.py.tera", &context)
}

/// Generate package __init__.py
pub fn generate_package_init(has_enums: bool) -> Result<String> {
    let mut context = Context::new();
    context.insert("has_enums", &has_enums);

    render("package_init.py.tera", &context)
}

/// Generate models/__init__.py
pub fn generate_models_init(models: &[GeneratedFile]) -> Result<String> {
    let mut context = Context::new();

    let mut model_modules: Vec<String> = models
        .iter()
        .map(|(file_name, _)| file_name.trim_end_matches(".py").to_string())
        .collect();
    model_modules.sort();

    context.insert("model_modules", &model_modules);

    render("models_init.py.tera", &context)
}

/// Generate enums/__init__.py
pub fn generate_enums_init(has_enums: bool) -> Result<String> {
    let mut context = Context::new();
    context.insert("has_enums", &has_enums);

    render("enums_init.py.tera", &context)
}
