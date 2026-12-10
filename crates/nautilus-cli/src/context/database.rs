//! Which database a command talks to, and how it talks to it.
//!
//! The URL policy is written once here: an explicit flag wins, then the
//! datasource's `direct_url`, then `DATABASE_URL`, then the datasource's
//! runtime `url` — so an admin command can prefer a direct connection while
//! runtime traffic keeps the pooled one. [`Connection`] is the pool that URL
//! opens, whichever provider it names.

use std::net::IpAddr;
use std::str::FromStr;

use anyhow::{Context, bail, ensure};
use nautilus_migrate::{
    ApplyFailure, ApplyOutcome, ApplyPlan, DatabaseProvider, MigrationExecutor, SchemaInspector,
    TransactionRequirement,
};
use nautilus_schema::ir::SchemaIr;
use reqwest::Url;
use sqlx::ConnectOptions;
use sqlx::postgres::PgConnectOptions;

use crate::context::environment::CommandEnv;

/// Resolve an admin/database-tooling URL from (in order): explicit flag,
/// datasource `direct_url`, `DATABASE_URL` env var, or datasource `url`.
///
/// This mirrors Prisma-style behavior where CLI/admin flows can prefer a
/// direct connection while runtime traffic continues to use the pooled `url`.
pub fn resolve_db_url(
    db_url_arg: Option<String>,
    schema_ir: &SchemaIr,
    env: &CommandEnv,
) -> anyhow::Result<String> {
    if let Some(raw) = db_url_arg.as_deref() {
        return resolve_url(raw, env);
    }

    let datasource = schema_ir.datasource.as_ref();

    if let Some(raw) = datasource.and_then(|ds| ds.direct_url.as_deref())
        && let Ok(url) = resolve_url(raw, env)
    {
        return Ok(url);
    }

    if let Some(raw) = env.var("DATABASE_URL") {
        return resolve_url(&raw, env);
    }

    if let Some(raw) = datasource
        .filter(|ds| !ds.url.is_empty())
        .map(|ds| ds.url.as_str())
    {
        return resolve_url(raw, env);
    }

    bail!(
        "No database URL found. Use --database-url, set datasource direct_url/url, \
         or set DATABASE_URL."
    )
}

/// How far one transaction phase got before it stopped.
struct PhaseFailure {
    /// Statements of the phase that had already run.
    attempted: usize,
    /// The statement blamed for the failure.
    statement: String,
    /// The error as the database or driver reported it.
    message: String,
}

/// Tri-variant connection wrapper around sqlx pool types.
///
/// Each `nautilus db` subcommand resolves a database URL and uses this enum to
/// execute raw SQL against SQLite, PostgreSQL, or MySQL without the caller
/// needing to know the concrete driver.
pub enum Connection {
    Sqlite(sqlx::SqlitePool),
    Postgres(sqlx::PgPool),
    Mysql(sqlx::MySqlPool),
}

/// Execute `$body` against the inner pool of every [`Connection`] variant.
///
/// `$self` must be a `&Connection`, `$pool` is the binding name for the
/// inner pool reference. The macro expands a `match` arm for each variant.
macro_rules! with_pool {
    ($self:expr, $pool:ident => $body:expr) => {
        match $self {
            Connection::Sqlite($pool) => $body,
            Connection::Postgres($pool) => $body,
            Connection::Mysql($pool) => $body,
        }
    };
}

impl Connection {
    /// Open a connection pool for the given `provider`.
    ///
    /// For SQLite the database file is created if it does not exist.
    pub async fn connect(url: &str, provider: DatabaseProvider) -> anyhow::Result<Self> {
        match provider {
            DatabaseProvider::Sqlite => {
                let opts = sqlx::sqlite::SqliteConnectOptions::from_str(url)
                    .context("Invalid SQLite URL")?
                    .create_if_missing(true);
                Ok(Connection::Sqlite(connect_pool(opts, "SQLite").await?))
            }
            DatabaseProvider::Postgres => {
                let url = Url::parse(url).context("Invalid PostgreSQL URL")?;
                let opts = postgres_connect_options(&url)?;
                Ok(Connection::Postgres(
                    connect_pool(opts, "PostgreSQL").await?,
                ))
            }
            DatabaseProvider::Mysql => {
                let opts =
                    sqlx::mysql::MySqlConnectOptions::from_str(url).context("Invalid MySQL URL")?;
                Ok(Connection::Mysql(connect_pool(opts, "MySQL").await?))
            }
        }
    }

