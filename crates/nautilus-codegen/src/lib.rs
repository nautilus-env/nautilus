//! Nautilus Codegen — library entry point.
//!
//! Exposes `generate_command`, `validate_command`, and helpers so they can be
//! called from `nautilus-cli` (the unified binary) as well as from the
//! standalone `nautilus-codegen` binary.
//!
//! A run is four steps, each of which is one module: `load` turns a schema
//! path into the IR, `client` turns the IR into the files of a package,
//! `install` puts those files where the schema asked, and `report` is the
//! only one that prints. Generating a client therefore neither writes nor
//! installs anything by itself.

#![forbid(unsafe_code)]
#![warn(unreachable_pub)]

pub mod backend;
mod client;
pub mod composite_type_gen;
pub mod enum_gen;
pub mod extension_types;
pub mod generator;
mod install;
pub mod java;
pub mod js;
mod load;
pub(crate) mod model_view;
mod names;
pub(crate) mod package;
pub(crate) mod publish;
pub mod python;
mod report;
pub(crate) mod routines;
pub(crate) mod schema_docs;
pub(crate) mod template;
pub mod type_helpers;
pub mod vector_meta;
pub mod writer;

/// A file a backend produced: its path relative to the output directory, and
/// its full contents.
///
/// This pair is the only thing the writers learn about generated output, which
/// is why the same shape carries Rust modules, Python packages, JavaScript
/// runtime files and Java sources alike.
pub type GeneratedFile = (String, String);

/// The two file lists a JavaScript backend produces: the `.js` sources and the
/// `.d.ts` declarations that describe them, each sorted by file name.
pub type GeneratedJsFiles = (Vec<GeneratedFile>, Vec<GeneratedFile>);

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

use nautilus_schema::SchemaSet;
use nautilus_schema::ir::SchemaIr;

pub use load::{parse_schema, resolve_schema_path, resolve_schema_path_in};

/// Options controlling code generation behaviour.
#[derive(Debug, Clone, Default)]
pub struct GenerateOptions {
    /// Whether the generated package is also installed after generation.
    pub install: InstallMode,
    /// Print verbose progress and IR debug output.
    pub verbose: bool,
    /// (Rust only) Make the generated crate a Cargo workspace root of its own,
    /// never added to another workspace. By default it becomes a member of the
    /// workspace that contains the output directory.
    pub standalone: bool,
}

/// Whether `generate` installs the client on top of writing it to `output`.
///
/// Installing copies the Python package into `site-packages/nautilus` and the
/// JavaScript one into `node_modules/nautilus` — machine-wide locations two
/// projects on one machine would overwrite for each other. Under [`Auto`] that
/// only happens when the generator block names no `output` to import from,
/// which is the only case where it is the sole way to reach the client.
///
/// "Installing" the Rust client means adding the generated crate to the Cargo
/// workspace that contains it, which is local, so it happens under [`Auto`]
/// too. The mode only decides what a crate no workspace contains is: left on
/// its own under [`Auto`], an error under [`Always`].
///
/// [`Auto`]: InstallMode::Auto
/// [`Always`]: InstallMode::Always
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum InstallMode {
    /// Install only when there is no `output` path to import from.
    #[default]
    Auto,
    /// Always install (`--install`).
    Always,
    /// Never install (`--no-install`).
    Never,
}

/// Parse, validate, and if successful generate client code for the given schema.
///
/// The Rust client is a crate whose `Cargo.toml` depends on the Nautilus crates
/// released with this generator; `options.standalone` decides whether it is a
/// workspace root of its own or joins the workspace around it.
pub fn generate_command(schema_path: &Path, options: GenerateOptions) -> Result<()> {
    generate(schema_path, options, true)
}

/// [`generate_command`] without printing the schema's validation warnings, for
/// a caller that has shown them already, such as `db push` before it
/// generates the client.
pub fn generate_command_without_schema_warnings(
    schema_path: &Path,
    options: GenerateOptions,
) -> Result<()> {
    generate(schema_path, options, false)
}

fn generate(schema_path: &Path, options: GenerateOptions, schema_warnings: bool) -> Result<()> {
    let start = std::time::Instant::now();

    let schema = SchemaSet::load_path(schema_path)
        .with_context(|| format!("Failed to read schema: {}", schema_path.display()))?;

    let (ir, warnings) = load::generation_ir(&schema, options.verbose)?;
    report::loaded_schema(schema_path, &ir);
    if schema_warnings {
        for warning in &warnings {
            report::warning(warning);
        }
    }

    let output_base = output_base(&schema, &ir, schema_path);
    let client =
        client::GenerationContext::new(&ir, schema_path, &output_base, schema.source(), &options)
            .generate()?;
    for warning in &client.warnings {
        report::warning(warning);
    }

    let delivered = install::deliver(&client, schema_path)?;
    for warning in &delivered.warnings {
        report::warning(warning);
    }

    // No output means the run had nothing to write and has said why.
    if let Some(output) = delivered.output {
        report::generated(client.language, &output, start.elapsed());
    }

    Ok(())
}

/// The directory a relative generator `output` is read from: the one holding
/// the schema file that declares the generator block, whatever the working
/// directory. Without a generator block, the schema's own directory.
fn output_base(schema: &SchemaSet, ir: &SchemaIr, schema_path: &Path) -> PathBuf {
    let declaring_file = ir
        .generator
        .as_ref()
        .and_then(|generator| schema.file_at(generator.span.start))
        .map(|file| file.path);
    match declaring_file {
        Some(file) => file.parent().unwrap_or(Path::new("")).to_path_buf(),
        None if schema_path.is_dir() => schema_path.to_path_buf(),
        None => schema_path.parent().unwrap_or(Path::new("")).to_path_buf(),
    }
}

/// Parse and validate the schema, printing a summary. Does not generate code.
pub fn validate_command(schema_path: &Path) -> Result<()> {
    let schema = SchemaSet::load_path(schema_path)
        .with_context(|| format!("Failed to read schema: {}", schema_path.display()))?;

    let validated = schema
        .validate()
        .map_err(|e| anyhow::anyhow!("Validation failed:\n{}", schema.format_error(&e)))?;
    for warning in &validated.warnings {
        report::warning(&schema.format_error(warning));
    }
    let ir = validated.ir;

    println!("models: {}, enums: {}", ir.models.len(), ir.enums.len());
    for (name, model) in &ir.models {
        println!("  {} ({} fields)", name, model.fields.len());
    }

    Ok(())
}
