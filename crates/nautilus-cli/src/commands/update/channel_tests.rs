use super::{
    Detection, Install, NodeTool, NpmScope, PipInstaller, Probe, ProjectTool, PythonEnv,
    PythonInfo, ReceiptInstall, detect, mentions_requirement, normalize,
};
use semver::Version;
use std::{
    fs,
    path::{Path, PathBuf},
};
use tempfile::TempDir;

fn probe(exe: &Path, windows: bool) -> Probe {
    Probe {
        exe: normalize(exe),
        windows,
        current: Version::parse("1.4.2").unwrap(),
        config_homes: Vec::new(),
        program_files: Vec::new(),
        python_executable: None,
    }
}

fn touch(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, "").unwrap();
}

fn write(path: &Path, contents: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, contents).unwrap();
}

fn no_python(_: &Path) -> Option<PythonInfo> {
    None
}

/// An interpreter at `python` that owns `site_packages`; every other one
/// answers for another environment.
fn python_owning(
    python: PathBuf,
    site_packages: PathBuf,
    has_pip: bool,
) -> impl Fn(&Path) -> Option<PythonInfo> {
    move |candidate: &Path| {
        Some(PythonInfo {
            site_dirs: vec![if normalize(candidate) == normalize(&python) {
                site_packages.clone()
            } else {
                PathBuf::from("/somewhere/else/site-packages")
            }],
            has_pip,
        })
    }
}

fn found(detection: Detection) -> Install {
    match detection {
        Detection::Found(install) => install,
        other => panic!("expected an install, got {other:?}"),
    }
}

/// A Windows virtual environment with the wrapper and the binary package.
fn windows_venv(root: &Path) -> (PathBuf, PathBuf) {
    let site_packages = root.join("Lib").join("site-packages");
    let exe = site_packages.join("nautilus").join("nautilus.exe");
    touch(&exe);
    fs::create_dir_all(site_packages.join("nautilus_orm-1.4.2.dist-info")).unwrap();
    fs::create_dir_all(site_packages.join("nautilus_orm_win_amd64-1.4.2.dist-info")).unwrap();
    touch(&root.join("pyvenv.cfg"));
    touch(&root.join("Scripts").join("python.exe"));
    touch(&root.join("Scripts").join("nautilus.exe"));
    (exe, site_packages)
}

#[test]
fn a_binary_in_a_cargo_target_directory_is_a_development_build() {
    let dir = TempDir::new().unwrap();
    for exe in [
        dir.path().join("target").join("debug").join("nautilus.exe"),
        dir.path()
            .join("target")
            .join("x86_64-unknown-linux-gnu")
            .join("release")
            .join("nautilus"),
    ] {
        touch(&exe);
        assert!(matches!(
            detect(&probe(&exe, true), &no_python),
            Detection::DevBuild
        ));
    }
}

#[test]
fn pip_in_a_windows_virtual_environment_runs_the_environments_python() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("venv");
    let (exe, site_packages) = windows_venv(&root);
    let python = root.join("Scripts").join("python.exe");

    let Install::Pip(pip) = found(detect(
        &probe(&exe, true),
        &python_owning(python.clone(), site_packages.clone(), true),
    )) else {
        panic!("expected pip");
    };
    assert_eq!(pip.env, PythonEnv::Virtual);
    assert_eq!(pip.installer, PipInstaller::Pip { python });
    assert_eq!(
        pip.launcher,
        Some(root.join("Scripts").join("nautilus.exe"))
    );
    assert_eq!(normalize(&pip.site_packages), normalize(&site_packages));
}

#[test]
fn the_wrappers_interpreter_comes_first_when_it_owns_the_site_packages() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("venv");
    let (exe, site_packages) = windows_venv(&root);
    let wrapper_python = dir.path().join("elsewhere").join("python.exe");
    touch(&wrapper_python);

    let mut owned = probe(&exe, true);
    owned.python_executable = Some(wrapper_python.clone());
    let Install::Pip(pip) = found(detect(
        &owned,
        &python_owning(wrapper_python.clone(), site_packages.clone(), true),
    )) else {
        panic!("expected pip");
    };
    assert_eq!(
        pip.installer,
        PipInstaller::Pip {
            python: wrapper_python.clone()
        }
    );

    let venv_python = root.join("Scripts").join("python.exe");
    let Install::Pip(pip) = found(detect(
        &owned,
        &python_owning(venv_python.clone(), site_packages, true),
    )) else {
        panic!("expected pip");
    };
    assert_eq!(
        pip.installer,
        PipInstaller::Pip {
            python: venv_python
        },
        "an interpreter of another environment is passed over"
    );
}

