//! How a generated Rust client is laid out.

use anyhow::{Context, Result};
use heck::ToSnakeCase;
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
) -> Result<GeneratedPackage> {
    let mut package = GeneratedPackage::default();

    for (model_name, code) in models {
        package.add(format!("src/{}.rs", model_name.to_snake_case()), code);
    }

    let has_enums = enums_code.is_some();
    if let Some(enums_code) = enums_code {
        package.add("src/enums.rs", enums_code);
    }

    let has_composite_types = composite_types_code.is_some();
    if let Some(types_code) = composite_types_code {
        package.add("src/types.rs", types_code);
    }

    package.add_all("src", extension_files);

    package.add(
        "src/lib.rs",
        generate_lib_rs(
            models,
            has_enums,
            has_composite_types,
            !extension_files.is_empty(),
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
    models: &HashMap<String, String>,
    has_enums: bool,
    has_composite_types: bool,
    has_extensions: bool,
    schema_source: &str,
) -> Result<String> {
    let mut model_names: Vec<_> = models.keys().cloned().collect();
    model_names.sort();

    let model_modules: Vec<String> = model_names
        .iter()
        .map(|model_name| model_name.to_snake_case())
        .collect();

    let mut context = TeraContext::new();
    context.insert("has_enums", &has_enums);
    context.insert("has_composite_types", &has_composite_types);
    context.insert("has_extensions", &has_extensions);
    context.insert("model_modules", &model_modules);
    context.insert("schema_source_literal", &format!("{:?}", schema_source));

    TEMPLATES
        .render("lib_rs.tera", &context)
        .context("Failed to render lib.rs template")
}
