//! Nautilus Engine — library entry point.
//!
//! The binary (`nautilus-engine` / `nautilus engine serve`) is a thin shell over this crate.

#![forbid(unsafe_code)]
#![warn(unreachable_pub)]

pub mod args;
pub mod conversion;
mod error;
pub mod filter;
pub mod handlers;
pub mod ids;
mod metadata;
mod metrics;
pub mod observability;
mod plan_cache;
pub mod pool_options;
pub mod state;
pub mod transport;

use std::path::{Path, PathBuf};

use nautilus_migrate::{DatabaseProvider, DdlGenerator};
use nautilus_schema::ir::SchemaIr;

pub use args::CliArgs;
pub use error::EngineError;
pub use pool_options::EnginePoolOptions;
pub use state::EngineState;

/// Include-hydration types re-exported for the criterion benches only.
/// Not part of the public engine API.
#[doc(hidden)]
pub mod bench {
    pub use crate::conversion::hydrated::{
        ChildField, GroupKey, HydratedRows, IncludeChildren, group_key,
    };
}

/// Resolve the schema path, auto-detecting the first `.nautilus` file in the
/// current working directory when `--schema` is omitted.
pub fn resolve_schema_path_arg(schema_path: Option<String>) -> Result<String, EngineError> {
    let current_dir = std::env::current_dir()?;
    resolve_schema_path_arg_in(&current_dir, schema_path)
}

/// Resolve the schema path against `dir` rather than the process directory.
fn resolve_schema_path_arg_in(
    dir: &Path,
    schema_path: Option<String>,
) -> Result<String, EngineError> {
    if let Some(path) = schema_path {
        return Ok(path);
    }

    let nautilus_files = nautilus_schema::discover_schema_paths(dir)?;
    let schema_path = nautilus_files
        .first()
        .cloned()
        .ok_or(EngineError::SchemaNotFound)?;

    if nautilus_files.len() > 1 {
        tracing::warn!(
            schema_path = %schema_path.display(),
            candidates = nautilus_files.len(),
            "multiple .nautilus files found, using the first one"
        );
    }

    Ok(schema_path.to_string_lossy().into_owned())
}

/// Resolve the schema path (with auto-detection when omitted) and then run the engine.
pub async fn run_engine_with_schema_resolution(
    schema_path: Option<String>,
    database_url: Option<String>,
    migrate: bool,
    pool_options: EnginePoolOptions,
) -> Result<(), EngineError> {
    let telemetry = observability::init();
    let served = match resolve_schema_path_arg(schema_path) {
        Ok(schema_path) => serve(schema_path, database_url, migrate, pool_options).await,
        Err(error) => Err(error),
    };
    telemetry.shutdown().await;
    served
}

/// Run the engine with explicit parameters.
///
/// Parses the schema, connects to the database, optionally runs migrations,
/// then serves JSON-RPC requests on stdin/stdout until EOF.
pub async fn run_engine(
    schema_path: String,
    database_url: Option<String>,
    migrate: bool,
    pool_options: EnginePoolOptions,
) -> Result<(), EngineError> {
    let telemetry = observability::init();
    let served = serve(schema_path, database_url, migrate, pool_options).await;
    telemetry.shutdown().await;
    served
}

async fn serve(
    schema_path: String,
    database_url: Option<String>,
    migrate: bool,
    pool_options: EnginePoolOptions,
) -> Result<(), EngineError> {
    let env_database_url = std::env::var("DATABASE_URL").ok();
    let validated_ir = load_schema(Path::new(&schema_path))?;
    // Migrations read the full schema so `@@ignore`d tables are left alone
    // rather than dropped; the runtime never sees them at all.
    let schema_ir = validated_ir.without_ignored();

    if migrate {
        create_schema_on_start(
            &validated_ir,
            &schema_ir,
            database_url.as_deref(),
            env_database_url.as_deref(),
            pool_options,
        )
        .await?;
    }

    let runtime_url = resolve_engine_runtime_url(
        database_url.as_deref(),
        &schema_ir,
        env_database_url.as_deref(),
    )?;

    // When no explicit --database-url override is given, pass the schema's direct_url
    // so raw SQL queries can bypass poolers (e.g. PgBouncer) that reject prepared statements.
    // If the env variable is not set we warn and continue without a direct pool rather than
    // failing engine startup.
    let direct_url = if database_url.is_none() {
        schema_ir
            .datasource
            .as_ref()
            .and_then(|ds| ds.direct_url.as_deref())
            .and_then(|raw| match resolve_datasource_url(raw) {
                Ok(url) => Some(url),
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        "direct_url could not be resolved, raw queries will use the pooled connection"
                    );
                    None
                }
            })
    } else {
        None
    };

    let state = EngineState::new_with_engine_pool_options(
        schema_ir.clone(),
        runtime_url,
        direct_url,
        pool_options,
    )
    .await?;

    tracing::info!(
        max_concurrent_requests = state.max_concurrent_requests(),
        "engine initialized, entering request loop"
    );

    transport::run_request_loop(state).await?;

    tracing::info!("shutting down gracefully");
    Ok(())
}