#[test]
fn pip_in_a_unix_virtual_environment_has_no_launcher_to_move() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("venv");
    let site_packages = root.join("lib").join("python3.12").join("site-packages");
    let exe = site_packages.join("nautilus").join("nautilus");
    touch(&exe);
    fs::create_dir_all(site_packages.join("nautilus_orm-1.4.2.dist-info")).unwrap();
    touch(&root.join("pyvenv.cfg"));
    let python = root.join("bin").join("python3");
    touch(&python);

    let Install::Pip(pip) = found(detect(
        &probe(&exe, false),
        &python_owning(python.clone(), site_packages, true),
    )) else {
        panic!("expected pip");
    };
    assert_eq!(pip.installer, PipInstaller::Pip { python });
    assert_eq!(pip.launcher, None);
}

#[test]
fn an_environment_without_pip_is_updated_with_uv_and_pipx_and_uv_tools_are_named() {
    let dir = TempDir::new().unwrap();
    for (home, marker, env) in [
        ("pipx/venvs", "pipx_metadata.json", PythonEnv::Pipx),
        ("uv/tools", "uv-receipt.toml", PythonEnv::UvTool),
    ] {
        let root = dir.path().join(home).join("nautilus-orm");
        let (exe, site_packages) = windows_venv(&root);
        touch(&root.join(marker));
        let python = root.join("Scripts").join("python.exe");

        let Install::Pip(pip) = found(detect(
            &probe(&exe, true),
            &python_owning(python.clone(), site_packages, env == PythonEnv::Pipx),
        )) else {
            panic!("expected pip");
        };
        assert_eq!(pip.env, env);
        let expected = if env == PythonEnv::Pipx {
            PipInstaller::Pip { python }
        } else {
            PipInstaller::Uv { python }
        };
        assert_eq!(pip.installer, expected);
    }
}

#[test]
fn no_interpreter_that_owns_the_site_packages_leaves_the_command_to_the_user() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("venv");
    let (exe, _) = windows_venv(&root);

    let Install::Pip(pip) = found(detect(&probe(&exe, true), &|_: &Path| {
        Some(PythonInfo {
            site_dirs: vec![PathBuf::from("/other")],
            has_pip: true,
        })
    })) else {
        panic!("expected pip");
    };
    assert_eq!(pip.installer, PipInstaller::Unknown);
}

#[test]
fn a_dependency_of_a_python_project_is_left_to_the_project_tool() {
    let dir = TempDir::new().unwrap();
    let project = dir.path().join("app");
    let (exe, _) = windows_venv(&project.join(".venv"));
    write(
        &project.join("pyproject.toml"),
        "[project]\nname = \"app\"\ndependencies = [\"Nautilus_ORM>=1.4\"]\n",
    );
    touch(&project.join("uv.lock"));

    let Install::Pip(pip) = found(detect(&probe(&exe, true), &no_python)) else {
        panic!("expected pip");
    };
    assert_eq!(
        pip.installer,
        PipInstaller::Project {
            dir: Some(project.clone()),
            tool: ProjectTool::Uv
        }
    );

    write(
        &project.join("pyproject.toml"),
        "[project]\ndependencies = [\"nautilus-orm-win-amd64\"]\n",
    );
    let Install::Pip(pip) = found(detect(&probe(&exe, true), &no_python)) else {
        panic!("expected pip");
    };
    assert_eq!(pip.installer, PipInstaller::Unknown);
}

#[test]
fn a_poetry_environment_outside_the_project_is_left_to_poetry() {
    let dir = TempDir::new().unwrap();
    let root = dir
        .path()
        .join("pypoetry")
        .join("virtualenvs")
        .join("app-x1y2-py3.12");
    let (exe, _) = windows_venv(&root);

    let Install::Pip(pip) = found(detect(&probe(&exe, true), &no_python)) else {
        panic!("expected pip");
    };
    assert_eq!(
        pip.installer,
        PipInstaller::Project {
            dir: None,
            tool: ProjectTool::Poetry
        }
    );
}

#[test]
fn requirements_are_matched_by_their_normalized_name() {
    assert!(mentions_requirement("nautilus-orm==2.0.0", "nautilus-orm"));
    assert!(mentions_requirement(
        "\"Nautilus.ORM >= 1\"",
        "nautilus-orm"
    ));
    assert!(mentions_requirement(
        "[tool.poetry.dependencies]\nnautilus_orm = \"^1.4\"",
        "nautilus-orm"
    ));
    assert!(!mentions_requirement(
        "nautilus-orm-win-amd64",
        "nautilus-orm"
    ));
    assert!(!mentions_requirement("my-nautilus-orm", "nautilus-orm"));
}

