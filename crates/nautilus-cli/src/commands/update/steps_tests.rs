use super::{Action, Plan, Step, Target, action, installer_one_liner};
use crate::{
    commands::update::{
        channel::{
            CargoInstall, CrateInstall, HomebrewInstall, Install, InstallerInstall, MsiInstall,
            NodeTool, NpmInstall, NpmScope, PipInstall, PipInstaller, Probe, ProjectTool,
            PythonEnv, ReceiptInstall,
        },
        registry::{Registry, RegistryPackage},
    },
    github_release::{GitHubRelease, GitHubReleaseAsset},
};
use semver::Version;
use std::path::{Path, PathBuf};

const SHA: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

fn release() -> GitHubRelease {
    let asset = |name: &str| GitHubReleaseAsset {
        name: name.to_string(),
        browser_download_url: format!(
            "https://github.com/nautilus-env/nautilus/releases/download/v2.0.0/{name}"
        ),
        digest: Some(format!("sha256:{SHA}")),
    };
    GitHubRelease {
        tag_name: "v2.0.0".to_string(),
        html_url: None,
        assets: [
            "nautilus-orm-installer.ps1",
            "nautilus-orm-installer.sh",
            "nautilus-orm-lsp-installer.ps1",
            "nautilus-orm-lsp-installer.sh",
            "nautilus-orm-x86_64-pc-windows-msvc.msi",
            "nautilus-orm-lsp-x86_64-pc-windows-msvc.msi",
        ]
        .into_iter()
        .map(asset)
        .collect(),
    }
}

fn probe(windows: bool) -> Probe {
    Probe {
        exe: PathBuf::from("/install/nautilus"),
        windows,
        current: Version::parse("1.4.2").unwrap(),
        config_homes: Vec::new(),
        program_files: Vec::new(),
        python_executable: None,
    }
}

fn plan_for(install: &Install, windows: bool) -> Plan {
    match action_for(install, windows, false) {
        Action::Run(plan) => plan,
        Action::Print { reason, .. } => panic!("expected a plan, got: {reason}"),
    }
}

fn printed_for(install: &Install) -> (String, Vec<String>) {
    match action_for(install, true, false) {
        Action::Print { reason, commands } => (reason, commands),
        Action::Run(plan) => panic!("expected printed commands, got {plan:?}"),
    }
}

fn action_for(install: &Install, windows: bool, explicit: bool) -> Action {
    try_action(install, windows, explicit).expect("an action")
}

fn try_action(install: &Install, windows: bool, explicit: bool) -> anyhow::Result<Action> {
    let version = Version::parse("2.0.0").unwrap();
    let release = release();
    action(
        install,
        Path::new("/install/nautilus"),
        &probe(windows),
        &Target {
            version: &version,
            explicit,
            release: &release,
        },
    )
}

fn displays(plan: &Plan) -> Vec<String> {
    plan.steps.iter().map(Step::display).collect()
}

fn pip(installer: PipInstaller) -> Install {
    Install::Pip(PipInstall {
        site_packages: PathBuf::from("/venv/Lib/site-packages"),
        env_root: Some(PathBuf::from("/venv")),
        env: PythonEnv::Virtual,
        installer,
        launcher: Some(PathBuf::from("/venv/Scripts/nautilus.exe")),
    })
}

#[test]
fn pip_installs_the_exact_version_with_the_environments_interpreter() {
    let plan = plan_for(
        &pip(PipInstaller::Pip {
            python: PathBuf::from("/my venv/Scripts/python.exe"),
        }),
        true,
    );
    assert_eq!(
        displays(&plan),
        [
            "\"/my venv/Scripts/python.exe\" -m pip install --disable-pip-version-check nautilus-orm==2.0.0"
        ]
    );
    assert_eq!(
        plan.packages,
        [RegistryPackage::new(Registry::PyPi, "nautilus-orm")]
    );
    assert_eq!(
        plan.replaced,
        [
            PathBuf::from("/install/nautilus"),
            PathBuf::from("/venv/Scripts/nautilus.exe")
        ]
    );
    assert!(!plan.updates_lsp);

    let plan = plan_for(
        &pip(PipInstaller::Uv {
            python: PathBuf::from("/venv/bin/python3"),
        }),
        false,
    );
    assert_eq!(
        displays(&plan),
        ["uv pip install --python /venv/bin/python3 nautilus-orm==2.0.0"]
    );
}

