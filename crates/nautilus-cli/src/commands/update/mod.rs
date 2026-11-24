//! `nautilus update`: update the running binary with the channel that
//! installed it.
//!
//! The version comes from the GitHub releases and is then named exactly in the
//! command each channel runs, so the binary and the registry do not drift
//! apart. Channels that belong to a project (its lock file) or to the machine
//! (the MSI) only get the commands printed.

mod aside;
mod channel;
mod registry;
mod steps;

use anyhow::{Context, Result, anyhow, bail};
use clap::Args;
use console::style;
use reqwest::blocking::Client;
use semver::Version;
use std::{
    env,
    io::{self, IsTerminal},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use crate::{
    github_release::{
        LatestReleaseResponse, download_verified, fetch_latest_release, fetch_release_by_tag,
        parse_version_label, releases_page_url,
    },
    local_paths, tui,
    update_check::GITHUB_REPO,
};
use channel::{
    CLI_PACKAGE, Detection, Install, NPM_PACKAGE, NodeTool, NpmScope, PipInstaller, Probe,
    ProjectTool, PythonEnv, PythonInfo,
};
use steps::{Action, Plan, Step, Target};

#[derive(Args, Debug)]
pub struct UpdateArgs {
    /// The version to install, such as 2.0.1; the latest release when left
    /// out. An older version is accepted too.
    #[arg(value_name = "VERSION")]
    pub target_version: Option<String>,
    /// Show what the update would run, without changing anything
    #[arg(long)]
    pub check: bool,
    /// Update without asking for confirmation (needed without a terminal)
    #[arg(long, short = 'y')]
    pub yes: bool,
}

/// The interpreter the Python wrapper runs under, which it passes to the
/// binary it starts.
const PYTHON_EXECUTABLE_ENV: &str = "NAUTILUS_PYTHON_EXECUTABLE";
/// How long a release or registry lookup may take.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(15);
/// The largest installer script accepted; dist's weigh tens of KiB.
const MAX_SCRIPT_BYTES: u64 = 4 * 1024 * 1024;

pub async fn run(args: UpdateArgs) -> Result<()> {
    tokio::task::spawn_blocking(move || run_sync(&args))
        .await
        .context("The update task failed")?
}

/// Delete the binaries an earlier update moved aside on Windows.
pub fn remove_leftovers() {
    if let Some(trash) = trash_dir() {
        aside::remove_leftovers(&trash);
    }
}

fn trash_dir() -> Option<PathBuf> {
    local_paths::nautilus_home()
        .ok()
        .map(|home| home.join("old"))
}

fn run_sync(args: &UpdateArgs) -> Result<()> {
    let current = Version::parse(env!("CARGO_PKG_VERSION")).context("The CLI version")?;
    let requested = args
        .target_version
        .as_deref()
        .map(|label| {
            parse_version_label(label)
                .ok_or_else(|| anyhow!("`{label}` is not a version, such as 2.0.1"))
        })
        .transpose()?;
    let probe = process_probe(current.clone())?;

    tui::print_header("update");
    print_field("Binary", &probe.exe.display().to_string());

    let detection = channel::detect(&probe, &python_info);
    match &detection {
        Detection::DevBuild => bail!(
            "{} is a development build in a Cargo target directory; rebuild it with `cargo build` instead",
            probe.exe.display()
        ),
        Detection::Unrecognized => bail!(unrecognized_message(&probe)),
        Detection::Found(install) => print_field("Installed with", &describe(install)),
        Detection::Ambiguous { .. } => {}
    }

    let release = resolve_release(requested.as_ref())?;
    let target = parse_version_label(&release.tag_name)
        .ok_or_else(|| anyhow!("The release tag `{}` is not a version", release.tag_name))?;

    if target == current {
        tui::print_ok(&format!("Nautilus {current} is already installed"));
        return Ok(());
    }
    if requested.is_none() && target < current {
        tui::print_ok(&format!(
            "Nautilus {current} is newer than the latest release, {target}"
        ));
        return Ok(());
    }
    print_field("Version", &format!("{current} → {target}"));

    let install = match detection {
        Detection::Found(install) => install,
        Detection::Ambiguous { cargo, installer } => {
            let receipt_version = installer
                .cli
                .version
                .map_or_else(|| "unknown".to_string(), |version| version.to_string());
            let cargo_version = cargo
                .cli
                .version
                .as_ref()
                .map_or_else(|| "unknown".to_string(), Version::to_string);
            print_commands(
                &format!(
                    "Both `cargo install` ({cargo_version}) and the installer script ({receipt_version}) put nautilus in {}, so it is not clear which one installed {current}. Update it the way you installed it last:",
                    probe.exe.parent().unwrap_or(&probe.exe).display()
                ),
                &[
                    steps::cargo_install_command(&cargo, &target),
                    steps::installer_one_liner(probe.windows, &target),
                ],
            );
            return Ok(());
        }
        Detection::DevBuild | Detection::Unrecognized => unreachable!("handled above"),
    };

    let target_info = Target {
        version: &target,
        explicit: requested.is_some(),
        release: &release,
    };
    let plan = match steps::action(&install, &probe.exe, &probe, &target_info)? {
        Action::Print { reason, commands } => {
            print_commands(&reason, &commands);
            return Ok(());
        }
        Action::Run(plan) => plan,
    };

    println!();
    println!("  {}", style("Runs").bold());
    for step in &plan.steps {
        println!("    {}", step.display());
    }
    if plan.updates_lsp {
        println!(
            "  {}",
            style("nautilus-lsp was installed the same way and is updated too").dim()
        );
    }
    println!();

    check_registries(&plan, &target)?;
    if args.check {
        return Ok(());
    }

    if !args.yes {
        if !io::stdin().is_terminal() {
            bail!("Nothing was changed: pass --yes to update without a terminal to confirm in");
        }
        if !tui::confirm(&format!("Update Nautilus to {target}?")) {
            tui::print_warning("Update cancelled");
            return Ok(());
        }
    }

    execute(&plan, probe.windows)?;
    report(&probe.exe, &current, &target, plan.updates_lsp);
    Ok(())
}

fn resolve_release(requested: Option<&Version>) -> Result<crate::github_release::GitHubRelease> {
    match requested {
        Some(version) => fetch_release_by_tag(GITHUB_REPO, &format!("v{version}"), LOOKUP_TIMEOUT)?
            .ok_or_else(|| {
                anyhow!(
                    "Nautilus has no release v{version}; the releases are listed at {}",
                    releases_page_url(GITHUB_REPO)
                )
            }),
        None => match fetch_latest_release(GITHUB_REPO, Some(LOOKUP_TIMEOUT), None)? {
            LatestReleaseResponse::Found { release, .. } => Ok(release),
            LatestReleaseResponse::NotModified => {
                bail!("GitHub answered 304 Not Modified to a request without an ETag")
            }
        },
    }
}

/// Fail before anything changes when a registry the plan installs from does not
/// have the target version yet.
fn check_registries(plan: &Plan, target: &Version) -> Result<()> {
    if plan.packages.is_empty() {
        return Ok(());
    }
    let client = Client::builder()
        .timeout(LOOKUP_TIMEOUT)
        .build()
        .context("Failed to create HTTP client for the registry lookup")?;
    for package in &plan.packages {
        match package.has_version(&client, target) {
            Ok(true) => {}
            Ok(false) => bail!(
                "{} {target} is not on {} yet. The release workflow publishes it after the GitHub release, so try again in a few minutes.",
                package.name,
                package.registry_name()
            ),
            Err(err) => tui::print_warning(&format!(
                "Could not check that {} has {} {target}: {err:#}",
                package.registry_name(),
                package.name
            )),
        }
    }
    Ok(())
}

fn execute(plan: &Plan, windows: bool) -> Result<()> {
    let scratch = tempfile::TempDir::new().context("Failed to create a temporary directory")?;
    let commands = plan
        .steps
        .iter()
        .map(|step| prepare(step, scratch.path(), windows))
        .collect::<Result<Vec<_>>>()?;

    // Ctrl+C reaches the package manager too; this process must outlive it to
    // put the moved binaries back, or the install is left without one.
    let _ = ctrlc::set_handler(|| {});

    let moved = if windows {
        Some(aside::move_aside(&plan.replaced, trash_dir().as_deref())?)
    } else {
        None
    };

    let outcome = commands
        .into_iter()
        .zip(&plan.steps)
        .try_for_each(|(command, step)| run_command(command, &step.display()));
    match (outcome, moved) {
        (Ok(()), Some(moved)) => moved.finish(),
        (Ok(()), None) => {}
        (Err(err), moved) => {
            if let Some(moved) = moved {
                moved.restore();
            }
            return Err(err);
        }
    }
    Ok(())
}

fn prepare(step: &Step, scratch: &Path, windows: bool) -> Result<Command> {
    match step {
        Step::Run(spec) => {
            let mut command = Command::new(&spec.program);
            command.args(&spec.args);
            Ok(command)
        }
        Step::Installer { asset, env } => {
            let script = scratch.join(&asset.name);
            download_verified(asset, &script, MAX_SCRIPT_BYTES, "the installer script")?;
            tui::print_ok(&format!(
                "Downloaded {} and checked its SHA-256",
                asset.name
            ));
            let mut command = if windows {
                let mut command = Command::new("powershell");
                command.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]);
                command
            } else {
                Command::new("sh")
            };
            command.arg(&script);
            command.envs(env.iter().map(|(key, value)| (key, value)));
            Ok(command)
        }
    }
}