    /// Execute multiple SQL statements inside a single transaction.
    ///
    /// On any error the transaction is rolled back and the error is returned —
    /// as far as the provider allows, since MySQL commits implicitly around most
    /// DDL. Batches of generated DDL go through [`Self::apply_plan`],
    /// which phases them and reports what survived.
    pub async fn execute_in_transaction(&self, stmts: &[String]) -> anyhow::Result<()> {
        with_pool!(self, pool => {
            let mut tx = pool.begin().await.context("begin transaction")?;
            for sql in stmts {
                sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
                    .persistent(false)
                    .execute(&mut *tx)
                    .await
                    .context("transaction error")?;
            }
            tx.commit().await.context("commit transaction")?;
        });
        Ok(())
    }

    /// Execute SQL statements one at a time, each committing on its own.
    ///
    /// Used for standalone phases in an [`ApplyPlan`].
    pub async fn execute_each(&self, stmts: &[String]) -> anyhow::Result<()> {
        with_pool!(self, pool => {
            for sql in stmts {
                sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
                    .persistent(false)
                    .execute(pool)
                    .await
                    .map_err(|error| anyhow::anyhow!("statement error: {}", nautilus_connector::error::sqlx_error_message(&error)))?;
            }
        });
        Ok(())
    }

    /// Execute `stmts` in a single transaction, reporting how far it got.
    ///
    /// The index tells the caller how many statements had already run when the
    /// transaction stopped, which is what decides whether their effect is still
    /// in the database.
    async fn execute_transaction_phase(&self, stmts: &[String]) -> Result<(), PhaseFailure> {
        with_pool!(self, pool => {
            let mut tx = pool.begin().await.map_err(|e| PhaseFailure {
                attempted: 0,
                statement: stmts.first().cloned().unwrap_or_default(),
                message: format!("begin transaction: {}", nautilus_connector::error::sqlx_error_message(&e)),
            })?;
            for (index, sql) in stmts.iter().enumerate() {
                sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
                    .persistent(false)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| PhaseFailure {
                        attempted: index,
                        statement: sql.clone(),
                        message: nautilus_connector::error::sqlx_error_message(&e),
                    })?;
            }
            tx.commit().await.map_err(|e| PhaseFailure {
                attempted: stmts.len(),
                statement: stmts.last().cloned().unwrap_or_default(),
                message: format!("commit transaction: {}", nautilus_connector::error::sqlx_error_message(&e)),
            })?;
        });
        Ok(())
    }

    /// Run `statements` in the order given, opening a transaction around each
    /// run of statements that can share one.
    ///
    /// The plan carries transaction boundaries and provider rollback behavior.
    pub async fn apply_plan(&self, plan: &ApplyPlan) -> ApplyOutcome {
        for phase in plan.phases() {
            let stmts = &plan.statements()[phase.statement_range()];
            let failure = match phase.transaction() {
                TransactionRequirement::Standalone => {
                    self.execute_each(stmts).await.err().map(|e| PhaseFailure {
                        attempted: 0,
                        statement: stmts[0].clone(),
                        message: format!("{e:#}"),
                    })
                }
                TransactionRequirement::Shared => self.execute_transaction_phase(stmts).await.err(),
            };

            match failure {
                None => {}
                Some(failure) => {
                    return plan.stopped(
                        phase,
                        failure.attempted,
                        ApplyFailure {
                            statement: failure.statement,
                            message: failure.message,
                        },
                    );
                }
            }
        }

        ApplyOutcome::committed_all(plan.statements().len())
    }

    /// Execute a raw SQL script inside a single transaction.
    ///
    /// The script is passed through to the database driver unchanged so the
    /// server, rather than the CLI, determines real statement boundaries.
    pub async fn execute_script_in_transaction(&self, script: &str) -> anyhow::Result<()> {
        with_pool!(self, pool => {
            let mut tx = pool.begin().await.context("begin transaction")?;
            sqlx::raw_sql(sqlx::AssertSqlSafe(script))
                .execute(&mut *tx)
                .await
                .context("transaction error")?;
            tx.commit().await.context("commit transaction")?;
        });
        Ok(())
    }
}