#[test]
fn a_python_project_or_an_unknown_interpreter_gets_the_command_printed() {
    let (reason, commands) = printed_for(&pip(PipInstaller::Project {
        dir: Some(PathBuf::from("/app")),
        tool: ProjectTool::Uv,
    }));
    assert!(reason.contains("pyproject.toml"), "{reason}");
    assert_eq!(commands, ["cd /app", "uv add \"nautilus-orm==2.0.0\""]);

    let (_, commands) = printed_for(&pip(PipInstaller::Project {
        dir: None,
        tool: ProjectTool::Poetry,
    }));
    assert_eq!(commands, ["poetry add \"nautilus-orm==2.0.0\""]);

    let (reason, commands) = printed_for(&pip(PipInstaller::Unknown));
    assert!(reason.contains("/venv/Lib/site-packages"), "{reason}");
    assert_eq!(commands, ["python -m pip install \"nautilus-orm==2.0.0\""]);
}

#[test]
fn a_global_npm_install_runs_npm_with_its_own_prefix() {
    let install = Install::Npm(NpmInstall {
        package: "@y0gm4/nautilus-orm".to_string(),
        scope: NpmScope::Global {
            prefix: PathBuf::from("/npm"),
        },
    });
    let plan = plan_for(&install, true);
    assert_eq!(
        displays(&plan),
        ["npm.cmd install --global --prefix /npm @y0gm4/nautilus-orm@2.0.0"]
    );
    assert_eq!(
        plan.packages,
        [RegistryPackage::new(Registry::Npm, "@y0gm4/nautilus-orm")]
    );
    assert_eq!(
        displays(&plan_for(&install, false)),
        ["npm install --global --prefix /npm @y0gm4/nautilus-orm@2.0.0"]
    );
}

#[test]
fn an_npm_project_dependency_gets_its_tools_command_printed() {
    let (reason, commands) = printed_for(&Install::Npm(NpmInstall {
        package: "@y0gm4/nautilus-orm".to_string(),
        scope: NpmScope::Project {
            dir: PathBuf::from("/app"),
            tool: NodeTool::Yarn,
            dev: true,
        },
    }));
    assert!(reason.contains("package.json"), "{reason}");
    assert_eq!(
        commands,
        ["cd /app", "yarn add --dev @y0gm4/nautilus-orm@2.0.0"]
    );
}

fn krate(name: &str, source: &str) -> CrateInstall {
    CrateInstall {
        name: name.to_string(),
        version: Version::parse("1.4.2").ok(),
        source: source.to_string(),
        features: vec!["tls-native-tls".to_string()],
        all_features: false,
        no_default_features: true,
    }
}

const CRATES_IO: &str = "registry+https://github.com/rust-lang/crates.io-index";

#[test]
fn cargo_reinstalls_the_cli_and_the_lsp_with_their_features_into_their_root() {
    let plan = plan_for(
        &Install::Cargo(CargoInstall {
            root: PathBuf::from("/cargo"),
            cli: krate("nautilus-orm", CRATES_IO),
            lsp: Some(krate("nautilus-orm-lsp", CRATES_IO)),
        }),
        true,
    );
    assert_eq!(
        displays(&plan),
        [
            "cargo install --root /cargo --locked --no-default-features --features tls-native-tls --version 2.0.0 nautilus-orm",
            "cargo install --root /cargo --locked --no-default-features --features tls-native-tls --version 2.0.0 nautilus-orm-lsp",
        ]
    );
    assert_eq!(
        plan.packages,
        [
            RegistryPackage::new(Registry::CratesIo, "nautilus-orm"),
            RegistryPackage::new(Registry::CratesIo, "nautilus-orm-lsp"),
        ]
    );
    assert_eq!(
        plan.replaced,
        [
            Path::new("/cargo").join("bin").join("nautilus.exe"),
            Path::new("/cargo").join("bin").join("nautilus-lsp.exe"),
        ]
    );
    assert!(plan.updates_lsp);
}

#[test]
fn a_crate_installed_from_elsewhere_than_crates_io_is_left_to_the_user() {
    let (reason, commands) = printed_for(&Install::Cargo(CargoInstall {
        root: PathBuf::from("/cargo"),
        cli: krate(
            "nautilus-orm",
            "path+file:///src/nautilus/crates/nautilus-cli",
        ),
        lsp: None,
    }));
    assert!(reason.contains("path+file:///src/nautilus"), "{reason}");
    assert_eq!(commands.len(), 1);
}