fn run_command(mut command: Command, display: &str) -> Result<()> {
    println!("  {} {}", style("$").dim(), style(display).bold());
    let status = command.status().map_err(|err| {
        if err.kind() == io::ErrorKind::NotFound {
            anyhow!(
                "`{}` was not found; install it, or run the command above yourself",
                command.get_program().to_string_lossy()
            )
        } else {
            anyhow::Error::new(err).context(format!("Failed to start `{display}`"))
        }
    })?;
    if !status.success() {
        bail!("`{display}` failed ({status}); its output is above");
    }
    Ok(())
}

fn report(exe: &Path, current: &Version, target: &Version, updates_lsp: bool) {
    match installed_version(exe) {
        Some(installed) if installed == *target => {
            tui::print_summary_ok("Updated", &format!("nautilus {current} → {target}"));
        }
        Some(installed) => tui::print_warning(&format!(
            "The update finished, but {} reports version {installed} instead of {target}",
            exe.display()
        )),
        None => tui::print_warning(&format!(
            "The update finished, but {} did not report its version",
            exe.display()
        )),
    }
    if updates_lsp {
        tui::print_ok("nautilus-lsp too: restart your editor's language server to use it");
    }
    if target.major != current.major && target > current {
        tui::print_tip(&format!(
            "Nautilus {} is a new major version: regenerate your clients with `nautilus generate`.",
            target.major
        ));
    }
}