#[test]
fn npm_global_installs_name_their_prefix() {
    let dir = TempDir::new().unwrap();
    for (windows, prefix, modules) in [
        (
            true,
            dir.path().join("win"),
            dir.path().join("win").join("node_modules"),
        ),
        (
            false,
            dir.path().join("unix"),
            dir.path().join("unix").join("lib").join("node_modules"),
        ),
    ] {
        let package_dir = modules.join("@y0gm4").join("nautilus-orm");
        write(
            &package_dir.join("package.json"),
            r#"{"name":"@y0gm4/nautilus-orm","version":"1.4.2"}"#,
        );
        let exe = package_dir
            .join("node_modules")
            .join(".bin_real")
            .join(if windows { "nautilus.exe" } else { "nautilus" });
        touch(&exe);

        let Install::Npm(npm) = found(detect(&probe(&exe, windows), &no_python)) else {
            panic!("expected npm");
        };
        assert_eq!(npm.package, "@y0gm4/nautilus-orm");
        let NpmScope::Global { prefix: found } = npm.scope else {
            panic!("expected a global install");
        };
        assert_eq!(normalize(&found), normalize(&prefix));
    }
}

#[test]
fn npm_project_installs_know_their_tool_and_dependency_kind() {
    let dir = TempDir::new().unwrap();
    let project = dir.path().join("app");
    write(
        &project.join("package.json"),
        r#"{"devDependencies":{"@y0gm4/nautilus-orm":"^1.4.2"}}"#,
    );
    touch(&project.join("pnpm-lock.yaml"));
    let package_dir = project
        .join("node_modules")
        .join(".pnpm")
        .join("@y0gm4+nautilus-orm@1.4.2")
        .join("node_modules")
        .join("@y0gm4")
        .join("nautilus-orm");
    write(
        &package_dir.join("package.json"),
        r#"{"name":"@y0gm4/nautilus-orm"}"#,
    );
    let exe = package_dir
        .join("node_modules")
        .join(".bin_real")
        .join("nautilus");
    touch(&exe);

    let Install::Npm(npm) = found(detect(&probe(&exe, false), &no_python)) else {
        panic!("expected npm");
    };
    let NpmScope::Project { dir, tool, dev } = npm.scope else {
        panic!("expected a project install");
    };
    assert_eq!(normalize(&dir), normalize(&project));
    assert_eq!(tool, NodeTool::Pnpm);
    assert!(dev);
}

fn crates2(entries: &[(&str, &str)]) -> String {
    let installs: Vec<String> = entries
        .iter()
        .map(|(key, bin)| {
            format!(
                r#""{key}":{{"version_req":null,"bins":["{bin}"],"features":["tls-native-tls"],"all_features":false,"no_default_features":true,"profile":"release"}}"#
            )
        })
        .collect();
    format!(r#"{{"installs":{{{}}}}}"#, installs.join(","))
}

const CRATES_IO: &str = "(registry+https://github.com/rust-lang/crates.io-index)";

#[test]
fn cargo_installs_keep_their_features_and_bring_the_lsp_along() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("cargo");
    let exe = root.join("bin").join("nautilus.exe");
    touch(&exe);
    touch(&root.join("bin").join("nautilus-lsp.exe"));
    write(
        &root.join(".crates2.json"),
        &crates2(&[
            (&format!("nautilus-orm 1.4.2 {CRATES_IO}"), "nautilus.exe"),
            (
                &format!("nautilus-orm-lsp 1.4.2 {CRATES_IO}"),
                "nautilus-lsp.exe",
            ),
        ]),
    );

    let Install::Cargo(cargo) = found(detect(&probe(&exe, true), &no_python)) else {
        panic!("expected cargo");
    };
    assert_eq!(normalize(&cargo.root), normalize(&root));
    assert_eq!(cargo.cli.name, "nautilus-orm");
    assert_eq!(cargo.cli.version, Some(Version::parse("1.4.2").unwrap()));
    assert!(cargo.cli.is_from_crates_io());
    assert_eq!(cargo.cli.features, ["tls-native-tls"]);
    assert!(cargo.cli.no_default_features);
    assert_eq!(
        cargo.lsp.as_ref().map(|lsp| lsp.name.as_str()),
        Some("nautilus-orm-lsp")
    );

    fs::remove_file(root.join("bin").join("nautilus-lsp.exe")).unwrap();
    let Install::Cargo(cargo) = found(detect(&probe(&exe, true), &no_python)) else {
        panic!("expected cargo");
    };
    assert!(
        cargo.lsp.is_none(),
        "a recorded LSP whose binary is gone is left out"
    );
}

fn receipt(prefix: &Path, binary: &str, version: &str) -> String {
    serde_json::json!({
        "binaries": [binary],
        "install_layout": "cargo-home",
        "install_prefix": prefix,
        "modify_path": false,
        "provider": {"source": "cargo-dist", "version": "0.31.0"},
        "version": version,
    })
    .to_string()
}