/// Load the schema at `path` (a file, or a directory of them) and validate it.
fn load_schema(path: &Path) -> Result<SchemaIr, EngineError> {
    let schema =
        nautilus_schema::SchemaSet::load_path(path).map_err(|source| EngineError::SchemaRead {
            path: PathBuf::from(path),
            source,
        })?;
    let validated = schema
        .validate()
        .map_err(|error| EngineError::InvalidSchema {
            rendered: schema.format_error(&error),
            error,
        })?;
    Ok(validated.ir)
}

/// The backend the schema's datasource names.
pub(crate) fn datasource_provider(schema_ir: &SchemaIr) -> Result<DatabaseProvider, EngineError> {
    let datasource = schema_ir
        .datasource
        .as_ref()
        .ok_or(EngineError::MissingDatasource)?;
    DatabaseProvider::from_schema_provider(&datasource.provider)
        .ok_or_else(|| EngineError::UnsupportedProvider(datasource.provider.clone()))
}

/// `--migrate`: create the tables, indexes, types and schemas the schema
/// declares that the database does not have yet. Nothing is altered or dropped.
async fn create_schema_on_start(
    validated_ir: &SchemaIr,
    schema_ir: &SchemaIr,
    database_url: Option<&str>,
    env_database_url: Option<&str>,
    pool_options: EnginePoolOptions,
) -> Result<(), EngineError> {
    tracing::info!("running schema migrations (--migrate)");

    let db_provider = datasource_provider(schema_ir)?;
    let migration_url = resolve_engine_migration_url(database_url, schema_ir, env_database_url)?;
    let generator = DdlGenerator::new(db_provider);
    let statements = generator.generate_create_tables(validated_ir)?;
    let migration_state = EngineState::new_with_engine_pool_options(
        schema_ir.clone(),
        migration_url,
        None,
        pool_options,
    )
    .await?;
    migration_state
        .create_missing_schema_objects(statements)
        .await?;

    tracing::info!("migrations applied successfully");
    Ok(())
}

/// Convenience entry point for the standalone binary: parses argv then calls [`run_engine`].
pub async fn run_engine_from_cli() -> Result<(), EngineError> {
    let args = CliArgs::parse().map_err(EngineError::InvalidArguments)?;
    run_engine_with_schema_resolution(
        args.schema_path,
        args.database_url,
        args.migrate,
        args.pool_options,
    )
    .await
}

fn resolve_engine_runtime_url(
    database_url_arg: Option<&str>,
    schema_ir: &SchemaIr,
    env_database_url: Option<&str>,
) -> Result<String, EngineError> {
    let raw_url = database_url_arg
        .map(str::to_string)
        .or_else(|| env_database_url.map(str::to_string))
        .or_else(|| {
            schema_ir
                .datasource
                .as_ref()
                .map(|ds| ds.runtime_url().to_string())
        })
        .ok_or_else(|| {
            EngineError::DatabaseUrl(
                "No runtime database URL provided. Use --database-url, set DATABASE_URL, or set datasource url/direct_url."
                    .to_string(),
            )
        })?;

    resolve_datasource_url(&raw_url)
}

