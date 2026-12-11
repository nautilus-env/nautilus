//! How a generated Rust client is laid out.

use anyhow::{Context, Result};
use std::collections::HashMap;
use tera::Context as TeraContext;

use crate::GeneratedFile;
use crate::generator::TEMPLATES;
use crate::package::GeneratedPackage;

/// Lay out the generated Rust client.
///
/// Produces:
/// - `Cargo.toml`           — the crate's manifest
/// - `src/lib.rs`           — module declarations and re-exports
/// - `src/{model_snake}.rs` — model code for each model
/// - `src/enums.rs`         — all enum types (if any)
/// - `src/types.rs`         — composite types (if any)
/// - `src/runtime.rs`, `src/events.rs` — the runtime the models call into
///
/// The manifest depends on the Nautilus crates published under this
/// generator's version. A `standalone` crate is its own Cargo workspace root;
/// otherwise it is meant to become a member of the workspace around it.
pub(crate) fn package(
    models: &HashMap<String, String>,
    enums_code: Option<String>,
    composite_types_code: Option<String>,
    extension_files: &[GeneratedFile],
    schema_source: &str,
    standalone: bool,
    routines_code: Option<String>,
) -> Result<GeneratedPackage> {
    let mut package = GeneratedPackage::default();
    let modules = crate::names::snake_model_names(models.keys().map(String::as_str));

    for (model_name, code) in models {
        package.add(format!("src/{}.rs", modules[model_name.as_str()]), code);
    }
    let mut model_modules: Vec<_> = modules.into_values().collect();
    model_modules.sort_unstable();

    let has_enums = enums_code.is_some();
    if let Some(enums_code) = enums_code {
        package.add("src/enums.rs", enums_code);
    }

    let has_composite_types = composite_types_code.is_some();
    if let Some(types_code) = composite_types_code {
        package.add("src/types.rs", types_code);
    }

    package.add_all("src", extension_files);

    let has_routines = routines_code.is_some();
    if let Some(routines_code) = routines_code {
        package.add("src/routines.rs", routines_code);
    }

    package.add(
        "src/lib.rs",
        generate_lib_rs(
            &model_modules,
            has_enums,
            has_composite_types,
            !extension_files.is_empty(),
            has_routines,
            schema_source,
        )?,
    );
    package.add(
        "src/runtime.rs",
        include_str!("../../templates/rust/runtime.rs.tpl"),
    );
    package.add(
        "src/events.rs",
        include_str!("../../templates/rust/events.rs.tpl"),
    );
    package.add("Cargo.toml", generate_rust_cargo_toml(standalone));

    Ok(package.sorted())
}

/// The generated crate's `Cargo.toml`.
///
/// The Nautilus crates are required at the generator's own version: they are
/// released together with it, and the generated code calls the API of that
/// release. Only a `standalone` crate declares a `[workspace]` of its own,
/// since a crate that does cannot also be a member of the workspace around it.
fn generate_rust_cargo_toml(standalone: bool) -> String {
    include_str!("../../templates/rust/Cargo.toml.tpl")
        .replace("{{ nautilus_version }}", env!("CARGO_PKG_VERSION"))
        .replace("{{ rust_version }}", env!("CARGO_PKG_RUST_VERSION"))
        .replace(
            "{{ workspace_table }}",
            if standalone { "\n[workspace]\n" } else { "" },
        )
}

/// Generate the lib.rs file content with module declarations and re-exports.
fn generate_lib_rs(
    model_modules: &[String],
    has_enums: bool,
    has_composite_types: bool,
    has_extensions: bool,
    has_routines: bool,
    schema_source: &str,
) -> Result<String> {
    let mut context = TeraContext::new();
    context.insert("has_enums", &has_enums);
    context.insert("has_composite_types", &has_composite_types);
    context.insert("has_extensions", &has_extensions);
    context.insert("has_routines", &has_routines);
    context.insert("model_modules", &model_modules);
    context.insert("schema_source_literal", &format!("{:?}", schema_source));

    TEMPLATES
        .render("lib_rs.tera", &context)
        .context("Failed to render lib.rs template")
}
