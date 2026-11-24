//! What updating each channel runs, or prints when the channel belongs to
//! something the update must not change on its own.

use anyhow::{Result, anyhow, bail};
use semver::Version;
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

use super::{
    channel::{
        CLI_PACKAGE, CargoInstall, CrateInstall, Install, InstallerInstall, LSP_PACKAGE, NodeTool,
        NpmScope, PipInstaller, Probe, ProjectTool, ReceiptInstall,
    },
    registry::{Registry, RegistryPackage},
};
use crate::{
    github_release::{GitHubRelease, GitHubReleaseAsset, asset_sha256},
    update_check::GITHUB_REPO,
};

/// The only Windows target the release builds, and so the only MSI.
const WINDOWS_TARGET: &str = "x86_64-pc-windows-msvc";

pub(super) struct Target<'a> {
    pub(super) version: &'a Version,
    /// Whether the user named the version, rather than taking the latest release.
    pub(super) explicit: bool,
    pub(super) release: &'a GitHubRelease,
}

#[derive(Debug)]
pub(super) enum Action {
    Run(Plan),
    /// Commands for the user to run, and why the update does not run them.
    Print {
        reason: String,
        commands: Vec<String>,
    },
}

#[derive(Debug)]
pub(super) struct Plan {
    pub(super) steps: Vec<Step>,
    /// Packages that must have the target version before anything runs.
    pub(super) packages: Vec<RegistryPackage>,
    /// Binaries the steps replace, which Windows locks while they run.
    pub(super) replaced: Vec<PathBuf>,
    pub(super) updates_lsp: bool,
}

#[derive(Debug)]
pub(super) enum Step {
    Run(CommandSpec),
    /// One of dist's installer scripts, downloaded from the release and checked
    /// against its SHA-256 before it runs.
    Installer {
        asset: GitHubReleaseAsset,
        env: Vec<(String, OsString)>,
    },
}