pub(super) fn ensure_destructive_target(
    url: &str,
    provider: DatabaseProvider,
    allow_remote: bool,
) -> anyhow::Result<()> {
    if allow_remote {
        return Ok(());
    }
    let local = match provider {
        DatabaseProvider::Sqlite => true,
        DatabaseProvider::Postgres => {
            let url = Url::parse(url).context("Invalid PostgreSQL URL")?;
            postgres_targets_local(&url, &postgres_connect_options(&url)?)
        }
        DatabaseProvider::Mysql => {
            let opts =
                sqlx::mysql::MySqlConnectOptions::from_str(url).context("Invalid MySQL URL")?;
            opts.get_socket().is_some() || is_loopback_host(opts.get_host())
        }
    };
    ensure!(
        local,
        "Destructive commands require --allow-remote for a non-local database endpoint"
    );
    Ok(())
}

pub fn is_loopback_host(host: &str) -> bool {
    let host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.to_canonical().is_loopback())
}

fn postgres_targets_local(url: &Url, options: &PgConnectOptions) -> bool {
    let host = options.get_host();
    if options.get_socket().is_some() || host.starts_with('/') {
        return true;
    }

    // SQLx exposes the TLS hostname, while hostaddr overrides the TCP address.
    let hostaddr = url
        .query_pairs()
        .filter(|(key, _)| key == "hostaddr")
        .last()
        .and_then(|(_, addr)| addr.parse::<IpAddr>().ok())
        .or_else(|| std::env::var("PGHOSTADDR").ok()?.parse().ok());
    hostaddr.map_or_else(
        || is_loopback_host(host),
        |ip| ip.to_canonical().is_loopback(),
    )
}

fn postgres_connect_options(url: &Url) -> anyhow::Result<PgConnectOptions> {
    // Disable SQLx's persistent statement cache for CLI/admin Postgres commands.
    // This keeps `nautilus db *` compatible with PgBouncer transaction pooling
    // and similar proxies that reject reusing named prepared statements.
    PgConnectOptions::from_url(url)
        .map(|options| options.statement_cache_capacity(0))
        .context("Invalid PostgreSQL URL")
}

pub(super) async fn connect_migration_executor(
    url: &str,
    provider: DatabaseProvider,
) -> anyhow::Result<MigrationExecutor> {
    sqlx::any::install_default_drivers();
    let options = migration_connect_options(url, provider, true)?;
    let pool = connect_pool(options, provider.schema_provider_name()).await?;
    Ok(MigrationExecutor::new(pool, provider))
}

pub(super) fn migration_connect_options(
    url: &str,
    provider: DatabaseProvider,
    create_if_missing: bool,
) -> sqlx::Result<sqlx::any::AnyConnectOptions> {
    if provider != DatabaseProvider::Sqlite {
        return url.parse();
    }

    // SQLite treats the part after its prefix as a filename, even after `sqlite://`.
    let path = url
        .trim_start_matches("sqlite://")
        .trim_start_matches("sqlite:");
    let mut url = match path.strip_prefix('/') {
        Some(path) => format!("sqlite:%2F{path}"),
        None => format!("sqlite:{path}"),
    };
    if create_if_missing {
        let separator = if url.contains('?') { '&' } else { '?' };
        url.push(separator);
        url.push_str("mode=rwc");
    }
    url.parse()
}

/// Unwrap `env(VAR)` syntax against the command environment; otherwise return
/// the URL as-is.
pub fn resolve_url(raw: &str, env: &CommandEnv) -> anyhow::Result<String> {
    nautilus_schema::resolve_env_url_with(raw, |key| env.var(key))
        .map_err(|msg| anyhow::anyhow!(msg))
}

