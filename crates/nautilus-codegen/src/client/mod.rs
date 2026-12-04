//! Generating a client: from the IR to the files of a package.
//!
//! Nothing here writes, installs or prints. A backend answers with the files it
//! produced, the [`Delivery`] they are headed for, and any warning the run has
//! to pass on, so a caller can generate a client and inspect it without a
//! directory to put it in.

mod java;
mod js;
mod python;
mod rust;

use anyhow::Result;
use std::path::{Component, Path, PathBuf};

use nautilus_schema::ir::SchemaIr;

use crate::GenerateOptions;
use crate::extension_types::ExtensionRegistry;
use crate::install::Delivery;
use crate::package::GeneratedPackage;

/// A generated client: its files, where they are headed, and what the run has
/// to tell the user.
pub(crate) struct GeneratedClient {
    /// The language named in the line that reports the finished client.
    pub(crate) language: &'static str,
    pub(crate) package: GeneratedPackage,
    pub(crate) delivery: Delivery,
    pub(crate) warnings: Vec<String>,
}

/// Everything the per-language generators need: the validated IR plus the
/// generator settings resolved once from it.
pub(crate) struct GenerationContext<'a> {
    pub(super) ir: &'a SchemaIr,
    pub(super) schema_path: &'a Path,
    pub(super) source: &'a str,
    pub(super) options: &'a GenerateOptions,
    pub(super) is_async: bool,
    pub(super) recursive_type_depth: usize,
    /// The generator's `output`, already resolved against `output_base`.
    pub(super) output_path: Option<String>,
    output_base: &'a Path,
    pub(super) registry: ExtensionRegistry,
}

impl<'a> GenerationContext<'a> {
    /// `output_base` is the directory a relative `output` is read from: the
    /// one holding the schema file that declares the generator block.
    pub(crate) fn new(
        ir: &'a SchemaIr,
        schema_path: &'a Path,
        output_base: &'a Path,
        source: &'a str,
        options: &'a GenerateOptions,
    ) -> Self {
        let generator = ir.generator.as_ref();
        Self {
            ir,
            schema_path,
            source,
            options,
            is_async: generator
                .map(|g| g.interface == nautilus_schema::ir::InterfaceKind::Async)
                .unwrap_or(false),
            recursive_type_depth: generator.map(|g| g.recursive_type_depth).unwrap_or(5),
            output_path: generator
                .and_then(|g| g.output.as_deref())
                .map(|output| resolve_output(output_base, output)),
            output_base,
            registry: ExtensionRegistry::from_schema(ir),
        }
    }

    /// The configured output directory, or `default` beside the schema.
    pub(super) fn output_path_or(&self, default: &str) -> String {
        self.output_path
            .clone()
            .unwrap_or_else(|| resolve_output(self.output_base, default))
    }

    /// Generate the client the schema's generator block asks for.
    pub(crate) fn generate(&self) -> Result<GeneratedClient> {
        match self.provider() {
            "nautilus-client-rs" => rust::generate(self),
            "nautilus-client-py" => python::generate(self),
            "nautilus-client-js" => js::generate(self),
            "nautilus-client-java" => java::generate(self),
            other => Err(anyhow::anyhow!(
                "Unsupported generator provider: '{}'. Supported: 'nautilus-client-rs', 'nautilus-client-py', 'nautilus-client-js', 'nautilus-client-java'",
                other
            )),
        }
    }

    fn provider(&self) -> &str {
        self.ir
            .generator
            .as_ref()
            .map(|g| g.provider.as_str())
            .unwrap_or("nautilus-client-rs")
    }

    /// Absolute schema path as embedded in generated clients: Windows UNC
    /// prefixes stripped and separators normalised so the literal is valid in
    /// every target language.
    pub(super) fn embedded_schema_path(&self) -> String {
        self.schema_path
            .canonicalize()
            .unwrap_or_else(|_| self.schema_path.to_path_buf())
            .to_string_lossy()
            .trim_start_matches(r"\\?\")
            .replace('\\', "/")
    }
}

/// `output` read from `base` and cleaned up lexically, as an `import` is read
/// from its file's directory. A blank `output` stays blank, so publishing
/// refuses it instead of taking `base` itself over.
fn resolve_output(base: &Path, output: &str) -> String {
    if output.trim().is_empty() {
        return output.to_string();
    }
    let mut resolved = PathBuf::new();
    for component in base.join(output).components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir
                if matches!(
                    resolved.components().next_back(),
                    Some(Component::Normal(_))
                ) =>
            {
                resolved.pop();
            }
            Component::ParentDir if resolved.has_root() => {}
            other => resolved.push(other.as_os_str()),
        }
    }
    if resolved.as_os_str().is_empty() {
        resolved.push(".");
    }
    resolved.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::resolve_output;
    use std::path::{Path, PathBuf};

    #[test]
    fn a_relative_output_is_read_from_the_base_and_cleaned_up() {
        let expected = |parts: &[&str]| {
            let path: PathBuf = parts.iter().collect();
            path.to_string_lossy().into_owned()
        };
        assert_eq!(
            resolve_output(Path::new("db"), "../src"),
            expected(&["src"])
        );
        assert_eq!(
            resolve_output(Path::new("db"), "./client"),
            expected(&["db", "client"])
        );
        assert_eq!(
            resolve_output(Path::new(""), "client"),
            expected(&["client"])
        );
        assert_eq!(
            resolve_output(Path::new(""), "../out"),
            expected(&["..", "out"])
        );
        assert_eq!(resolve_output(Path::new("db"), ".."), ".");
        assert_eq!(resolve_output(Path::new("db"), " "), " ");
    }

    #[test]
    fn an_absolute_output_ignores_the_base() {
        let absolute = std::env::temp_dir().join("client");
        assert_eq!(
            resolve_output(Path::new("db"), &absolute.to_string_lossy()),
            absolute.to_string_lossy()
        );
    }
}
