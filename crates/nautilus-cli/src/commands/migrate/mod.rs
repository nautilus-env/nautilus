use anyhow::{Context, ensure};
use clap::Subcommand;
use nautilus_migrate::{EnumLabelRename, Migration, MigrationSession};

pub mod apply;
pub mod generate;
mod resolve;
pub mod rollback;
pub mod status;

/// Manage versioned SQL migration files.
#[derive(clap::Args)]
pub struct MigrateArgs {
    #[command(subcommand)]
    pub command: MigrateCommand,
}

#[derive(Subcommand)]
pub enum MigrateCommand {
    /// Create a new migration file from the current schema diff.
    Generate {
        /// Human-readable label for this migration (e.g. "add_users").
        label: Option<String>,

        /// Generate an initial migration from an empty schema without connecting to a database.
        #[arg(long)]
        baseline: bool,

        /// Path to the schema file (auto-detect the .nautilus schema root if not specified).
        #[arg(short, long)]
        schema: Option<String>,

        /// Database URL (overrides schema datasource direct_url/url and DATABASE_URL).
        #[arg(long)]
        database_url: Option<String>,

        /// Directory to write migration files into (default: migrations/ next to the schema file, or next to the schema directory).
        #[arg(long)]
        migrations_dir: Option<String>,

        /// Rename a stored enum label in place, as ENUM.OLD=NEW, when a variant's @map changed (repeatable)
        #[arg(
            long = "rename-enum-label",
            value_name = "ENUM.OLD=NEW",
            conflicts_with = "baseline"
        )]
        rename_enum_label: Vec<EnumLabelRename>,
    },

    /// Apply all pending migration files in chronological order.
    Apply {
        /// Path to the schema file (auto-detect the .nautilus schema root if not specified).
        #[arg(short, long)]
        schema: Option<String>,

        /// Database URL (overrides schema datasource direct_url/url and DATABASE_URL).
        #[arg(long)]
        database_url: Option<String>,

        /// Directory containing migration files (default: migrations/ next to the schema file, or next to the schema directory).
        #[arg(long)]
        migrations_dir: Option<String>,
    },

    /// Roll back the last N applied migrations (default: 1).
    Rollback {
        /// Number of migrations to roll back.
        #[arg(long, default_value = "1")]
        steps: usize,

        /// Path to the schema file (auto-detect the .nautilus schema root if not specified).
        #[arg(short, long)]
        schema: Option<String>,

        /// Database URL (overrides schema datasource direct_url/url and DATABASE_URL).
        #[arg(long)]
        database_url: Option<String>,

        /// Directory containing migration files (default: migrations/ next to the schema file, or next to the schema directory).
        #[arg(long)]
        migrations_dir: Option<String>,
    },

    /// Reconcile migration history after a baseline or manual database repair.
    #[command(group(clap::ArgGroup::new("resolution").required(true).args(["applied", "rolled_back"])))]
    Resolve {
        /// Record this migration as applied or accept its current checksum.
        #[arg(long, value_name = "MIGRATION")]
        applied: Option<String>,

        /// Remove this migration from history so that it can be applied again.
        #[arg(long, value_name = "MIGRATION")]
        rolled_back: Option<String>,

        /// Path to the schema file (auto-detect the .nautilus schema root if not specified).
        #[arg(short, long)]
        schema: Option<String>,

        /// Database URL (overrides schema datasource direct_url/url and DATABASE_URL).
        #[arg(long)]
        database_url: Option<String>,

        /// Directory containing migration files (default: migrations/ next to the schema file or directory).
        #[arg(long)]
        migrations_dir: Option<String>,
    },

    /// Show the pending / applied status of every migration file.
    Status {
        /// Path to the schema file (auto-detect the .nautilus schema root if not specified).
        #[arg(short, long)]
        schema: Option<String>,

        /// Database URL (overrides schema datasource direct_url/url and DATABASE_URL).
        #[arg(long)]
        database_url: Option<String>,

        /// Directory containing migration files (default: migrations/ next to the schema file, or next to the schema directory).
        #[arg(long)]
        migrations_dir: Option<String>,
    },
}

impl MigrateCommand {
    /// The `--schema` the subcommand was given.
    pub fn schema(&self) -> Option<&str> {
        match self {
            MigrateCommand::Generate { schema, .. }
            | MigrateCommand::Apply { schema, .. }
            | MigrateCommand::Rollback { schema, .. }
            | MigrateCommand::Resolve { schema, .. }
            | MigrateCommand::Status { schema, .. } => schema.as_deref(),
        }
    }
}

async fn ensure_no_drift(
    session: &mut MigrationSession<'_>,
    migrations: &[Migration],
) -> anyhow::Result<()> {
    session.ensure_migration_reconciled().await?;
    let drift = session
        .migration_drift(migrations)
        .await
        .context("Failed to compare applied migrations with their files")?;
    ensure!(
        drift.is_empty(),
        "Migration drift detected (changed: [{}], missing: [{}]). Restore the original files or verify the database state and run `nautilus migrate resolve`.",
        drift.modified.join(", "),
        drift.missing.join(", "),
    );
    Ok(())
}

pub async fn run(args: MigrateArgs) -> anyhow::Result<()> {
    match args.command {
        MigrateCommand::Generate {
            label,
            baseline,
            schema,
            database_url,
            migrations_dir,
            rename_enum_label,
        } => {
            generate::run(
                label,
                baseline,
                schema,
                database_url,
                migrations_dir,
                &rename_enum_label,
            )
            .await
        }
        MigrateCommand::Apply {
            schema,
            database_url,
            migrations_dir,
        } => apply::run(schema, database_url, migrations_dir).await,
        MigrateCommand::Rollback {
            steps,
            schema,
            database_url,
            migrations_dir,
        } => rollback::run(steps, schema, database_url, migrations_dir).await,
        MigrateCommand::Resolve {
            applied,
            rolled_back,
            schema,
            database_url,
            migrations_dir,
        } => {
            let resolution = match (applied, rolled_back) {
                (Some(name), None) => resolve::Resolution::Applied(name),
                (None, Some(name)) => resolve::Resolution::RolledBack(name),
                _ => anyhow::bail!("Specify exactly one of --applied or --rolled-back"),
            };
            resolve::run(resolution, schema, database_url, migrations_dir).await
        }
        MigrateCommand::Status {
            schema,
            database_url,
            migrations_dir,
        } => status::run(schema, database_url, migrations_dir).await,
    }
}