/// Infer the [`DatabaseProvider`] from a connection URL prefix.
pub fn detect_provider(url: &str) -> anyhow::Result<DatabaseProvider> {
    if url.starts_with("postgres://") || url.starts_with("postgresql://") {
        Ok(DatabaseProvider::Postgres)
    } else if url.starts_with("mysql://") {
        Ok(DatabaseProvider::Mysql)
    } else if url.starts_with("sqlite:") {
        Ok(DatabaseProvider::Sqlite)
    } else {
        bail!(
            "Cannot detect database provider from URL: {}",
            obfuscate_url(url)
        )
    }
}

/// How long the first connection may take before the server counts as unreachable.
const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Open a pool after one direct connection.
///
/// sqlx reports a pool whose first connection fails as `PoolTimedOut`, and only
/// once the 30s acquire timeout has run out; the direct attempt fails at once
/// with the real cause (password, unknown host, refused port).
async fn connect_pool<DB: sqlx::Database>(
    options: <DB::Connection as sqlx::Connection>::Options,
    label: &str,
) -> anyhow::Result<sqlx::Pool<DB>> {
    let probe = tokio::time::timeout(
        CONNECT_TIMEOUT,
        <DB::Connection as sqlx::Connection>::connect_with(&options),
    )
    .await
    .map_err(|_| {
        anyhow::anyhow!(
            "{label} connection failed: the server did not answer within {}s",
            CONNECT_TIMEOUT.as_secs()
        )
    })?
    .with_context(|| format!("{label} connection failed"))?;
    let _ = sqlx::Connection::close(probe).await;

    sqlx::Pool::<DB>::connect_with(options)
        .await
        .with_context(|| format!("{label} connection failed"))
}

/// Query-string parameters whose value is a credential.
const SECRET_URL_PARAMS: [&str; 7] = [
    "password",
    "sslpassword",
    "pass",
    "pwd",
    "secret",
    "token",
    "authtoken",
];

/// A URL safe to print: the user-info and the credential query parameters
/// become `***`.
///
/// Everything up to the last `@` is masked, so an unencoded `@`, `/` or `?`
/// in the password cannot leave part of it visible.
pub fn obfuscate_url(url: &str) -> String {
    let (mut shown, rest) = match (url.find("://"), url.rfind('@')) {
        (Some(scheme_end), Some(at)) if at > scheme_end => {
            (format!("{}***", &url[..scheme_end + 3]), &url[at..])
        }
        _ => (String::new(), url),
    };
    match rest.split_once('?') {
        Some((path, query)) => {
            shown.push_str(path);
            shown.push('?');
            let pairs: Vec<String> = query
                .split('&')
                .map(|pair| match pair.split_once('=') {
                    Some((key, _))
                        if SECRET_URL_PARAMS.contains(&key.to_ascii_lowercase().as_str()) =>
                    {
                        format!("{key}=***")
                    }
                    _ => pair.to_string(),
                })
                .collect();
            shown.push_str(&pairs.join("&"));
        }
        None => shown.push_str(rest),
    }
    shown
}

/// An inspector that scans exactly the schemas the datasource declares, and
/// reads the privileges of the roles it lists.
///
/// Without the list the inspector reads `current_schema()` alone and leaves
/// every table unqualified, which is what a single-schema datasource wants.
pub fn inspector_for(
    provider: DatabaseProvider,
    database_url: &str,
    schema_ir: &SchemaIr,
) -> SchemaInspector {
    let (schemas, roles) = schema_ir
        .datasource
        .as_ref()
        .map(|ds| (ds.schemas.clone(), ds.roles.clone()))
        .unwrap_or_default();
    SchemaInspector::new(provider, database_url)
        .with_schemas(schemas)
        .with_roles(roles)
        .with_target_enums(schema_ir.enums.values().map(|item| item.db_name.clone()))
        .with_target_policies(schema_ir)
        .with_target_functions(schema_ir)
        .with_target_triggers(schema_ir)
}

#[cfg(test)]
mod tests {
    use super::{detect_provider, obfuscate_url, postgres_connect_options, resolve_db_url};