fn installed_version(exe: &Path) -> Option<Version> {
    let output = Command::new(exe).arg("--version").output().ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    Version::parse(text.split_whitespace().last()?).ok()
}

fn process_probe(current: Version) -> Result<Probe> {
    let exe = env::current_exe().context("Could not find the running nautilus binary")?;
    let windows = cfg!(windows);
    let var = |name: &str| env::var_os(name).filter(|value| !value.is_empty());

    let mut config_homes: Vec<PathBuf> = var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .into_iter()
        .collect();
    if windows {
        config_homes.extend(var("LOCALAPPDATA").map(PathBuf::from));
    } else if config_homes.is_empty() {
        config_homes.extend(var("HOME").map(|home| PathBuf::from(home).join(".config")));
    }

    Ok(Probe {
        exe: channel::normalize(&exe),
        windows,
        current,
        config_homes,
        program_files: ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"]
            .into_iter()
            .filter_map(var)
            .map(PathBuf::from)
            .collect(),
        python_executable: var(PYTHON_EXECUTABLE_ENV).map(PathBuf::from),
    })
}

/// What a Python interpreter reports about itself: whether it can import pip,
/// then its `purelib` and `platlib` directories.
const PYTHON_INFO_SCRIPT: &str = "import importlib.util, sysconfig\n\
print(int(importlib.util.find_spec('pip') is not None))\n\
print(sysconfig.get_path('purelib'))\n\
print(sysconfig.get_path('platlib'))\n";

fn python_info(python: &Path) -> Option<PythonInfo> {
    let output = Command::new(python)
        .args(["-I", "-X", "utf8", "-c", PYTHON_INFO_SCRIPT])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let mut lines = text.lines().map(str::trim);
    let has_pip = lines.next()? == "1";
    Some(PythonInfo {
        site_dirs: lines
            .filter(|line| !line.is_empty())
            .map(PathBuf::from)
            .collect(),
        has_pip,
    })
}

