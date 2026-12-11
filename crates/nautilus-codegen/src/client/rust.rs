//! Generating the Rust client.

use anyhow::Result;

use super::{GeneratedClient, GenerationContext};
use crate::InstallMode;
use crate::composite_type_gen::generate_all_composite_types_with_registry;
use crate::enum_gen::generate_all_enums;
use crate::extension_types::generate_rust_extension_files;
use crate::generator::{generate_model_files, generate_rust_routines, rust_routines};
use crate::install::Delivery;
use crate::writer;

pub(super) fn generate(ctx: &GenerationContext<'_>) -> Result<GeneratedClient> {
    let models = generate_model_files(ctx.ir, ctx.is_async, &ctx.registry)?;
    let enums_code = (!ctx.ir.enums.is_empty())
        .then(|| generate_all_enums(&ctx.ir.enums))
        .transpose()?;
    let composite_types_code = generate_all_composite_types_with_registry(ctx.ir, &ctx.registry)?;
    let extension_files = generate_rust_extension_files(&ctx.registry)?;
    let routines = rust_routines(ctx.ir);
    let routines_code = generate_rust_routines(ctx.ir, &routines, ctx.is_async, &ctx.registry)?;

    // A crate is built where it lies, so there is always an output path.
    let output_path = ctx.output_path_or("generated");

    let mut package = writer::rust::package(
        &models.facades,
        enums_code,
        composite_types_code,
        &extension_files,
        ctx.source,
        ctx.options.standalone,
        routines_code,
    )?;
    package.add_all("src", &models.parts);

    Ok(GeneratedClient {
        language: "Rust",
        package: package.sorted(),
        delivery: Delivery::RustCrate {
            path: output_path,
            join_workspace: if ctx.options.standalone {
                InstallMode::Never
            } else {
                ctx.options.install
            },
        },
        warnings: routines.warnings,
    })
}