#[test]
fn the_installer_scripts_run_for_their_directory_and_keep_the_path_alone_when_asked() {
    let receipt = |dir: &str, modify_path: bool| ReceiptInstall {
        install_dir: PathBuf::from(dir),
        modify_path,
        version: Version::parse("1.4.2").ok(),
    };
    let install = Install::Installer(InstallerInstall {
        cli: receipt("/home/.cargo", false),
        lsp: Some(receipt("/tools", true)),
    });

    let plan = plan_for(&install, true);
    assert_eq!(
        displays(&plan),
        [
            "NAUTILUS_ORM_INSTALL_DIR=/home/.cargo NAUTILUS_ORM_NO_MODIFY_PATH=1 nautilus-orm-installer.ps1",
            "NAUTILUS_ORM_LSP_INSTALL_DIR=/tools nautilus-orm-lsp-installer.ps1",
        ]
    );
    assert!(
        plan.packages.is_empty(),
        "the scripts come with the release"
    );
    assert_eq!(
        plan.replaced,
        [
            Path::new("/home/.cargo").join("bin").join("nautilus.exe"),
            Path::new("/tools").join("bin").join("nautilus-lsp.exe"),
        ]
    );

    let Step::Installer { asset, .. } = &plan_for(&install, false).steps[0] else {
        panic!("expected an installer step");
    };
    assert_eq!(asset.name, "nautilus-orm-installer.sh");
}

#[test]
fn a_release_without_the_installer_script_is_an_error() {
    let version = Version::parse("2.0.0").unwrap();
    let mut release = release();
    release.assets.clear();
    let err = action(
        &Install::Installer(InstallerInstall {
            cli: ReceiptInstall {
                install_dir: PathBuf::from("/home/.cargo"),
                modify_path: true,
                version: None,
            },
            lsp: None,
        }),
        Path::new("/install/nautilus"),
        &probe(true),
        &Target {
            version: &version,
            explicit: false,
            release: &release,
        },
    )
    .expect_err("no script to run");
    assert!(
        err.to_string().contains("nautilus-orm-installer.ps1"),
        "{err}"
    );
}

#[test]
fn homebrew_upgrades_its_formulas_but_cannot_pick_a_version() {
    let install = Install::Homebrew(HomebrewInstall { lsp: true });
    assert_eq!(
        displays(&plan_for(&install, false)),
        ["brew upgrade nautilus-orm nautilus-orm-lsp"]
    );
    let err = try_action(&install, false, true).expect_err("an explicit version");
    assert!(err.to_string().contains("brew upgrade"), "{err}");
}

#[test]
fn the_msi_gets_its_download_checksum_and_msiexec_printed() {
    let (reason, commands) = printed_for(&Install::Msi(MsiInstall { lsp: true }));
    assert!(reason.contains("administrator"), "{reason}");
    assert_eq!(
        commands,
        [
            "Download https://github.com/nautilus-env/nautilus/releases/download/v2.0.0/nautilus-orm-x86_64-pc-windows-msvc.msi".to_string(),
            format!("Check it: (Get-FileHash nautilus-orm-x86_64-pc-windows-msvc.msi).Hash -eq \"{SHA}\""),
            "msiexec /i nautilus-orm-x86_64-pc-windows-msvc.msi /passive".to_string(),
            "Download https://github.com/nautilus-env/nautilus/releases/download/v2.0.0/nautilus-orm-lsp-x86_64-pc-windows-msvc.msi".to_string(),
            format!("Check it: (Get-FileHash nautilus-orm-lsp-x86_64-pc-windows-msvc.msi).Hash -eq \"{SHA}\""),
            "msiexec /i nautilus-orm-lsp-x86_64-pc-windows-msvc.msi /passive".to_string(),
        ]
    );
}

#[test]
fn the_installer_one_liner_names_the_version() {
    let version = Version::parse("2.0.0").unwrap();
    assert_eq!(
        installer_one_liner(false, &version),
        "curl --proto '=https' --tlsv1.2 -LsSf https://github.com/nautilus-env/nautilus/releases/download/v2.0.0/nautilus-orm-installer.sh | sh"
    );
    assert!(
        installer_one_liner(true, &version).contains("v2.0.0/nautilus-orm-installer.ps1 | iex")
    );
}
