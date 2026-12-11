//! JavaScript client and model exports with their TypeScript declarations.

use crate::GeneratedFile;
use anyhow::Result;
use nautilus_schema::ir::ModelIr;
use serde::Serialize;
use std::collections::HashMap;
use tera::Context;

use super::templates::render;

/// Generate `index.js` + `index.d.ts` — the typed `Nautilus` class with model delegates.
///
/// Returns `(js_code, dts_code)`.
pub fn generate_js_client(
    models: &HashMap<String, ModelIr>,
    schema_path: &str,
) -> Result<(String, String)> {
    generate_js_client_with_routines(models, schema_path, &[], false)
}

/// [`generate_js_client`] for a schema whose routines take the client
/// members `$functions` and `$procedures`, named by `routine_namespaces`.
/// `has_sources` exports `FunctionSource`, for a function that returns rows.
pub(crate) fn generate_js_client_with_routines(
    models: &HashMap<String, ModelIr>,
    schema_path: &str,
    routine_namespaces: &[&str],
    has_sources: bool,
) -> Result<(String, String)> {
    #[derive(Serialize)]
    struct ModelCtx {
        /// camelCase — property name on `Nautilus`, e.g. `user`.
        camel_name: String,
        /// snake_case — import file name, e.g. `user`.
        snake_name: String,
        /// PascalCase + "Delegate", e.g. `UserDelegate`.
        delegate_name: String,
    }

    let names = || models.keys().map(String::as_str);
    let modules = crate::names::snake_model_names(names());
    let properties = crate::names::camel_model_names(names());
    let mut model_list: Vec<ModelCtx> = models
        .values()
        .map(|m| ModelCtx {
            camel_name: crate::names::delegate_property(
                properties[m.logical_name.as_str()].clone(),
                &[
                    "autoRestart",
                    "connected",
                    "connectTimeoutMs",
                    "connect",
                    "constructor",
                    "disconnect",
                    "engine",
                    "exitHandler",
                    "handshakeDone",
                    "hasOwnProperty",
                    "isPrototypeOf",
                    "nextId",
                    "parent",
                    "partialData",
                    "pending",
                    "propertyIsEnumerable",
                    "queryListeners",
                    "rl",
                    "rpcTimeoutMs",
                    "schemaPath",
                    "starting",
                    "stopping",
                    "streams",
                    "toLocaleString",
                    "toString",
                    "transactionId",
                    "valueOf",
                ],
                "Model",
                properties.values().cloned(),
            ),
            snake_name: modules[m.logical_name.as_str()].clone(),
            delegate_name: format!("{}Delegate", m.logical_name),
        })
        .collect();
    model_list.sort_by(|a, b| a.camel_name.cmp(&b.camel_name));

    let mut context = Context::new();
    context.insert("models", &model_list);
    context.insert("schema_path", schema_path);
    context.insert("has_functions", &routine_namespaces.contains(&"functions"));
    context.insert("has_sources", &has_sources);
    context.insert(
        "has_procedures",
        &routine_namespaces.contains(&"procedures"),
    );
    let js_code = render("client.js.tera", &context)?;
    let dts_code = render("client.d.ts.tera", &context)?;
    Ok((js_code, dts_code))
}

/// Generate `models/index.js` + `models/index.d.ts` — barrel re-exports for all model files.
///
/// `js_models` contains the `.js` model filenames. Returns `(js_code, dts_code)`.
pub fn generate_js_models_index(js_models: &[GeneratedFile]) -> Result<(String, String)> {
    let mut modules: Vec<String> = js_models
        .iter()
        .map(|(file_name, _)| file_name.trim_end_matches(".js").to_string())
        .collect();
    modules.sort();

    let mut context = Context::new();
    context.insert("model_modules", &modules);
    let js_code = render("models_index.js.tera", &context)?;
    let dts_code = render("models_index.d.ts.tera", &context)?;
    Ok((js_code, dts_code))
}
