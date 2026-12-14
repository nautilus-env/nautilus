use clap::{Subcommand, ValueEnum};
use nautilus_migrate::{EnumLabelRename, PullNameCase, PullNamingOptions};

mod drop;
mod pull;
mod push;
mod reset;
mod seed;
mod status;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum)]
pub enum PullNameCaseArg {
    /// Preserve the current `db pull` naming behaviour.
    #[default]
    Auto,
    /// Render logical names in `snake_case`.
    Snake,
    /// Render logical names in `PascalCase`.
    Pascal,
}

impl From<PullNameCaseArg> for PullNameCase {
    fn from(value: PullNameCaseArg) -> Self {
        match value {
            PullNameCaseArg::Auto => PullNameCase::Auto,
            PullNameCaseArg::Snake => PullNameCase::Snake,
            PullNameCaseArg::Pascal => PullNameCase::Pascal,
        }
    }
}

fn pull_naming_options(
    model_case: PullNameCaseArg,
    field_case: PullNameCaseArg,
) -> PullNamingOptions {
    PullNamingOptions {
        model_case: model_case.into(),
        field_case: field_case.into(),
    }
}

#[derive(Subcommand)]
pub enum DbCommand {
    /// Push the current schema state to the database, creating or updating tables
    Push {
        /// Path to the schema file (auto-detect the .nautilus schema root if not specified)
        #[arg(short, long)]
        schema: Option<String>,

        /// Database URL (overrides schema datasource direct_url/url and DATABASE_URL)
        #[arg(long)]
        database_url: Option<String>,

        /// Skip interactive confirmation for destructive changes (CI/non-interactive mode)
        #[arg(long)]
        accept_data_loss: bool,

        /// Rename a stored enum label in place, as ENUM.OLD=NEW, when a variant's @map changed (repeatable)
        #[arg(long = "rename-enum-label", value_name = "ENUM.OLD=NEW")]
        rename_enum_label: Vec<EnumLabelRename>,

        /// Apply schema changes without triggering client generation afterwards
        #[arg(long)]
        no_generate: bool,
    },
    /// Show pending schema changes without applying them (dry-run diff)
    Status {
        /// Path to the schema file (auto-detect the .nautilus schema root if not specified)
        #[arg(short, long)]
        schema: Option<String>,

        /// Database URL (overrides schema datasource direct_url/url and DATABASE_URL)
        #[arg(long)]
        database_url: Option<String>,

        /// Exit with status 1 when changes are pending, so CI can fail on drift
        #[arg(long)]
        exit_code: bool,
    },
    /// Introspect live database and write an equivalent .nautilus schema file
    Pull {
        /// Path to the schema file (used to read the datasource URL if not provided explicitly; auto-detects the .nautilus schema root if omitted)
        #[arg(short, long)]
        schema: Option<String>,

        /// Database URL (overrides schema datasource direct_url/url and DATABASE_URL)
        #[arg(long)]
        database_url: Option<String>,

        /// Output file path (default: pulled.nautilus)
        #[arg(short, long)]
        output: Option<String>,

        /// Logical naming mode for generated model names.
        #[arg(long, value_enum, default_value_t = PullNameCaseArg::Auto)]
        model_case: PullNameCaseArg,

        /// Logical naming mode for generated field names.
        #[arg(long, value_enum, default_value_t = PullNameCaseArg::Auto)]
        field_case: PullNameCaseArg,
    },
    /// Drop tables except @@external and @@ignore models and clear migration history
    Drop {
        /// Path to the schema file (auto-detect the .nautilus schema root if not specified)
        #[arg(short, long)]
        schema: Option<String>,

        /// Database URL (overrides schema datasource direct_url/url and DATABASE_URL)
        #[arg(long)]
        database_url: Option<String>,

        /// Skip interactive confirmation (ALL DATA WILL BE LOST)
        #[arg(long)]
        force: bool,

        /// Permit this command to target a non-local database
        #[arg(long)]
        allow_remote: bool,
    },
    /// Drop tables except @@external and @@ignore models, then re-push the schema
    Reset {
        /// Path to the schema file (auto-detect the .nautilus schema root if not specified)
        #[arg(short, long)]
        schema: Option<String>,

        /// Database URL (overrides schema datasource direct_url/url and DATABASE_URL)
        #[arg(long)]
        database_url: Option<String>,

        /// Skip interactive confirmation (ALL DATA WILL BE LOST)
        #[arg(long)]
        force: bool,

        /// Permit this command to target a non-local database
        #[arg(long)]
        allow_remote: bool,

        /// Clear the same tables while keeping their structure
        #[arg(long)]
        only_data: bool,
    },
    /// Run a SQL seed script against the database
    Seed {
        /// Path to the SQL seed file
        file: String,

        /// Path to the schema file (auto-detect the .nautilus schema root if not specified)
        #[arg(short, long)]
        schema: Option<String>,

        /// Database URL (overrides the schema datasource and DATABASE_URL)
        #[arg(long)]
        database_url: Option<String>,
    },
}

impl DbCommand {
    /// The `--schema` override used to find the `.env` file.
    pub fn schema(&self) -> Option<&str> {
        match self {
            DbCommand::Push { schema, .. }
            | DbCommand::Status { schema, .. }
            | DbCommand::Pull { schema, .. }
            | DbCommand::Drop { schema, .. }
            | DbCommand::Reset { schema, .. }
            | DbCommand::Seed { schema, .. } => schema.as_deref(),
        }
    }
}

pub async fn run(cmd: DbCommand) -> anyhow::Result<()> {
    match cmd {
        DbCommand::Push {
            schema,
            database_url,
            accept_data_loss,
            rename_enum_label,
            no_generate,
        } => {
            push::run(
                schema,
                database_url,
                accept_data_loss,
                &rename_enum_label,
                no_generate,
            )
            .await
        }
        DbCommand::Status {
            schema,
            database_url,
            exit_code,
        } => status::run(schema, database_url, exit_code).await,
        DbCommand::Pull {
            schema,
            database_url,
            output,
            model_case,
            field_case,
        } => {
            pull::run(
                schema,
                database_url,
                output,
                pull_naming_options(model_case, field_case),
            )
            .await
        }
        DbCommand::Drop {
            schema,
            database_url,
            force,
            allow_remote,
        } => drop::run(schema, database_url, force, allow_remote).await,
        DbCommand::Reset {
            schema,
            database_url,
            force,
            allow_remote,
            only_data,
        } => reset::run(schema, database_url, force, allow_remote, only_data).await,
        DbCommand::Seed {
            file,
            schema,
            database_url,
        } => seed::run(file, schema, database_url).await,
    }
}
