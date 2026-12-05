#![deny(unsafe_code)]

use clap::{Parser, Subcommand};

mod commands;
mod context;
mod github_release;
mod local_paths;
#[cfg(test)]
mod test_support;
mod tui;
mod update_check;

#[derive(Parser)]
#[command(
    name = "nautilus",
    about = "Nautilus ORM CLI",
    version,
    propagate_version = true
)]
struct Cli {
    /// Skip the best-effort GitHub release version check
    #[arg(long, global = true)]
    no_update_check: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Database management commands (push, status, ...)
    Db {
        #[command(subcommand)]
        subcommand: commands::db::DbCommand,
    },
    /// Generate client code from a schema file
    Generate {
        /// Path to the schema file (auto-detect the .nautilus schema root if not specified)
        #[arg(long)]
        schema: Option<String>,
        /// Also install the generated client into the shared
        /// `site-packages` / `node_modules` location
        #[arg(long)]
        install: bool,
        /// Skip package installation after generation
        #[arg(long)]
        no_install: bool,
        /// Verbose output
        #[arg(short, long)]
        verbose: bool,
        /// (Rust only) Generate the client as a crate of its own Cargo workspace
        /// instead of adding it to the workspace that contains the output.
        #[arg(long)]
        standalone: bool,
    },
    /// Validate a schema file without generating code
    Validate {
        /// Path to the schema file (auto-detect the .nautilus schema root if not specified)
        #[arg(long)]
        schema: Option<String>,
    },
    /// Engine runtime - used internally by client libraries
    Engine {
        #[command(subcommand)]
        subcommand: commands::engine::EngineCommand,
    },
    /// Format (canonically indent) a .nautilus schema file in-place
    Format {
        /// Path to the schema file (auto-detect the .nautilus schema root if not specified)
        #[arg(long)]
        schema: Option<String>,
    },
    /// Manage versioned SQL migration files (generate, apply, rollback, status)
    Migrate(commands::migrate::MigrateArgs),
    /// Python integration - install or remove the site-packages .pth shim
    Python {
        #[command(subcommand)]
        subcommand: commands::python::PythonCommand,
    },
    /// Manage the Nautilus Studio Next.js app checkout/build and launch it
    Studio(commands::studio::StudioArgs),
    /// Update nautilus with the channel that installed it (pip, npm, cargo, installer, ...)
    Update(commands::update::UpdateArgs),
}

impl Command {
    fn skips_update_check(&self) -> bool {
        matches!(
            self,
            Command::Engine {
                subcommand: commands::engine::EngineCommand::Serve { .. }
            } | Command::Update(_)
        )
    }

    /// The `--schema` of a command that reads the `.env` beside its schema, or
    /// `None` for one that reads no `.env`.
    fn dotenv_schema(&self) -> Option<Option<&str>> {
        match self {
            Command::Db { subcommand } => subcommand.dotenv_schema(),
            Command::Migrate(args) => Some(args.command.schema()),
            Command::Generate { .. }
            | Command::Validate { .. }
            | Command::Engine { .. }
            | Command::Format { .. }
            | Command::Python { .. }
            | Command::Studio(_)
            | Command::Update(_) => None,
        }
    }
}

