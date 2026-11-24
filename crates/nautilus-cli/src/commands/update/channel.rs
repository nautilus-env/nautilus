//! Which channel installed the running `nautilus` binary.
//!
//! Every channel leaves the binary at a path of its own and files that record
//! it, so detection reads the file system and runs no package manager. The one
//! process it may start is a Python interpreter, to check that it owns the
//! `site-packages` the binary sits in.

use semver::Version;
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

pub(super) const CLI_PACKAGE: &str = "nautilus-orm";
pub(super) const LSP_PACKAGE: &str = "nautilus-orm-lsp";
pub(super) const NPM_PACKAGE: &str = "@y0gm4/nautilus-orm";

/// What detection reads from the process.
pub(super) struct Probe {
    /// The running binary, with symbolic links resolved.
    pub(super) exe: PathBuf,
    pub(super) windows: bool,
    pub(super) current: Version,
    /// The directories where dist's shell and PowerShell installers keep each
    /// app's receipt, as `<dir>/<app>/<app>-receipt.json`.
    pub(super) config_homes: Vec<PathBuf>,
    /// `%ProgramFiles%` and its variants, where the MSI installs.
    pub(super) program_files: Vec<PathBuf>,
    /// The interpreter of the Python wrapper that started this process.
    pub(super) python_executable: Option<PathBuf>,
}

impl Probe {
    pub(super) fn exe_name(&self, base: &str) -> String {
        if self.windows {
            format!("{base}.exe")
        } else {
            base.to_string()
        }
    }
}

/// The `site-packages` directories of a Python interpreter, and whether it can
/// run pip.
pub(super) struct PythonInfo {
    pub(super) site_dirs: Vec<PathBuf>,
    pub(super) has_pip: bool,
}

#[derive(Debug)]
pub(super) enum Detection {
    Found(Install),
    /// `cargo install` and dist's installer both put a binary in this
    /// directory, and the running version does not tell which one was last:
    /// both or neither record it.
    Ambiguous {
        cargo: CargoInstall,
        installer: InstallerInstall,
    },
    /// A binary in a Cargo `target` directory.
    DevBuild,
    Unrecognized,
}

#[derive(Debug)]
pub(super) enum Install {
    Pip(PipInstall),
    Npm(NpmInstall),
    Cargo(CargoInstall),
    Installer(InstallerInstall),
    Homebrew(HomebrewInstall),
    Msi(MsiInstall),
}