fn describe(install: &Install) -> String {
    match install {
        Install::Pip(pip) => {
            let place = pip
                .env_root
                .as_deref()
                .unwrap_or(&pip.site_packages)
                .display();
            let tool = match &pip.installer {
                PipInstaller::Project { tool, .. } => match tool {
                    ProjectTool::Uv => "uv",
                    ProjectTool::Poetry => "Poetry",
                    ProjectTool::Pdm => "PDM",
                    ProjectTool::Pip => "pip",
                },
                PipInstaller::Uv { .. } => "uv",
                PipInstaller::Pip { .. } | PipInstaller::Unknown => "pip",
            };
            match (&pip.installer, pip.env) {
                (PipInstaller::Project { dir: Some(dir), .. }, _) => {
                    format!("{tool}, as a dependency of the project {}", dir.display())
                }
                (PipInstaller::Project { dir: None, .. }, _) => {
                    format!("{tool}, in the environment {place}")
                }
                (_, PythonEnv::Pipx) => format!("pipx ({place})"),
                (_, PythonEnv::UvTool) => format!("uv tool ({place})"),
                (_, PythonEnv::Virtual) => format!("{tool}, in the virtual environment {place}"),
                (_, PythonEnv::Base) => format!("{tool}, in {place}"),
            }
        }
        Install::Npm(npm) => match &npm.scope {
            NpmScope::Global { prefix } => format!("npm, globally ({})", prefix.display()),
            NpmScope::Project { dir, tool, .. } => {
                let tool = match tool {
                    NodeTool::Npm => "npm",
                    NodeTool::Pnpm => "pnpm",
                    NodeTool::Yarn => "yarn",
                    NodeTool::Bun => "bun",
                };
                format!("{tool}, as a dependency of the project {}", dir.display())
            }
        },
        Install::Cargo(cargo) => format!("cargo install ({})", cargo.root.display()),
        Install::Installer(installer) => format!(
            "the installer script ({})",
            installer.cli.install_dir.display()
        ),
        Install::Homebrew(_) => "Homebrew".to_string(),
        Install::Msi(_) => "the Windows installer (MSI)".to_string(),
    }
}

fn unrecognized_message(probe: &Probe) -> String {
    let installer = if probe.windows {
        "powershell -ExecutionPolicy ByPass -c \"irm https://github.com/nautilus-env/nautilus/releases/latest/download/nautilus-orm-installer.ps1 | iex\""
    } else {
        "curl --proto '=https' --tlsv1.2 -LsSf https://github.com/nautilus-env/nautilus/releases/latest/download/nautilus-orm-installer.sh | sh"
    };
    format!(
        "Nautilus cannot tell how {} was installed, so it leaves it alone.\n\
         Update it the way you installed it:\n\
         \x20 pip        python -m pip install --upgrade {CLI_PACKAGE}\n\
         \x20 npm        npm install --global {NPM_PACKAGE}@latest\n\
         \x20 cargo      cargo install --locked {CLI_PACKAGE}\n\
         \x20 installer  {installer}\n\
         \x20 Homebrew   brew upgrade {CLI_PACKAGE}\n\
         or download it from {}",
        probe.exe.display(),
        crate::github_release::latest_release_page_url(GITHUB_REPO)
    )
}

fn print_field(label: &str, value: &str) {
    println!("  {:<15} {}", style(label).dim(), value);
}

fn print_commands(reason: &str, commands: &[String]) {
    println!();
    println!("  {reason}");
    println!();
    for command in commands {
        println!("    {command}");
    }
    println!();
}

#[cfg(test)]
mod tests {
    use super::{PYTHON_EXECUTABLE_ENV, Probe, unrecognized_message};
    use semver::Version;
    use std::path::PathBuf;

    #[test]
    fn the_python_wrapper_tells_the_binary_its_interpreter() {
        let wrapper = std::fs::read_to_string(format!(
            "{}/../../dist/pypi/nautilus-orm/nautilus/__main__.py",
            env!("CARGO_MANIFEST_DIR")
        ))
        .expect("the wrapper of the PyPI package");
        assert!(
            wrapper.contains(&format!(
                "env[\"{PYTHON_EXECUTABLE_ENV}\"] = sys.executable"
            )),
            "{wrapper}"
        );
    }

    #[test]
    fn an_unrecognized_binary_is_told_how_each_channel_updates() {
        let probe = Probe {
            exe: PathBuf::from("/opt/tools/nautilus"),
            windows: false,
            current: Version::parse("1.4.2").unwrap(),
            config_homes: Vec::new(),
            program_files: Vec::new(),
            python_executable: None,
        };
        let message = unrecognized_message(&probe);
        for expected in [
            "/opt/tools/nautilus",
            "python -m pip install --upgrade nautilus-orm",
            "npm install --global @y0gm4/nautilus-orm@latest",
            "cargo install --locked nautilus-orm",
            "nautilus-orm-installer.sh | sh",
            "brew upgrade nautilus-orm",
            "https://github.com/nautilus-env/nautilus/releases/latest",
        ] {
            assert!(message.contains(expected), "{expected} in {message}");
        }
    }
}
