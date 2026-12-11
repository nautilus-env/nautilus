//! The application context a command runs in.
//!
//! `db` and `migrate` both start from the same three services — find and read
//! the schema, resolve the database URL and connect, then report what an apply
//! did — so those live here rather than inside either command. What differs is
//! what each family of commands then holds: a live [`Connection`] for `db`,
//! a migration executor and file store for `migrate`.

pub mod database;
pub mod enum_labels;
pub mod environment;
pub mod report;
pub mod schema;

use anyhow::Context;
use nautilus_migrate::{
    DatabaseProvider, MigrationExecutor, MigrationFileStore, MigrationSession, SchemaInspector,
};
use nautilus_schema::ir::SchemaIr;
use sqlx::AnyPool;
use std::path::PathBuf;

use crate::tui;
use database::{
    Connection, connect_migration_executor, detect_provider, ensure_destructive_target,
    inspector_for, migration_connect_options, obfuscate_url, resolve_db_url,
};
use environment::CommandEnv;
use schema::{load_schema, resolve_schema_path};

/// Everything a `nautilus db` subcommand typically needs after loading the
/// schema, resolving the URL, and connecting to the database.
pub struct DbContext<C = Connection> {
    pub schema_ir: SchemaIr,
    pub database_url: String,
    pub provider: DatabaseProvider,
    pub conn: C,
}

impl DbContext {
    pub async fn build(
        schema_arg: Option<String>,
        db_url_arg: Option<String>,
    ) -> anyhow::Result<Self> {
        Self::build_with(schema_arg, db_url_arg, Connection::connect).await
    }

    pub async fn build_for_destructive(
        schema_arg: Option<String>,
        db_url_arg: Option<String>,
        allow_remote: bool,
    ) -> anyhow::Result<Self> {
        Self::build_with(schema_arg, db_url_arg, async move |url, provider| {
            ensure_destructive_target(url, provider, allow_remote)?;
            Connection::connect(url, provider).await
        })
        .await
    }
}

impl DbContext<MigrationExecutor> {
    pub async fn build_for_drop(
        schema_arg: Option<String>,
        db_url_arg: Option<String>,
        allow_remote: bool,
    ) -> anyhow::Result<Self> {
        Self::build_with(schema_arg, db_url_arg, async move |url, provider| {
            ensure_destructive_target(url, provider, allow_remote)?;
            connect_migration_executor(url, provider).await
        })
        .await
    }

    pub async fn build_for_push(
        schema_arg: Option<String>,
        db_url_arg: Option<String>,
    ) -> anyhow::Result<Self> {
        Self::build_with(schema_arg, db_url_arg, connect_migration_executor).await
    }
}

impl<C> DbContext<C> {
    /// An inspector scoped to the schemas this datasource declares.
    pub fn inspector(&self) -> SchemaInspector {
        inspector_for(self.provider, &self.database_url, &self.schema_ir)
    }

    /// Parse a schema file, resolve the database URL, connect, and inspect the
    /// provider — the shared preamble of `push`, `status`, and `reset`.
    async fn build_with(
        schema_arg: Option<String>,
        db_url_arg: Option<String>,
        connect: impl AsyncFnOnce(&str, DatabaseProvider) -> anyhow::Result<C>,
    ) -> anyhow::Result<Self> {
        let env = CommandEnv::from_process();
        let schema_path = resolve_schema_path(schema_arg, &env)?;

        let sp = tui::spinner("Parsing schema…");
        let loaded = load_schema(&schema_path)?;

        let model_count = loaded.ir.models.len();
        let provider_name = loaded
            .ir
            .datasource
            .as_ref()
            .map(|ds| ds.provider.clone())
            .unwrap_or_else(|| "unknown".to_string());

        tui::spinner_ok(
            sp,
            &format!(
                "Schema parsed  ({} model{}, {})",
                model_count,
                if model_count == 1 { "" } else { "s" },
                provider_name,
            ),
        );
        loaded.print_warnings();
        let schema_ir = loaded.ir;

        let database_url = resolve_db_url(db_url_arg, &schema_ir, &env)?;

        let sp = tui::spinner("Connecting to database…");
        let provider = detect_provider(&database_url)?;
        let conn = connect(&database_url, provider)
            .await
            .with_context(|| format!("Failed to connect to {}", obfuscate_url(&database_url)))?;
        tui::spinner_ok(sp, &format!("Connected  {}", obfuscate_url(&database_url)));

        Ok(DbContext {
            schema_ir,
            database_url,
            provider,
            conn,
        })
    }
}

/// Everything a migrate subcommand typically needs.
pub struct MigrateContext {
    pub schema_ir: SchemaIr,
    pub database_url: String,
    pub provider: DatabaseProvider,
    pub executor: MigrationExecutor,
    pub store: MigrationFileStore,
}

impl MigrateContext {
    /// An inspector scoped to the schemas this datasource declares.
    pub fn inspector(&self) -> SchemaInspector {
        inspector_for(self.provider, &self.database_url, &self.schema_ir)
    }

    pub async fn lock(&self) -> anyhow::Result<MigrationSession<'_>> {
        let sp = tui::spinner("Waiting for migration lock…");
        let mut session = self
            .executor
            .lock()
            .await
            .context("Failed to acquire migration lock")?;
        tui::spinner_ok(sp, "Migration lock acquired");
        session
            .init()
            .await
            .context("Failed to initialise migration tracking table")?;
        Ok(session)
    }

    /// Build a [`MigrateContext`] from the raw CLI arguments shared by all
    /// migrate subcommands.
    pub async fn build(
        schema_arg: Option<String>,
        db_url_arg: Option<String>,
        migrations_dir_arg: Option<String>,
        create_if_missing: bool,
    ) -> anyhow::Result<Self> {
        let env = CommandEnv::from_process();
        let (schema_ir, store) = Self::load_files(schema_arg, migrations_dir_arg, &env)?;

        let database_url = resolve_db_url(db_url_arg, &schema_ir, &env)?;
        let provider = detect_provider(&database_url)?;

        sqlx::any::install_default_drivers();
        let options = migration_connect_options(&database_url, provider, create_if_missing)?;
        let pool = AnyPool::connect_with(options)
            .await
            .with_context(|| format!("Failed to connect to {}", obfuscate_url(&database_url)))?;

        let executor = MigrationExecutor::new(pool, provider);

        Ok(MigrateContext {
            schema_ir,
            database_url,
            provider,
            executor,
            store,
        })
    }

    pub fn load_files(
        schema_arg: Option<String>,
        migrations_dir_arg: Option<String>,
        env: &CommandEnv,
    ) -> anyhow::Result<(SchemaIr, MigrationFileStore)> {
        let schema_path = resolve_schema_path(schema_arg, env)?;
        let loaded = load_schema(&schema_path)?;
        loaded.print_warnings();
        let schema_ir = loaded.ir;
        let migrations_dir = migrations_dir_arg.map(PathBuf::from).unwrap_or_else(|| {
            schema_path
                .parent()
                .unwrap_or_else(|| std::path::Path::new("."))
                .join("migrations")
        });

        Ok((schema_ir, MigrationFileStore::new(migrations_dir)))
    }
}