impl Step {
    pub(super) fn display(&self) -> String {
        match self {
            Step::Run(command) => command.display(),
            Step::Installer { asset, env } => {
                let mut text: String = env
                    .iter()
                    .map(|(key, value)| format!("{key}={} ", quote(&value.to_string_lossy())))
                    .collect();
                text.push_str(&asset.name);
                text
            }
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct CommandSpec {
    pub(super) program: OsString,
    pub(super) args: Vec<OsString>,
}

impl CommandSpec {
    pub(super) fn new(program: impl Into<OsString>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
        }
    }

    fn arg(mut self, arg: impl Into<OsString>) -> Self {
        self.args.push(arg.into());
        self
    }

    pub(super) fn display(&self) -> String {
        std::iter::once(&self.program)
            .chain(&self.args)
            .map(|part| quote(&part.to_string_lossy()))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

fn quote(text: &str) -> String {
    if text.is_empty() || text.contains(char::is_whitespace) || text.contains('"') {
        format!("\"{}\"", text.replace('"', "\\\""))
    } else {
        text.to_string()
    }
}

/// What updating `install` to `target` takes. `exe` is the running binary.
pub(super) fn action(
    install: &Install,
    exe: &Path,
    probe: &Probe,
    target: &Target<'_>,
) -> Result<Action> {
    let version = target.version;
    match install {
        Install::Pip(pip) => {
            let requirement = format!("{CLI_PACKAGE}=={version}");
            let command = match &pip.installer {
                PipInstaller::Pip { python } => CommandSpec::new(python)
                    .arg("-m")
                    .arg("pip")
                    .arg("install")
                    .arg("--disable-pip-version-check")
                    .arg(&requirement),
                PipInstaller::Uv { python } => CommandSpec::new("uv")
                    .arg("pip")
                    .arg("install")
                    .arg("--python")
                    .arg(python)
                    .arg(&requirement),
                PipInstaller::Project { dir, tool } => {
                    return Ok(python_project(dir.as_deref(), *tool, &requirement));
                }
                PipInstaller::Unknown => {
                    return Ok(Action::Print {
                        reason: format!(
                            "No Python interpreter found that owns {}, so run pip with the Python of that environment:",
                            pip.site_packages.display()
                        ),
                        commands: vec![format!("python -m pip install \"{requirement}\"")],
                    });
                }
            };
            Ok(Action::Run(Plan {
                steps: vec![Step::Run(command)],
                packages: vec![RegistryPackage::new(Registry::PyPi, CLI_PACKAGE)],
                replaced: std::iter::once(exe.to_path_buf())
                    .chain(pip.launcher.clone())
                    .collect(),
                updates_lsp: false,
            }))
        }
        Install::Npm(npm) => {
            let spec = format!("{}@{version}", npm.package);
            match &npm.scope {
                NpmScope::Global { prefix } => Ok(Action::Run(Plan {
                    steps: vec![Step::Run(
                        CommandSpec::new(npm_program(probe.windows))
                            .arg("install")
                            .arg("--global")
                            .arg("--prefix")
                            .arg(prefix)
                            .arg(&spec),
                    )],
                    packages: vec![RegistryPackage::new(Registry::Npm, &npm.package)],
                    replaced: vec![exe.to_path_buf()],
                    updates_lsp: false,
                })),
                NpmScope::Project { dir, tool, dev } => {
                    let command = match (tool, dev) {
                        (NodeTool::Npm, false) => format!("npm install {spec}"),
                        (NodeTool::Npm, true) => format!("npm install --save-dev {spec}"),
                        (NodeTool::Pnpm, false) => format!("pnpm add {spec}"),
                        (NodeTool::Pnpm, true) => format!("pnpm add --save-dev {spec}"),
                        (NodeTool::Yarn, false) => format!("yarn add {spec}"),
                        (NodeTool::Yarn, true) => format!("yarn add --dev {spec}"),
                        (NodeTool::Bun, false) => format!("bun add {spec}"),
                        (NodeTool::Bun, true) => format!("bun add --dev {spec}"),
                    };
                    Ok(Action::Print {
                        reason: format!(
                            "{} is a dependency of {}; update it there, so that package.json and the lock file follow:",
                            npm.package,
                            dir.join("package.json").display()
                        ),
                        commands: vec![cd(dir), command],
                    })
                }
            }
        }
        Install::Cargo(cargo) => cargo_action(cargo, probe, version),
        Install::Installer(installer) => installer_action(installer, probe, target),
        Install::Homebrew(homebrew) => {
            if target.explicit {
                bail!(
                    "Homebrew installs the version its formula names, not a chosen one; run `brew upgrade {CLI_PACKAGE}` for the latest release"
                );
            }
            let mut command = CommandSpec::new("brew").arg("upgrade").arg(CLI_PACKAGE);
            if homebrew.lsp {
                command = command.arg(LSP_PACKAGE);
            }
            Ok(Action::Run(Plan {
                steps: vec![Step::Run(command)],
                packages: Vec::new(),
                replaced: Vec::new(),
                updates_lsp: homebrew.lsp,
            }))
        }
        Install::Msi(msi) => {
            let mut commands = Vec::new();
            let apps = std::iter::once(CLI_PACKAGE).chain(msi.lsp.then_some(LSP_PACKAGE));
            for app in apps {
                let asset = release_asset(target.release, &format!("{app}-{WINDOWS_TARGET}.msi"))?;
                commands.push(format!("Download {}", asset.browser_download_url));
                if let Some(sha256) = asset_sha256(asset) {
                    commands.push(format!(
                        "Check it: (Get-FileHash {}).Hash -eq \"{sha256}\"",
                        asset.name
                    ));
                }
                commands.push(format!("msiexec /i {} /passive", asset.name));
            }
            Ok(Action::Print {
                reason: "The Windows installer (MSI) installed Nautilus for every user of this machine, so the new one runs as an administrator:".to_string(),
                commands,
            })
        }
    }
}

fn python_project(dir: Option<&Path>, tool: ProjectTool, requirement: &str) -> Action {
    let command = match tool {
        ProjectTool::Uv => format!("uv add \"{requirement}\""),
        ProjectTool::Poetry => format!("poetry add \"{requirement}\""),
        ProjectTool::Pdm => format!("pdm add \"{requirement}\""),
        ProjectTool::Pip => format!(
            "change the requirement in pyproject.toml to \"{requirement}\" and reinstall the project"
        ),
    };
    let reason = match dir {
        Some(dir) => format!(
            "{CLI_PACKAGE} is a dependency of {}; update it there, so that the project and its lock file follow:",
            dir.join("pyproject.toml").display()
        ),
        None => format!(
            "This environment belongs to a Poetry project; update {CLI_PACKAGE} in that project:"
        ),
    };
    Action::Print {
        reason,
        commands: dir.map(cd).into_iter().chain([command]).collect(),
    }
}

fn cargo_action(cargo: &CargoInstall, probe: &Probe, version: &Version) -> Result<Action> {
    if !cargo.cli.is_from_crates_io() {
        return Ok(Action::Print {
            reason: format!(
                "cargo installed {CLI_PACKAGE} from {}, not from crates.io; reinstall it from where it came, or from crates.io with:",
                cargo.cli.source
            ),
            commands: vec![cargo_install(&cargo.root, &cargo.cli, version).display()],
        });
    }

    let lsp = cargo.lsp.as_ref().filter(|lsp| lsp.is_from_crates_io());
    let bin = cargo.root.join("bin");
    Ok(Action::Run(Plan {
        steps: std::iter::once(&cargo.cli)
            .chain(lsp)
            .map(|krate| Step::Run(cargo_install(&cargo.root, krate, version)))
            .collect(),
        packages: std::iter::once(&cargo.cli)
            .chain(lsp)
            .map(|krate| RegistryPackage::new(Registry::CratesIo, &krate.name))
            .collect(),
        replaced: std::iter::once(bin.join(probe.exe_name("nautilus")))
            .chain(lsp.map(|_| bin.join(probe.exe_name("nautilus-lsp"))))
            .collect(),
        updates_lsp: lsp.is_some(),
    }))
}

fn cargo_install(root: &Path, krate: &CrateInstall, version: &Version) -> CommandSpec {
    let mut command = CommandSpec::new("cargo")
        .arg("install")
        .arg("--root")
        .arg(root)
        .arg("--locked");
    if krate.no_default_features {
        command = command.arg("--no-default-features");
    }
    if krate.all_features {
        command = command.arg("--all-features");
    } else if !krate.features.is_empty() {
        command = command.arg("--features").arg(krate.features.join(","));
    }
    command
        .arg("--version")
        .arg(version.to_string())
        .arg(&krate.name)
}

fn installer_action(
    installer: &InstallerInstall,
    probe: &Probe,
    target: &Target<'_>,
) -> Result<Action> {
    let script = |app: &str, receipt: &ReceiptInstall| -> Result<Step> {
        let extension = if probe.windows { "ps1" } else { "sh" };
        let asset = release_asset(target.release, &format!("{app}-installer.{extension}"))?;
        let prefix = app.to_ascii_uppercase().replace('-', "_");
        let mut env = vec![(
            format!("{prefix}_INSTALL_DIR"),
            receipt.install_dir.clone().into_os_string(),
        )];
        if !receipt.modify_path {
            env.push((format!("{prefix}_NO_MODIFY_PATH"), "1".into()));
        }
        Ok(Step::Installer {
            asset: asset.clone(),
            env,
        })
    };

    let mut steps = vec![script(CLI_PACKAGE, &installer.cli)?];
    let mut replaced = vec![
        installer
            .cli
            .install_dir
            .join("bin")
            .join(probe.exe_name("nautilus")),
    ];
    if let Some(lsp) = &installer.lsp {
        steps.push(script(LSP_PACKAGE, lsp)?);
        replaced.push(
            lsp.install_dir
                .join("bin")
                .join(probe.exe_name("nautilus-lsp")),
        );
    }
    Ok(Action::Run(Plan {
        steps,
        packages: Vec::new(),
        replaced,
        updates_lsp: installer.lsp.is_some(),
    }))
}

/// The one-line install command of dist's installer script for `version`.
pub(super) fn installer_one_liner(windows: bool, version: &Version) -> String {
    let base = format!("https://github.com/{GITHUB_REPO}/releases/download/v{version}");
    if windows {
        format!(
            "powershell -ExecutionPolicy ByPass -c \"irm {base}/{CLI_PACKAGE}-installer.ps1 | iex\""
        )
    } else {
        format!("curl --proto '=https' --tlsv1.2 -LsSf {base}/{CLI_PACKAGE}-installer.sh | sh")
    }
}

/// The command that installs `version` with `cargo install` into `root`.
pub(super) fn cargo_install_command(cargo: &CargoInstall, version: &Version) -> String {
    cargo_install(&cargo.root, &cargo.cli, version).display()
}

fn release_asset<'a>(release: &'a GitHubRelease, name: &str) -> Result<&'a GitHubReleaseAsset> {
    release
        .assets
        .iter()
        .find(|asset| asset.name == name)
        .ok_or_else(|| anyhow!("The release {} has no {name}", release.tag_name))
}

fn npm_program(windows: bool) -> &'static str {
    if windows { "npm.cmd" } else { "npm" }
}

fn cd(dir: &Path) -> String {
    format!("cd {}", quote(&dir.to_string_lossy()))
}

#[cfg(test)]
#[path = "steps_tests.rs"]
mod tests;