fn resolve_engine_migration_url(
    database_url_arg: Option<&str>,
    schema_ir: &SchemaIr,
    env_database_url: Option<&str>,
) -> Result<String, EngineError> {
    if let Some(raw) = database_url_arg {
        return resolve_datasource_url(raw);
    }

    let datasource = schema_ir.datasource.as_ref();

    if let Some(raw) = datasource.and_then(|ds| ds.direct_url.as_deref())
        && let Ok(url) = resolve_datasource_url(raw)
    {
        return Ok(url);
    }

    if let Some(raw) = env_database_url {
        return resolve_datasource_url(raw);
    }

    if let Some(raw) = datasource
        .map(|ds| ds.url.as_str())
        .filter(|url| !url.is_empty())
    {
        return resolve_datasource_url(raw);
    }

    Err(EngineError::DatabaseUrl(
        "No migration database URL provided. Use --database-url, set datasource direct_url/url, or set DATABASE_URL."
            .to_string(),
    ))
}

/// Resolve an `env(...)` reference in a datasource URL.
pub(crate) fn resolve_datasource_url(raw: &str) -> Result<String, EngineError> {
    nautilus_schema::resolve_env_url(raw).map_err(EngineError::DatabaseUrl)
}

#[cfg(test)]
mod tests {
    use super::{
        EngineError, EnginePoolOptions, EngineState, create_schema_on_start, load_schema,
        resolve_datasource_url, resolve_engine_migration_url, resolve_engine_runtime_url,
        resolve_schema_path_arg_in,
    };
    use nautilus_connector::{ConnectorError, SqlxErrorKind};
    use nautilus_schema::validate_schema_source;
    use std::path::Path;
    use tempfile::TempDir;

    /// A datasource that names both a pooled runtime URL and a direct
    /// admin URL, so the tests can tell which one each resolver picks.
    const POOLED_AND_DIRECT_SCHEMA: &str = r#"
datasource db {
  provider   = "postgresql"
  url        = "postgres://pooled/runtime"
  direct_url = "postgres://direct/admin"
}

model User {
  id Int @id
}
"#;

    fn parse_schema_ir(source: &str) -> nautilus_schema::ir::SchemaIr {
        validate_schema_source(source)
            .expect("schema should validate")
            .ir
    }

    #[test]
    fn resolve_schema_path_arg_auto_detects_first_nautilus_file() {
        let temp_dir = TempDir::new().expect("temp dir");

        std::fs::write(
            temp_dir.path().join("zeta.nautilus"),
            "model User { id Int @id }\n",
        )
        .expect("failed to write zeta schema");
        std::fs::write(
            temp_dir.path().join("alpha.nautilus"),
            "model Post { id Int @id }\n",
        )
        .expect("failed to write alpha schema");

        let resolved =
            resolve_schema_path_arg_in(temp_dir.path(), None).expect("schema should auto-resolve");
        assert_eq!(
            Path::new(&resolved)
                .file_name()
                .and_then(|name| name.to_str()),
            Some("alpha.nautilus")
        );
    }

    #[test]
    fn resolve_schema_path_arg_errors_when_no_nautilus_files_exist() {
        let temp_dir = TempDir::new().expect("temp dir");

        let err = resolve_schema_path_arg_in(temp_dir.path(), None)
            .expect_err("missing schema should fail");
        assert!(matches!(err, EngineError::SchemaNotFound), "got: {err:?}");
        assert!(
            err.to_string()
                .contains("No .nautilus schema file found in current directory"),
            "got: {err}"
        );
    }

    const SQLITE_SCHEMA: &str = r#"
datasource db {
  provider = "sqlite"
  url      = "unused"
}

model User {
  id Int @id
}
"#;

    #[test]
    fn load_schema_validates_a_well_formed_file() {
        let dir = TempDir::new().expect("temp dir");
        let path = dir.path().join("schema.nautilus");
        std::fs::write(&path, SQLITE_SCHEMA).expect("write schema");

        let ir = load_schema(&path).expect("schema should load");
        assert!(ir.models.contains_key("User"));
    }

    #[test]
    fn an_unreadable_schema_names_its_path_and_keeps_the_io_cause() {
        let dir = TempDir::new().expect("temp dir");
        let path = dir.path().join("absent.nautilus");

        let err = load_schema(&path).expect_err("a missing file cannot load");
        let EngineError::SchemaRead {
            path: reported,
            source,
        } = &err
        else {
            panic!("expected SchemaRead, got {err:?}");
        };
        assert_eq!(reported, &path);
        assert_eq!(source.kind(), std::io::ErrorKind::NotFound);
        assert!(err.to_string().contains("absent.nautilus"), "{err}");
        assert!(std::error::Error::source(&err).is_some());
    }