    #[test]
    fn obfuscated_urls_hide_every_credential() {
        for (url, expected) in [
            (
                "postgres://admin:S3cret@db.local:5432/app",
                "postgres://***@db.local:5432/app",
            ),
            (
                "postgres://admin:p@ss/w?rd@db.local/app",
                "postgres://***@db.local/app",
            ),
            (
                "mysql://root@localhost/app?ssl-mode=required&password=S3cret",
                "mysql://***@localhost/app?ssl-mode=required&password=***",
            ),
            (
                "postgres://db.local/app?user=admin&PASSWORD=S3cret&sslpassword=k3y",
                "postgres://db.local/app?user=admin&PASSWORD=***&sslpassword=***",
            ),
            ("sqlite:./dev.db", "sqlite:./dev.db"),
        ] {
            let shown = obfuscate_url(url);
            assert_eq!(shown, expected);
            assert!(
                !shown.contains("S3cret") && !shown.contains("k3y"),
                "{shown}"
            );
        }
    }

    #[tokio::test]
    async fn a_failed_connection_reports_its_cause_without_waiting_for_the_pool() {
        let started = std::time::Instant::now();
        let error = super::Connection::connect(
            "postgres://admin:S3cret@127.0.0.1:1/app",
            super::DatabaseProvider::Postgres,
        )
        .await
        .err()
        .expect("nothing listens on port 1");
        let message = format!("{error:#}");

        assert!(!message.contains("pool timed out"), "{message}");
        assert!(!message.contains("S3cret"), "{message}");
        assert!(
            started.elapsed() < super::CONNECT_TIMEOUT,
            "took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn an_unknown_provider_error_does_not_print_the_password() {
        let error = detect_provider("postgress://admin:S3cret@db.local/app")
            .expect_err("unknown scheme")
            .to_string();
        assert!(!error.contains("S3cret"), "{error}");
    }
    use crate::context::environment::CommandEnv;
    use nautilus_schema::validate_schema_source;

    fn parse_schema_ir(source: &str) -> nautilus_schema::ir::SchemaIr {
        validate_schema_source(source)
            .expect("schema should validate")
            .ir
    }

    #[test]
    fn postgres_connect_options_disable_statement_cache() {
        let url = "postgres://user:pass@localhost/db"
            .parse()
            .expect("valid URL");
        let options = postgres_connect_options(&url).expect("expected valid PostgreSQL options");

        let rendered = format!("{options:?}");
        assert!(rendered.contains("statement_cache_capacity: 0"));
    }

    #[test]
    fn postgres_locality_uses_the_effective_address_and_transport() {
        for (suffix, local) in [
            ("?hostaddr=127.0.0.2", true),
            ("?hostaddr=::1", true),
            ("?hostaddr=::ffff:127.0.0.1", true),
            ("?hostaddr=127.0.0.1&hostaddr=192.0.2.1", false),
            ("?host=%2Ftmp&hostaddr=192.0.2.1", true),
        ] {
            let url = format!("postgres://db.invalid/app{suffix}")
                .parse()
                .expect("valid URL");
            let options = postgres_connect_options(&url).expect("valid options");
            assert_eq!(
                super::postgres_targets_local(&url, &options),
                local,
                "{url}"
            );
        }
    }

    #[test]
    fn resolve_db_url_prefers_direct_url_for_admin_flows() {
        let schema_ir = parse_schema_ir(
            r#"
datasource db {
  provider   = "postgresql"
  url        = "postgres://pooled/runtime"
  direct_url = "postgres://direct/admin"
}

model User {
  id Int @id
}
"#,
        );

        let url = resolve_db_url(None, &schema_ir, &CommandEnv::fixed("."))
            .expect("expected database url");
        assert_eq!(url, "postgres://direct/admin");
    }

    #[test]
    fn resolve_db_url_falls_back_to_runtime_url_when_direct_url_missing() {
        let schema_ir = parse_schema_ir(
            r#"
datasource db {
  provider = "postgresql"
  url      = "postgres://pooled/runtime"
}

model User {
  id Int @id
}
"#,
        );

        let url = resolve_db_url(None, &schema_ir, &CommandEnv::fixed("."))
            .expect("expected database url");
        assert_eq!(url, "postgres://pooled/runtime");
    }

    #[test]
    fn resolve_db_url_falls_back_to_runtime_url_when_direct_url_env_is_unset() {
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

        let url = resolve_db_url(None, &schema_ir, &CommandEnv::fixed("."))
            .expect("expected database url");
        assert_eq!(url, "postgres://pooled/runtime");
    }
}