#[test]
fn installer_receipts_name_the_install_directory_of_the_cli_and_the_lsp() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("home");
    let config = dir.path().join("config");
    let exe = root.join("bin").join("nautilus.exe");
    touch(&exe);
    touch(&root.join("bin").join("nautilus-lsp.exe"));
    write(
        &config
            .join("nautilus-orm")
            .join("nautilus-orm-receipt.json"),
        &receipt(&root, "nautilus.exe", "1.4.2"),
    );
    write(
        &config
            .join("nautilus-orm-lsp")
            .join("nautilus-orm-lsp-receipt.json"),
        &receipt(&root.join("bin"), "nautilus-lsp.exe", "1.4.2"),
    );

    let mut with_receipts = probe(&exe, true);
    with_receipts.config_homes = vec![dir.path().join("unused"), config];
    let Install::Installer(installer) = found(detect(&with_receipts, &no_python)) else {
        panic!("expected the installer");
    };
    assert_eq!(normalize(&installer.cli.install_dir), normalize(&root));
    assert!(!installer.cli.modify_path);
    assert_eq!(
        installer.cli.version,
        Some(Version::parse("1.4.2").unwrap())
    );
    let lsp: ReceiptInstall = installer.lsp.expect("the LSP receipt");
    assert_eq!(normalize(&lsp.install_dir), normalize(&root));
}

#[test]
fn a_receipt_for_another_directory_does_not_claim_the_binary() {
    let dir = TempDir::new().unwrap();
    let exe = dir.path().join("home").join("bin").join("nautilus.exe");
    touch(&exe);
    let config = dir.path().join("config");
    write(
        &config
            .join("nautilus-orm")
            .join("nautilus-orm-receipt.json"),
        &receipt(&dir.path().join("other"), "nautilus.exe", "1.4.2"),
    );

    let mut with_receipt = probe(&exe, true);
    with_receipt.config_homes = vec![config];
    assert!(matches!(
        detect(&with_receipt, &no_python),
        Detection::Unrecognized
    ));
}

#[test]
fn cargo_and_the_installer_in_one_directory_are_told_apart_by_the_running_version() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("cargo");
    let config = dir.path().join("config");
    let exe = root.join("bin").join("nautilus.exe");
    touch(&exe);

    let setup = |cargo_version: &str, receipt_version: &str| {
        write(
            &root.join(".crates2.json"),
            &crates2(&[(
                &format!("nautilus-orm {cargo_version} {CRATES_IO}"),
                "nautilus.exe",
            )]),
        );
        write(
            &config
                .join("nautilus-orm")
                .join("nautilus-orm-receipt.json"),
            &receipt(&root, "nautilus.exe", receipt_version),
        );
        let mut both = probe(&exe, true);
        both.config_homes = vec![config.clone()];
        detect(&both, &no_python)
    };

    assert!(matches!(
        setup("1.2.3", "1.4.2"),
        Detection::Found(Install::Installer(_))
    ));
    assert!(matches!(
        setup("1.4.2", "1.2.3"),
        Detection::Found(Install::Cargo(_))
    ));
    assert!(matches!(
        setup("1.4.2", "1.4.2"),
        Detection::Ambiguous { .. }
    ));
}

#[test]
fn homebrew_and_the_msi_are_recognised_by_their_directories() {
    let dir = TempDir::new().unwrap();
    let cellar = dir.path().join("Cellar");
    let exe = cellar
        .join("nautilus-orm")
        .join("1.4.2")
        .join("bin")
        .join("nautilus");
    touch(&exe);
    fs::create_dir_all(cellar.join("nautilus-orm-lsp").join("1.4.2")).unwrap();
    let Install::Homebrew(homebrew) = found(detect(&probe(&exe, false), &no_python)) else {
        panic!("expected Homebrew");
    };
    assert!(homebrew.lsp);

    let program_files = dir.path().join("Program Files");
    let exe = program_files
        .join("nautilus-orm")
        .join("bin")
        .join("nautilus.exe");
    touch(&exe);
    touch(
        &program_files
            .join("nautilus-orm-lsp")
            .join("bin")
            .join("nautilus-lsp.exe"),
    );
    let mut machine = probe(&exe, true);
    machine.program_files = vec![program_files];
    let Install::Msi(msi) = found(detect(&machine, &no_python)) else {
        panic!("expected the MSI");
    };
    assert!(msi.lsp);

    machine.windows = false;
    assert!(matches!(
        detect(&machine, &no_python),
        Detection::Unrecognized
    ));
}

#[test]
fn a_binary_no_channel_claims_is_unrecognized() {
    let dir = TempDir::new().unwrap();
    for exe in [
        dir.path().join("tools").join("nautilus.exe"),
        dir.path().join("bin").join("nautilus.exe"),
        dir.path().join("nautilus").join("nautilus.exe"),
    ] {
        touch(&exe);
        assert!(matches!(
            detect(&probe(&exe, true), &no_python),
            Detection::Unrecognized
        ));
    }
}
