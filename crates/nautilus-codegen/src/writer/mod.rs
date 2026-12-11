//! Turning what a backend generated into the files of a client.
//!
//! Each language module lays its output out as a `GeneratedPackage` — the
//! paths and contents of every file, and nothing else — so a client can be
//! generated and inspected without a directory to put it in. The `write_*_code` entry points
//! here are that layout followed by one publish, which is the only step that
//! touches the disk.

pub(crate) mod java;
pub(crate) mod js;
pub(crate) mod python;
pub(crate) mod rust;

use anyhow::Result;
use std::collections::HashMap;

use crate::GeneratedFile;

pub use js::JsOutput;

/// Assemble and publish the generated Rust client at `output_path`.
///
/// A `standalone` crate declares a `[workspace]` of its own; otherwise its
/// manifest expects to be a member of the Cargo workspace around it.
pub fn write_rust_code(
    output_path: &str,
    models: &HashMap<String, String>,
    enums_code: Option<String>,
    composite_types_code: Option<String>,
    extension_files: &[GeneratedFile],
    schema_source: &str,
    standalone: bool,
) -> Result<()> {
    rust::package(
        models,
        enums_code,
        composite_types_code,
        extension_files,
        schema_source,
        standalone,
        None,
    )?
    .publish(output_path)
}

/// Assemble and publish the generated Python package at `output_path`.
pub fn write_python_code(
    output_path: &str,
    models: &[GeneratedFile],
    enums_code: Option<String>,
    composite_types_code: Option<String>,
    extension_files: &[GeneratedFile],
    client_code: Option<String>,
    runtime_files: &[GeneratedFile],
) -> Result<()> {
    python::package(
        models,
        enums_code,
        composite_types_code,
        extension_files,
        client_code,
        runtime_files,
    )?
    .publish(output_path)
}

/// Assemble and publish the generated JavaScript package at `output_path`.
pub fn write_js_code(output_path: &str, output: JsOutput<'_>) -> Result<()> {
    js::package(output).publish(output_path)
}

/// Assemble and publish the generated Java module at `output_path`.
pub fn write_java_code(output_path: &str, files: &[GeneratedFile]) -> Result<()> {
    java::package(files).publish(output_path)
}