    #[test]
    fn an_invalid_schema_keeps_the_validator_error_and_where_it_happened() {
        let dir = TempDir::new().expect("temp dir");
        let path = dir.path().join("broken.nautilus");
        std::fs::write(&path, "model User {\n  id Int @id\n  name Strin\n}\n").expect("write");

        let err = load_schema(&path).expect_err("an unknown type cannot validate");
        let EngineError::InvalidSchema { error, rendered } = &err else {
            panic!("expected InvalidSchema, got {err:?}");
        };
        assert!(error.span().is_some(), "{error:?}");
        assert!(rendered.contains("broken.nautilus"), "{rendered}");
        assert_eq!(&err.to_string(), rendered);
    }

    fn startup_error(result: Result<EngineState, EngineError>) -> EngineError {
        match result {
            Ok(_) => panic!("engine state should not start"),
            Err(err) => err,
        }
    }

    #[tokio::test]
    async fn engine_state_reports_each_startup_failure_by_kind() {
        let dir = TempDir::new().expect("temp dir");
        let url = sqlite_file_url(&dir);

        let no_datasource = parse_schema_ir("model User {\n  id Int @id\n}\n");
        let err = startup_error(EngineState::new(no_datasource, url.clone(), None).await);
        assert!(matches!(err, EngineError::MissingDatasource), "{err:?}");

        let mut unsupported = parse_schema_ir(SQLITE_SCHEMA);
        unsupported
            .datasource
            .as_mut()
            .expect("datasource")
            .provider = "oracle".to_string();
        let err = startup_error(EngineState::new(unsupported, url.clone(), None).await);
        assert!(
            matches!(&err, EngineError::UnsupportedProvider(provider) if provider == "oracle"),
            "{err:?}"
        );

        let unset = "env(__NAUTILUS_TEST_UNSET_ENGINE_URL__)".to_string();
        let err =
            startup_error(EngineState::new(parse_schema_ir(SQLITE_SCHEMA), unset, None).await);
        assert!(
            matches!(&err, EngineError::DatabaseUrl(msg) if msg.contains("__NAUTILUS_TEST_UNSET_ENGINE_URL__")),
            "{err:?}"
        );

        let missing_dir = dir.path().join("missing").join("engine.db");
        let unreachable = format!(
            "sqlite:///{}",
            missing_dir.to_string_lossy().replace('\\', "/")
        );
        let err = startup_error(
            EngineState::new(parse_schema_ir(SQLITE_SCHEMA), unreachable, None).await,
        );
        assert!(
            matches!(err, EngineError::Connector(ConnectorError::Connection(..))),
            "{err:?}"
        );

        EngineState::new(parse_schema_ir(SQLITE_SCHEMA), url, None)
            .await
            .expect("a reachable database starts the engine");
    }

    #[test]
    fn runtime_url_prefers_datasource_url() {
        let schema_ir = parse_schema_ir(POOLED_AND_DIRECT_SCHEMA);

        let url = resolve_engine_runtime_url(None, &schema_ir, None).expect("expected runtime url");
        assert_eq!(url, "postgres://pooled/runtime");
    }

    #[test]
    fn runtime_url_prefers_the_environment_over_the_datasource() {
        let schema_ir = parse_schema_ir(POOLED_AND_DIRECT_SCHEMA);

        let url = resolve_engine_runtime_url(None, &schema_ir, Some("postgres://env/runtime"))
            .expect("expected runtime url");
        assert_eq!(url, "postgres://env/runtime");
    }

    #[test]
    fn migration_url_prefers_direct_url() {
        let schema_ir = parse_schema_ir(POOLED_AND_DIRECT_SCHEMA);

        let url = resolve_engine_migration_url(None, &schema_ir, Some("postgres://env/admin"))
            .expect("expected migration url");
        assert_eq!(url, "postgres://direct/admin");
    }

    #[test]
    fn direct_url_plain_string_resolves() {
        let schema_ir = parse_schema_ir(POOLED_AND_DIRECT_SCHEMA);

        let direct = schema_ir
            .datasource
            .as_ref()
            .and_then(|ds| ds.direct_url.as_deref())
            .and_then(|raw| resolve_datasource_url(raw).ok());

        assert_eq!(direct.as_deref(), Some("postgres://direct/admin"));
    }

