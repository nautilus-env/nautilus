//! Building generated Rust clients against the crates of this workspace.

use std::path::Path;

/// The Nautilus crates a generated `Cargo.toml` asks crates.io for, with the
/// directory under `crates/` each one is built from here.
const GENERATED_CLIENT_DEPENDENCIES: &[(&str, &str)] = &[
    ("nautilus-orm-core", "nautilus-core"),
    ("nautilus-orm-connector", "nautilus-connector"),
    ("nautilus-orm-dialect", "nautilus-dialect"),
    ("nautilus-orm-engine", "nautilus-engine"),
    ("nautilus-orm-protocol", "nautilus-protocol"),
    ("nautilus-orm-schema", "nautilus-schema"),
    ("nautilus-events-macros", "nautilus-events-macros"),
];

/// A `[patch.crates-io]` table that builds those crates from `workspace_root`
/// instead, which share the generator's version and so satisfy the generated
/// requirements. Cargo only reads it from the manifest at the root of a build.
pub fn local_nautilus_patch(workspace_root: &Path) -> String {
    let mut patch = String::from("\n[patch.crates-io]\n");
    for (package, dir) in GENERATED_CLIENT_DEPENDENCIES {
        let path = workspace_root.join("crates").join(dir);
        patch.push_str(&format!(
            "{package} = {{ path = \"{}\" }}\n",
            path.to_string_lossy().replace('\\', "/")
        ));
    }
    patch
}