fn main() {
    let cli = Cli::parse();

    if let Some(schema_arg) = cli.command.dotenv_schema() {
        let env = context::environment::CommandEnv::from_process();
        for (key, value) in context::schema::dotenv_entries(schema_arg, &env) {
            // SAFETY: the runtime is built below, so no other thread exists yet
            // that could read the environment while it changes.
            #[allow(unsafe_code)]
            unsafe {
                std::env::set_var(key, value);
            }
        }
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("Failed building the Runtime");

    if let Err(e) = runtime.block_on(run(cli)) {
        tui::print_fatal_error(&tui::format_error_chain(&e));
        std::process::exit(1);
    }
}

async fn run(cli: Cli) -> anyhow::Result<()> {
    let serves_engine = matches!(
        cli.command,
        Command::Engine {
            subcommand: commands::engine::EngineCommand::Serve { .. }
        }
    );
    if cfg!(windows) && !serves_engine {
        commands::update::remove_leftovers();
    }
    if !cli.no_update_check && !cli.command.skips_update_check() {
        let _ = tokio::task::spawn_blocking(update_check::check_for_update).await;
    }

    match cli.command {
        Command::Db { subcommand } => commands::db::run(subcommand).await,
        Command::Generate {
            schema,
            install,
            no_install,
            verbose,
            standalone,
        } => tokio::task::spawn_blocking(move || {
            commands::generate::run_generate(schema, install, no_install, verbose, standalone)
        })
        .await
        .unwrap_or_else(|e| Err(anyhow::anyhow!("Task error: {}", e))),
        Command::Validate { schema } => {
            tokio::task::spawn_blocking(move || commands::generate::run_validate(schema))
                .await
                .unwrap_or_else(|e| Err(anyhow::anyhow!("Task error: {}", e)))
        }
        Command::Engine { subcommand } => commands::engine::run(subcommand).await,
        Command::Format { schema } => commands::format::run(schema).await,
        Command::Migrate(args) => commands::migrate::run(args).await,
        Command::Python { subcommand } => commands::python::run(subcommand).await,
        Command::Studio(args) => commands::studio::run(args).await,
        Command::Update(args) => commands::update::run(args).await,
    }
}

#[cfg(test)]
mod tests {
    use super::{Cli, Command};
    use crate::commands::db::DbCommand;
    use clap::{CommandFactory, Parser};

    fn top_level_help() -> String {
        Cli::command().render_long_help().to_string()
    }

    fn help_for(subcommand: &str) -> String {
        let mut cmd = Cli::command();
        cmd.find_subcommand_mut(subcommand)
            .expect("subcommand should exist")
            .render_long_help()
            .to_string()
    }

    fn crate_readme() -> String {
        std::fs::read_to_string(format!("{}/README.md", env!("CARGO_MANIFEST_DIR")))
            .expect("failed to read CLI README")
    }

    fn workspace_readme() -> String {
        std::fs::read_to_string(format!("{}/../../README.md", env!("CARGO_MANIFEST_DIR")))
            .expect("failed to read workspace README")
    }

    fn help_for_nested(parent: &str, child: &str) -> String {
        let mut cmd = Cli::command();
        cmd.find_subcommand_mut(parent)
            .expect("parent subcommand should exist")
            .find_subcommand_mut(child)
            .expect("child subcommand should exist")
            .render_long_help()
            .to_string()
    }

    #[test]
    fn the_db_and_migrate_commands_read_the_dotenv_beside_their_schema() {
        let dotenv_schema = |args: &[&str]| {
            let cli = Cli::try_parse_from(std::iter::once("nautilus").chain(args.iter().copied()))
                .expect("arguments should parse");
            cli.command
                .dotenv_schema()
                .map(|schema| schema.map(str::to_string))
        };

        for command in [
            &["db", "push"][..],
            &["db", "status"],
            &["db", "pull"],
            &["db", "drop"],
            &["db", "reset"],
            &["migrate", "generate"],
            &["migrate", "apply"],
            &["migrate", "rollback"],
            &["migrate", "resolve", "--applied", "001_init"],
            &["migrate", "status"],
        ] {
            let with_schema = [command, &["--schema", "app/schema.nautilus"]].concat();
            assert_eq!(
                dotenv_schema(&with_schema),
                Some(Some("app/schema.nautilus".to_string())),
                "{command:?}"
            );
            assert_eq!(dotenv_schema(command), Some(None), "{command:?}");
        }

        for command in [
            &["db", "seed", "seed.sql"][..],
            &["generate"],
            &["validate"],
            &["format"],
            &["engine", "serve"],
            &["update"],
        ] {
            assert_eq!(dotenv_schema(command), None, "{command:?}");
        }
    }

    #[test]
    fn migrate_resolve_requires_exactly_one_resolution() {
        let resolve = |args: &[&str]| {
            Cli::try_parse_from(
                ["nautilus", "migrate", "resolve"]
                    .into_iter()
                    .chain(args.iter().copied()),
            )
        };
        assert!(resolve(&[]).is_err());
        assert!(resolve(&["--applied"]).is_err());
        assert!(resolve(&["--applied", "001_init", "--rolled-back", "001_init"]).is_err());
        assert!(resolve(&["--applied", "001_init"]).is_ok());
        assert!(resolve(&["--rolled-back", "001_init"]).is_ok());
    }

    #[test]
    fn generate_help_mentions_schema_flag_not_positional_argument() {
        let help = help_for("generate");
        assert!(help.contains("--schema <SCHEMA>"));
        assert!(help.contains("auto-detect the .nautilus schema root if not specified"));
        assert!(!help.contains("Usage: nautilus.exe generate <SCHEMA>"));
    }

    #[test]
    fn format_help_mentions_schema_auto_detection() {
        let help = help_for("format");
        assert!(help.contains("--schema <SCHEMA>"));
        assert!(help.contains("auto-detect the .nautilus schema root if not specified"));
    }

    #[test]
    fn db_help_mentions_no_generate_on_push() {
        let help = help_for_nested("db", "push");
        assert!(help.contains("auto-detect the .nautilus schema root if not specified"));
        assert!(help.contains("--no-generate"));
    }

    #[tokio::test]
    async fn destructive_db_commands_require_remote_access_even_with_force() {
        let dir = tempfile::tempdir().expect("temp dir");
        let schema = dir.path().join("schema.nautilus");
        std::fs::write(&schema, "model User { id Int @id }\n").expect("write schema");

        for (command, only_data, url) in [
            ("drop", false, "mysql://admin:secret@db.invalid/app"),
            (
                "reset",
                false,
                "postgres://admin:secret@localhost/app?host=db.invalid&hostaddr=192.0.2.1",
            ),
            (
                "reset",
                true,
                "postgres://admin:secret@localhost/app?hostaddr=192.0.2.1",
            ),
        ] {
            assert!(help_for_nested("db", command).contains("--allow-remote"));
            let mut args = vec![
                "nautilus",
                "db",
                command,
                "--schema",
                schema.to_str().expect("UTF-8 schema path"),
                "--database-url",
                url,
                "--force",
            ];
            if only_data {
                args.push("--only-data");
            }
            let cli = Cli::try_parse_from(args).expect("valid arguments");
            let Command::Db { subcommand } = cli.command else {
                panic!("expected a db command");
            };
            let error = crate::commands::db::run(subcommand)
                .await
                .expect_err("remote db command should fail");
            let message = format!("{error:#}");
            assert!(message.contains("require --allow-remote"), "{message}");
            assert!(!message.contains("secret"), "{message}");
        }
    }

    #[test]
    fn db_pull_help_mentions_case_flags() {
        let help = help_for_nested("db", "pull");
        assert!(help.contains("auto-detects the .nautilus schema root if omitted"));
        assert!(help.contains("--model-case <MODEL_CASE>"));
        assert!(help.contains("--field-case <FIELD_CASE>"));
        assert!(help.contains("auto"));
        assert!(help.contains("snake"));
        assert!(help.contains("pascal"));
    }

    #[test]
    fn db_status_accepts_an_exit_code_flag_for_ci() {
        let help = help_for_nested("db", "status");
        assert!(help.contains("--exit-code"));

        let cli = Cli::try_parse_from(["nautilus", "db", "status", "--exit-code"])
            .expect("db status --exit-code should parse");
        match cli.command {
            Command::Db {
                subcommand: DbCommand::Status { exit_code, .. },
            } => assert!(exit_code),
            _ => panic!("expected db status"),
        }
    }

    #[test]
    fn migrate_generate_help_mentions_schema_auto_detection() {
        let help = help_for_nested("migrate", "generate");
        assert!(help.contains("auto-detect the .nautilus schema root if not specified"));
    }

    #[test]
    fn engine_serve_help_mentions_schema_auto_detection() {
        let help = help_for_nested("engine", "serve");
        assert!(help.contains("auto-detect the .nautilus schema root if not specified"));
    }

    #[test]
    fn top_level_help_mentions_engine_python_and_studio_commands() {
        let help = top_level_help();
        assert!(help.contains("engine"));
        assert!(help.contains("python"));
        assert!(help.contains("studio"));
    }

    #[test]
    fn cli_accepts_global_no_update_check_flag() {
        let cli = Cli::try_parse_from(["nautilus", "--no-update-check", "validate"])
            .expect("global update-check opt-out should parse");

        assert!(cli.no_update_check);
        assert!(matches!(cli.command, Command::Validate { schema: None }));
    }

    #[test]
    fn engine_serve_skips_update_check() {
        let cli = Cli::try_parse_from(["nautilus", "engine", "serve"])
            .expect("engine serve should parse");

        assert!(cli.command.skips_update_check());
    }

    #[test]
    fn update_takes_an_optional_version_and_skips_the_update_check() {
        let parse = |args: &[&str]| {
            let cli = Cli::try_parse_from(std::iter::once("nautilus").chain(args.iter().copied()))
                .expect("update should parse");
            assert!(cli.command.skips_update_check());
            match cli.command {
                Command::Update(args) => args,
                other => panic!(
                    "expected update command, got {:?}",
                    std::mem::discriminant(&other)
                ),
            }
        };

        let latest = parse(&["update"]);
        assert_eq!(latest.target_version, None);
        assert!(!latest.check && !latest.yes);

        let chosen = parse(&["update", "2.0.1", "--check", "-y"]);
        assert_eq!(chosen.target_version.as_deref(), Some("2.0.1"));
        assert!(chosen.check && chosen.yes);
    }

    #[test]
    fn generate_rejects_positional_schema_path() {
        let err = match Cli::try_parse_from(["nautilus", "generate", "schema.nautilus"]) {
            Ok(_) => panic!("positional schema path should be rejected"),
            Err(err) => err,
        };
        assert!(
            err.to_string()
                .contains("unexpected argument 'schema.nautilus'")
        );
    }

    #[test]
    fn generate_accepts_schema_flag() {
        let cli = Cli::try_parse_from(["nautilus", "generate", "--schema", "schema.nautilus"])
            .expect("schema flag should parse");

        match cli.command {
            Command::Generate { schema, .. } => {
                assert_eq!(schema.as_deref(), Some("schema.nautilus"));
            }
            other => panic!(
                "expected generate command, got {:?}",
                std::mem::discriminant(&other)
            ),
        }
    }

    #[test]
    fn db_push_accepts_no_generate_flag() {
        let cli = Cli::try_parse_from([
            "nautilus",
            "db",
            "push",
            "--schema",
            "schema.nautilus",
            "--no-generate",
        ])
        .expect("db push --no-generate should parse");

        match cli.command {
            Command::Db { subcommand } => match subcommand {
                DbCommand::Push {
                    schema,
                    no_generate,
                    ..
                } => {
                    assert_eq!(schema.as_deref(), Some("schema.nautilus"));
                    assert!(no_generate);
                }
                other => panic!(
                    "expected db push command, got {:?}",
                    std::mem::discriminant(&other)
                ),
            },
            other => panic!(
                "expected db command, got {:?}",
                std::mem::discriminant(&other)
            ),
        }
    }

    #[test]
    fn db_pull_accepts_name_case_flags() {
        let cli = Cli::try_parse_from([
            "nautilus",
            "db",
            "pull",
            "--model-case",
            "pascal",
            "--field-case",
            "snake",
        ])
        .expect("db pull naming flags should parse");

        match cli.command {
            Command::Db { subcommand } => match subcommand {
                DbCommand::Pull {
                    model_case,
                    field_case,
                    ..
                } => {
                    assert_eq!(format!("{model_case:?}"), "Pascal");
                    assert_eq!(format!("{field_case:?}"), "Snake");
                }
                other => panic!(
                    "expected db pull command, got {:?}",
                    std::mem::discriminant(&other)
                ),
            },
            other => panic!(
                "expected db command, got {:?}",
                std::mem::discriminant(&other)
            ),
        }
    }

    #[test]
    fn studio_help_mentions_supported_flags() {
        let help = help_for("studio");
        assert!(help.contains("--update"));
        assert!(help.contains("--uninstall"));
    }

    #[test]
    fn studio_accepts_update_flag() {
        let cli = Cli::try_parse_from(["nautilus", "studio", "--update"])
            .expect("studio flags should parse");

        match cli.command {
            Command::Studio(args) => {
                assert!(args.update);
                assert!(!args.uninstall);
            }
            other => panic!(
                "expected studio command, got {:?}",
                std::mem::discriminant(&other)
            ),
        }
    }

    #[test]
    fn cli_readme_tracks_local_generation_and_python_shim_behavior() {
        let readme = crate_readme();
        assert!(readme.contains("`nautilus-client-py`"));
        assert!(readme.contains("`nautilus-client-js`"));
        assert!(readme.contains("`nautilus-client-java`"));
        assert!(readme.contains("mode = \"jar\""));
        assert!(
            readme.contains("The normal workflow is to import the generated `output` directory")
        );
        assert!(readme.contains("it does not install or publish generated ORM clients"));
    }

    #[test]
    fn workspace_readme_tracks_current_public_cli_surface() {
        let readme = workspace_readme();
        assert!(readme.contains("| `engine serve` |"));
        assert!(readme.contains("| `python install`, `python uninstall` |"));
        assert!(readme.contains("| `studio` |"));
        assert!(
            readme.contains(
                "| `db push`, `db status`, `db pull`, `db drop`, `db reset`, `db seed` |"
            )
        );
        assert!(
            readme.contains("Generated clients are local build artifacts, not registry packages.")
        );
        assert!(readme.contains("#### Java"));
        assert!(readme.contains("### Java generator setup"));
    }
}