    #[test]
    fn direct_url_missing_env_var_yields_none_not_error() {
        let schema_ir = parse_schema_ir(
            r#"
datasource db {
  provider   = "postgresql"
  url        = "postgres://pooled/runtime"
  direct_url = env("__NAUTILUS_TEST_UNSET_DIRECT_URL__")
}

model User {
  id Int @id
}
"#,
        );

        // Env var is deliberately unset; resolution should fail so the engine
        // falls back to None (no direct pool) rather than aborting startup.
        let direct = schema_ir
            .datasource
            .as_ref()
            .and_then(|ds| ds.direct_url.as_deref())
            .and_then(|raw| resolve_datasource_url(raw).ok());

        assert_eq!(
            direct, None,
            "unresolvable env() should produce None, not an error"
        );
    }

    fn indexed_schema(provider: &str, table: &str) -> nautilus_schema::ir::SchemaIr {
        parse_schema_ir(&format!(
            r#"
datasource db {{
  provider = "{provider}"
  url      = "unused"
}}

model Account {{
  id    Int    @id @default(autoincrement())
  email String @unique
  name  String

  @@index([name])
  @@index([email, name], map: "{table}_email_name")
  @@map("{table}")
}}
"#
        ))
    }

    /// Runs the `--migrate` step twice, as two engine starts would, and
    /// returns a state on the same database for the caller to inspect.
    async fn start_twice_with_migrate(provider: &str, url: &str, table: &str) -> EngineState {
        let schema = indexed_schema(provider, table);
        for start in ["first", "second"] {
            create_schema_on_start(&schema, &schema, Some(url), None, EnginePoolOptions::new())
                .await
                .unwrap_or_else(|e| panic!("{start} start with --migrate failed: {e}"));
        }
        EngineState::new(schema, url.to_string(), None)
            .await
            .expect("engine state")
    }

    fn sqlite_file_url(dir: &TempDir) -> String {
        let path = dir.path().join("migrate.db");
        std::fs::File::create(&path).expect("sqlite file");
        format!("sqlite:///{}", path.to_string_lossy().replace('\\', "/"))
    }

    #[tokio::test]
    async fn migrate_on_start_is_repeatable_on_sqlite() {
        let dir = TempDir::new().expect("temp dir");
        let state = start_twice_with_migrate("sqlite", &sqlite_file_url(&dir), "accounts").await;
        state
            .execute_ddl_sql(vec![
                r#"INSERT INTO "accounts" ("email", "name") VALUES ('a@x', 'a')"#.to_string(),
            ])
            .await
            .expect("table is usable");
    }

    #[tokio::test]
    async fn migrate_on_start_still_reports_other_failures() {
        let dir = TempDir::new().expect("temp dir");
        let state = start_twice_with_migrate("sqlite", &sqlite_file_url(&dir), "accounts").await;

        let err = state
            .create_missing_schema_objects(vec![
                r#"CREATE INDEX "orphan" ON "missing_table" ("name")"#.to_string(),
            ])
            .await
            .expect_err("only an existing object may be skipped");
        assert_eq!(err.sqlx_kind(), SqlxErrorKind::Database, "{err:?}");
        assert!(err.to_string().contains("missing_table"), "{err}");
    }

    #[tokio::test]
    #[ignore = "requires MySQL; set NAUTILUS_TEST_MYSQL_URL"]
    async fn migrate_on_start_is_repeatable_on_mysql() {
        let url = std::env::var("NAUTILUS_TEST_MYSQL_URL").expect("set NAUTILUS_TEST_MYSQL_URL");
        let table = format!("migrate_start_{}", uuid::Uuid::new_v4().simple());

        let state = start_twice_with_migrate("mysql", &url, &table).await;
        state
            .execute_ddl_sql(vec![format!("DROP TABLE `{table}`")])
            .await
            .expect("drop table");
    }

    #[tokio::test]
    #[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
    async fn migrate_on_start_is_repeatable_on_postgres() {
        let url =
            std::env::var("NAUTILUS_TEST_POSTGRES_URL").expect("set NAUTILUS_TEST_POSTGRES_URL");
        let table = format!("migrate_start_{}", uuid::Uuid::new_v4().simple());

        let state = start_twice_with_migrate("postgresql", &url, &table).await;
        state
            .execute_ddl_sql(vec![format!("DROP TABLE \"{table}\"")])
            .await
            .expect("drop table");
    }
}