#[derive(Debug)]
pub(super) struct PipInstall {
    pub(super) site_packages: PathBuf,
    /// The virtual environment or Python prefix that holds `site_packages`,
    /// when its layout says so.
    pub(super) env_root: Option<PathBuf>,
    pub(super) env: PythonEnv,
    pub(super) installer: PipInstaller,
    /// The console script pip wrote for the wrapper, which on Windows runs for
    /// as long as `nautilus` does.
    pub(super) launcher: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PythonEnv {
    Pipx,
    UvTool,
    Virtual,
    Base,
}

#[derive(Debug, Eq, PartialEq)]
pub(super) enum PipInstaller {
    Pip {
        python: PathBuf,
    },
    /// An environment without pip, such as the ones uv creates.
    Uv {
        python: PathBuf,
    },
    /// A dependency of a project, whose lock file the update must not change.
    Project {
        dir: Option<PathBuf>,
        tool: ProjectTool,
    },
    /// No interpreter found that owns the `site-packages`.
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ProjectTool {
    Uv,
    Poetry,
    Pdm,
    Pip,
}

#[derive(Debug)]
pub(super) struct NpmInstall {
    pub(super) package: String,
    pub(super) scope: NpmScope,
}

#[derive(Debug, Eq, PartialEq)]
pub(super) enum NpmScope {
    Global {
        prefix: PathBuf,
    },
    Project {
        dir: PathBuf,
        tool: NodeTool,
        dev: bool,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum NodeTool {
    Npm,
    Pnpm,
    Yarn,
    Bun,
}

#[derive(Debug)]
pub(super) struct CargoInstall {
    /// The `--root` of the install: its `bin` holds the binary and it holds
    /// `.crates2.json`.
    pub(super) root: PathBuf,
    pub(super) cli: CrateInstall,
    pub(super) lsp: Option<CrateInstall>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct CrateInstall {
    pub(super) name: String,
    pub(super) version: Option<Version>,
    /// Where the crate came from, as `.crates2.json` records it.
    pub(super) source: String,
    pub(super) features: Vec<String>,
    pub(super) all_features: bool,
    pub(super) no_default_features: bool,
}

impl CrateInstall {
    pub(super) fn is_from_crates_io(&self) -> bool {
        self.source.contains("crates.io-index") || self.source.contains("index.crates.io")
    }
}

#[derive(Debug)]
pub(super) struct InstallerInstall {
    pub(super) cli: ReceiptInstall,
    pub(super) lsp: Option<ReceiptInstall>,
}

/// An app that dist's installer installed, as its receipt records it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ReceiptInstall {
    /// The directory the installer installed into; its `bin` holds the binary.
    pub(super) install_dir: PathBuf,
    pub(super) modify_path: bool,
    pub(super) version: Option<Version>,
}

#[derive(Debug)]
pub(super) struct HomebrewInstall {
    pub(super) lsp: bool,
}

#[derive(Debug)]
pub(super) struct MsiInstall {
    pub(super) lsp: bool,
}

/// Recognise the channel that installed `probe.exe`. `python` reports on an
/// interpreter, or `None` when it does not run.
pub(super) fn detect(probe: &Probe, python: &dyn Fn(&Path) -> Option<PythonInfo>) -> Detection {
    let Some(dir) = probe.exe.parent() else {
        return Detection::Unrecognized;
    };
    if is_dev_build(dir) {
        return Detection::DevBuild;
    }
    if let Some(install) = homebrew(dir) {
        return Detection::Found(Install::Homebrew(install));
    }
    if let Some(install) = npm(probe, dir) {
        return Detection::Found(Install::Npm(install));
    }
    if let Some(install) = pip(probe, dir, python) {
        return Detection::Found(Install::Pip(install));
    }
    if let Some(install) = msi(probe, dir) {
        return Detection::Found(Install::Msi(install));
    }
    cargo_or_installer(probe, dir)
}

fn is_dev_build(dir: &Path) -> bool {
    if !(named(dir, "debug") || named(dir, "release")) {
        return false;
    }
    dir.ancestors()
        .skip(1)
        .take(2)
        .any(|path| named(path, "target"))
}

fn homebrew(dir: &Path) -> Option<HomebrewInstall> {
    let formula = dir.parent()?.parent()?;
    let cellar = formula.parent()?;
    (named(dir, "bin") && named(formula, CLI_PACKAGE) && named(cellar, "Cellar")).then(|| {
        HomebrewInstall {
            lsp: cellar.join(LSP_PACKAGE).is_dir(),
        }
    })
}

fn npm(probe: &Probe, dir: &Path) -> Option<NpmInstall> {
    if !named(dir, ".bin_real") || !named(dir.parent()?, "node_modules") {
        return None;
    }
    let package_dir = dir.parent()?.parent()?;
    let package = read_json::<PackageJson>(&package_dir.join("package.json"))
        .and_then(|manifest| manifest.name)
        .unwrap_or_else(|| NPM_PACKAGE.to_string());

    let topmost = probe
        .exe
        .ancestors()
        .filter(|path| named(path, "node_modules"))
        .last()?;
    let root = topmost.parent()?;

    let manifest = root.join("package.json");
    let scope = if manifest.is_file() {
        let dev = read_json::<PackageJson>(&manifest).is_some_and(|manifest| {
            manifest.dev_dependencies.contains_key(&package)
                && !manifest.dependencies.contains_key(&package)
        });
        NpmScope::Project {
            dir: root.to_path_buf(),
            tool: node_tool(root),
            dev,
        }
    } else {
        let prefix = if !probe.windows && named(root, "lib") {
            root.parent()?
        } else {
            root
        };
        NpmScope::Global {
            prefix: prefix.to_path_buf(),
        }
    };
    Some(NpmInstall { package, scope })
}

fn node_tool(root: &Path) -> NodeTool {
    if root.join("pnpm-lock.yaml").is_file() {
        NodeTool::Pnpm
    } else if root.join("yarn.lock").is_file() {
        NodeTool::Yarn
    } else if root.join("bun.lock").is_file() || root.join("bun.lockb").is_file() {
        NodeTool::Bun
    } else {
        NodeTool::Npm
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PackageJson {
    name: Option<String>,
    #[serde(default)]
    dependencies: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    dev_dependencies: BTreeMap<String, serde_json::Value>,
}

fn pip(
    probe: &Probe,
    dir: &Path,
    python: &dyn Fn(&Path) -> Option<PythonInfo>,
) -> Option<PipInstall> {
    if !named(dir, "nautilus") {
        return None;
    }
    let site_packages = dir.parent()?;
    if !holds_nautilus_dist_info(site_packages) {
        return None;
    }

    let env_root = python_env_root(site_packages, probe.windows);
    let env = match env_root.as_deref() {
        Some(root) if root.join("pipx_metadata.json").is_file() => PythonEnv::Pipx,
        Some(root) if root.join("uv-receipt.toml").is_file() => PythonEnv::UvTool,
        Some(root) if root.join("pyvenv.cfg").is_file() => PythonEnv::Virtual,
        _ => PythonEnv::Base,
    };

    let installer = project_installer(env_root.as_deref(), env).unwrap_or_else(|| {
        python_candidates(probe, env_root.as_deref())
            .into_iter()
            .filter(|candidate| candidate.is_file())
            .find_map(|candidate| {
                let info = python(&candidate)?;
                info.site_dirs
                    .iter()
                    .any(|site| same_path(site, site_packages, probe.windows))
                    .then_some((candidate, info.has_pip))
            })
            .map_or(PipInstaller::Unknown, |(python, has_pip)| {
                if has_pip {
                    PipInstaller::Pip { python }
                } else {
                    PipInstaller::Uv { python }
                }
            })
    });

    let launcher = env_root
        .as_deref()
        .filter(|_| probe.windows)
        .map(|root| root.join("Scripts").join(probe.exe_name("nautilus")))
        .filter(|launcher| launcher.is_file());

    Some(PipInstall {
        site_packages: site_packages.to_path_buf(),
        env_root,
        env,
        installer,
        launcher,
    })
}

fn holds_nautilus_dist_info(site_packages: &Path) -> bool {
    let Ok(entries) = fs::read_dir(site_packages) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        name.starts_with("nautilus_orm") && name.ends_with(".dist-info")
    })
}

/// The environment that holds `site_packages`: `<root>\Lib\site-packages` on
/// Windows, `<root>/lib/pythonX.Y/site-packages` elsewhere.
fn python_env_root(site_packages: &Path, windows: bool) -> Option<PathBuf> {
    let lib = site_packages.parent()?;
    if windows {
        return named(lib, "Lib").then(|| lib.parent().map(Path::to_path_buf))?;
    }
    let version_dir = lib.file_name()?.to_str()?;
    let lib = lib.parent()?;
    (version_dir.starts_with("python") && (named(lib, "lib") || named(lib, "lib64")))
        .then(|| lib.parent().map(Path::to_path_buf))?
}

fn python_candidates(probe: &Probe, env_root: Option<&Path>) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = probe.python_executable.iter().cloned().collect();
    if let Some(root) = env_root {
        if probe.windows {
            candidates.push(root.join("Scripts").join("python.exe"));
            candidates.push(root.join("python.exe"));
        } else {
            candidates.push(root.join("bin").join("python3"));
            candidates.push(root.join("bin").join("python"));
        }
    }
    candidates
}

/// The project whose dependencies include `nautilus-orm`, for an environment
/// that a project tool manages.
fn project_installer(env_root: Option<&Path>, env: PythonEnv) -> Option<PipInstaller> {
    let root = env_root?;
    if env != PythonEnv::Virtual {
        return None;
    }
    let parent = root.parent()?;
    if named(parent, "virtualenvs") && parent.ancestors().any(|path| named(path, "pypoetry")) {
        return Some(PipInstaller::Project {
            dir: None,
            tool: ProjectTool::Poetry,
        });
    }

    let pyproject = fs::read_to_string(parent.join("pyproject.toml")).ok()?;
    if !mentions_requirement(&pyproject, CLI_PACKAGE) {
        return None;
    }
    let tool = if parent.join("uv.lock").is_file() {
        ProjectTool::Uv
    } else if parent.join("poetry.lock").is_file() {
        ProjectTool::Poetry
    } else if parent.join("pdm.lock").is_file() {
        ProjectTool::Pdm
    } else {
        ProjectTool::Pip
    };
    Some(PipInstaller::Project {
        dir: Some(parent.to_path_buf()),
        tool,
    })
}

/// Whether `text` names the Python distribution `name`, compared as PEP 503
/// normalises names (`Nautilus_ORM` is `nautilus-orm`, `nautilus-orm-win-amd64`
/// is not).
fn mentions_requirement(text: &str, name: &str) -> bool {
    let normalized: String = text
        .chars()
        .map(|c| match c {
            '_' | '.' => '-',
            c => c.to_ascii_lowercase(),
        })
        .collect();
    let is_name_char = |c: char| c.is_ascii_alphanumeric() || c == '-';
    normalized.match_indices(name).any(|(index, found)| {
        let before = normalized[..index].chars().next_back();
        let after = normalized[index + found.len()..].chars().next();
        !before.is_some_and(is_name_char) && !after.is_some_and(is_name_char)
    })
}

fn msi(probe: &Probe, dir: &Path) -> Option<MsiInstall> {
    if !probe.windows || !named(dir, "bin") {
        return None;
    }
    let app_dir = dir.parent()?;
    let program_files = app_dir.parent()?;
    let installed_by_msi = named(app_dir, CLI_PACKAGE)
        && probe
            .program_files
            .iter()
            .any(|candidate| same_path(candidate, program_files, true));
    installed_by_msi.then(|| MsiInstall {
        lsp: program_files
            .join(LSP_PACKAGE)
            .join("bin")
            .join(probe.exe_name("nautilus-lsp"))
            .is_file(),
    })
}

fn cargo_or_installer(probe: &Probe, dir: &Path) -> Detection {
    if !named(dir, "bin") {
        return Detection::Unrecognized;
    }
    let Some(root) = dir.parent() else {
        return Detection::Unrecognized;
    };

    let cargo = cargo(probe, root);
    let installer = installer(probe, dir, root);
    match (cargo, installer) {
        (Some(cargo), Some(installer)) => {
            let cargo_current = cargo.cli.version.as_ref() == Some(&probe.current);
            let installer_current = installer.cli.version.as_ref() == Some(&probe.current);
            match (cargo_current, installer_current) {
                (true, false) => Detection::Found(Install::Cargo(cargo)),
                (false, true) => Detection::Found(Install::Installer(installer)),
                _ => Detection::Ambiguous { cargo, installer },
            }
        }
        (Some(cargo), None) => Detection::Found(Install::Cargo(cargo)),
        (None, Some(installer)) => Detection::Found(Install::Installer(installer)),
        (None, None) => Detection::Unrecognized,
    }
}

#[derive(Deserialize)]
struct CratesManifest {
    #[serde(default)]
    installs: BTreeMap<String, CratesEntry>,
}

#[derive(Deserialize)]
struct CratesEntry {
    #[serde(default)]
    bins: Vec<String>,
    #[serde(default)]
    features: Vec<String>,
    #[serde(default)]
    all_features: bool,
    #[serde(default)]
    no_default_features: bool,
}

fn cargo(probe: &Probe, root: &Path) -> Option<CargoInstall> {
    let manifest = read_json::<CratesManifest>(&root.join(".crates2.json"))?;
    let find = |package: &str, bin: &str| {
        manifest.installs.iter().find_map(|(key, entry)| {
            let mut parts = key.splitn(3, ' ');
            let name = parts.next()?;
            let version = parts.next()?;
            let source = parts.next().unwrap_or_default();
            (name == package && entry.bins.iter().any(|installed| installed == bin)).then(|| {
                CrateInstall {
                    name: name.to_string(),
                    version: Version::parse(version).ok(),
                    source: source
                        .trim_start_matches('(')
                        .trim_end_matches(')')
                        .to_string(),
                    features: entry.features.clone(),
                    all_features: entry.all_features,
                    no_default_features: entry.no_default_features,
                }
            })
        })
    };

    let cli = find(CLI_PACKAGE, &probe.exe_name("nautilus"))?;
    let lsp_exe = probe.exe_name("nautilus-lsp");
    let lsp = find(LSP_PACKAGE, &lsp_exe).filter(|_| root.join("bin").join(&lsp_exe).is_file());
    Some(CargoInstall {
        root: root.to_path_buf(),
        cli,
        lsp,
    })
}

#[derive(Deserialize)]
struct Receipt {
    install_prefix: PathBuf,
    #[serde(default)]
    binaries: Vec<String>,
    #[serde(default = "default_true")]
    modify_path: bool,
    version: Option<String>,
}

fn default_true() -> bool {
    true
}

fn installer(probe: &Probe, dir: &Path, root: &Path) -> Option<InstallerInstall> {
    let receipts = |app: &'static str| receipts(&probe.config_homes, app);

    let exe_name = probe.exe_name("nautilus");
    let receipt = receipts(CLI_PACKAGE).find(|receipt| {
        receipt.binaries.contains(&exe_name)
            && (same_path(&receipt.install_prefix, root, probe.windows)
                || same_path(&receipt.install_prefix, dir, probe.windows))
    })?;
    let cli = ReceiptInstall {
        install_dir: root.to_path_buf(),
        modify_path: receipt.modify_path,
        version: receipt
            .version
            .as_deref()
            .and_then(|v| Version::parse(v).ok()),
    };

    let lsp_exe = probe.exe_name("nautilus-lsp");
    let lsp = receipts(LSP_PACKAGE).find_map(|receipt| {
        if !receipt.binaries.contains(&lsp_exe) {
            return None;
        }
        let prefix = receipt.install_prefix;
        let install_dir = if prefix.join("bin").join(&lsp_exe).is_file() {
            prefix
        } else if named(&prefix, "bin") && prefix.join(&lsp_exe).is_file() {
            prefix.parent()?.to_path_buf()
        } else {
            return None;
        };
        Some(ReceiptInstall {
            install_dir,
            modify_path: receipt.modify_path,
            version: receipt
                .version
                .as_deref()
                .and_then(|v| Version::parse(v).ok()),
        })
    });

    Some(InstallerInstall { cli, lsp })
}

/// The receipts of `app` in `homes`, in order.
fn receipts<'a>(homes: &'a [PathBuf], app: &'a str) -> impl Iterator<Item = Receipt> + 'a {
    homes
        .iter()
        .filter_map(move |home| read_json(&home.join(app).join(format!("{app}-receipt.json"))))
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn named(path: &Path, name: &str) -> bool {
    path.file_name()
        .and_then(|file_name| file_name.to_str())
        .is_some_and(|file_name| file_name.eq_ignore_ascii_case(name))
}

/// Whether `left` and `right` name the same directory, ignoring case on
/// Windows.
pub(super) fn same_path(left: &Path, right: &Path, windows: bool) -> bool {
    let left = normalize(left);
    let right = normalize(right);
    if windows {
        left.to_string_lossy()
            .eq_ignore_ascii_case(&right.to_string_lossy())
    } else {
        left == right
    }
}

/// `path` with symbolic links resolved and, on Windows, without the `\\?\`
/// prefix that `canonicalize` adds; `path` itself when it does not exist.
pub(super) fn normalize(path: &Path) -> PathBuf {
    let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    strip_verbatim(path)
}

fn strip_verbatim(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = text.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path
    }
}

#[cfg(test)]
#[path = "channel_tests.rs"]
mod tests;
