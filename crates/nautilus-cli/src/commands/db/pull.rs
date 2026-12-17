use anyhow::{Context, bail};
use nautilus_migrate::{PullNamingOptions, SchemaInspector, serialize_live_schema_with_options};
use nautilus_schema::parse_schema_source_with_recovery;
use std::path::Path;

use crate::context::database::{detect_provider, obfuscate_url, resolve_db_url, resolve_url};
use crate::context::environment::CommandEnv;
use crate::context::schema::{maybe_resolve_schema_path, parse_and_validate_schema};
use crate::tui;

/// Execute `nautilus db pull` — introspect the live database and write an
/// equivalent `.nautilus` schema file.
pub async fn run(
    schema_arg: Option<String>,
    db_url_arg: Option<String>,
    output_arg: Option<String>,
    naming_options: PullNamingOptions,
) -> anyhow::Result<()> {
    tui::print_header("db pull");

    let env = CommandEnv::from_process();
    let database_url = resolve_database_url_for_pull(schema_arg.as_deref(), db_url_arg, &env)?;
    let datasource_url_expr = datasource_url_expression(schema_arg.as_deref(), &env);

    let provider = detect_provider(&database_url)?;
    let sp = tui::spinner(&format!(
        "Connecting & introspecting {}…",
        obfuscate_url(&database_url)
    ));
    let existing = existing_datasource(schema_arg.as_deref(), &env);
    let mut live = SchemaInspector::new(provider, &database_url)
        .with_schemas(existing.schemas)
        .with_roles(existing.roles)
        .inspect()
        .await
        .context("Failed to inspect live schema")?;
    live.manage_functions = existing.manage_functions;
    live.manage_triggers = existing.manage_triggers;
    live.manage_jobs = existing.manage_jobs;
    live.manage_default_privileges = existing.manage_default_privileges;
    tui::spinner_ok(
        sp,
        &format!(
            "Introspected  ({} table{})",
            live.tables.len(),
            if live.tables.len() == 1 { "" } else { "s" },
        ),
    );

    let output_path = std::path::PathBuf::from(output_arg.as_deref().unwrap_or("pulled.nautilus"));

    let write_path: std::path::PathBuf = if output_path.exists() {
        let new_path = next_available_path(&output_path);
        let opt_new = format!("Create new file  ({})", new_path.display());
        let opt_over = format!("Overwrite        ({})", output_path.display());
        let options = [opt_new.as_str(), opt_over.as_str(), "Cancel"];

        match tui::select_option(
            &format!("{} already exists", output_path.display()),
            &options,
        ) {
            Some(0) => new_path,
            Some(1) => output_path,
            _ => {
                tui::print_summary_err("Cancelled", "No file was written");
                bail!("Cancelled by user");
            }
        }
    } else {
        output_path
    };

    let schema_text =
        serialize_live_schema_with_options(&live, provider, &datasource_url_expr, naming_options);

    std::fs::write(&write_path, &schema_text)
        .with_context(|| format!("Cannot write {}", write_path.display()))?;

    tui::print_summary_ok(
        "Schema pulled",
        &format!(
            "{}  ({} table{})",
            write_path.display(),
            live.tables.len(),
            if live.tables.len() == 1 { "" } else { "s" },
        ),
    );

    Ok(())
}

/// Best-effort extraction of the database URL for `db pull`.
///
/// Prefer the shared validated admin resolver so `db pull` matches the rest of
/// the CLI. If the schema is otherwise invalid, fall back to a datasource-only
/// parse with recovery so unrelated parse errors do not stop introspection.
/// What to write as the pulled schema's datasource `url`.
///
/// The resolved connection string is never written: it carries the password,
/// and a pulled schema is a file people commit. The source schema's own
/// `env("NAME")` reference is reused when there is one so the pulled file keeps
/// pointing at the same variable, otherwise `DATABASE_URL` is assumed.
fn datasource_url_expression(schema_arg: Option<&str>, env: &CommandEnv) -> String {
    const DEFAULT: &str = "env(\"DATABASE_URL\")";

    let Ok(Some(path)) = maybe_resolve_schema_path(schema_arg, env) else {
        return DEFAULT.to_string();
    };
    let Ok(schema_ir) = parse_and_validate_schema(&path) else {
        return DEFAULT.to_string();
    };
    let Some(datasource) = schema_ir.datasource.as_ref() else {
        return DEFAULT.to_string();
    };

    // The IR keeps the reference without its quotes, so re-render it rather
    // than echoing the stored text.
    match env_reference_name(&datasource.url) {
        Some(name) => format!("env(\"{name}\")"),
        None => DEFAULT.to_string(),
    }
}

/// What `db pull` keeps from the datasource of the existing schema file.
#[derive(Default)]
struct ExistingDatasource {
    schemas: Vec<String>,
    roles: Vec<String>,
    manage_functions: bool,
    manage_triggers: bool,
    manage_jobs: bool,
    manage_default_privileges: bool,
}

/// The PostgreSQL schemas and roles the existing schema file declares, and
/// whether it sets `manage_functions`, `manage_triggers`, `manage_jobs` and
/// `manage_default_privileges`.
///
/// `db pull` has to be told which schemas to scan, since the connection alone
/// only names one, which roles' privileges to write, and which flags to write
/// back. When there is no readable schema file both lists are empty and the
/// flags are off: the pull stays single-schema and writes no `@@grant`.
fn existing_datasource(schema_arg: Option<&str>, env: &CommandEnv) -> ExistingDatasource {
    let Ok(Some(path)) = maybe_resolve_schema_path(schema_arg, env) else {
        return ExistingDatasource::default();
    };
    let Ok(schema_ir) = parse_and_validate_schema(&path) else {
        return ExistingDatasource::default();
    };
    schema_ir
        .datasource
        .as_ref()
        .map(|ds| ExistingDatasource {
            schemas: ds.schemas.clone(),
            roles: ds.roles.clone(),
            manage_functions: ds.manage_functions,
            manage_triggers: ds.manage_triggers,
            manage_jobs: ds.manage_jobs,
            manage_default_privileges: ds.manage_default_privileges,
        })
        .unwrap_or_default()
}

/// The variable an `env(...)` datasource url refers to, however the IR spells it.
fn env_reference_name(url: &str) -> Option<&str> {
    let inner = url.trim().strip_prefix("env(")?.strip_suffix(')')?.trim();
    let name = inner.trim_matches('"').trim();
    (!name.is_empty()).then_some(name)
}

fn resolve_database_url_for_pull(
    schema_arg: Option<&str>,
    db_url_arg: Option<String>,
    env: &CommandEnv,
) -> anyhow::Result<String> {
    if let Some(raw) = db_url_arg.as_deref() {
        return resolve_url(raw, env);
    }

    let schema_path = maybe_resolve_schema_path(schema_arg, env)?;

    if let Some(path) = schema_path.as_deref()
        && let Ok(schema_ir) = parse_and_validate_schema(path)
    {
        return resolve_db_url(None, &schema_ir, env);
    }

    let raw_url = schema_path
        .as_deref()
        .and_then(|path| resolve_url_from_schema_path(path, "direct_url", env))
        .or_else(|| env.var("DATABASE_URL"))
        .or_else(|| {
            schema_path
                .as_deref()
                .and_then(|path| resolve_url_from_schema_path(path, "url", env))
        })
        .context(
            "No database URL found. \
            Use --database-url, set DATABASE_URL, or add a datasource direct_url/url to your schema file.",
        )?;

    resolve_url(&raw_url, env)
}

fn resolve_url_from_schema_path(path: &Path, field_name: &str, env: &CommandEnv) -> Option<String> {
    let set = nautilus_schema::SchemaSet::load_path(path).ok()?;
    let ast = parse_schema_source_with_recovery(set.source()).ok()?.ast;
    ast.datasource()
        .and_then(|ds| ds.find_field(field_name))
        .and_then(|f| match &f.value {
            nautilus_schema::ast::Expr::Literal(nautilus_schema::ast::Literal::String(s, _)) => {
                Some(s.clone())
            }
            nautilus_schema::ast::Expr::FunctionCall { name, args, .. } if name.value == "env" => {
                if let Some(nautilus_schema::ast::Expr::Literal(
                    nautilus_schema::ast::Literal::String(var, _),
                )) = args.first()
                {
                    env.var(var)
                } else {
                    None
                }
            }
            _ => None,
        })
}

/// Return the first `<stem>_N.<ext>` path that does not yet exist on disk.
fn next_available_path(base: &std::path::Path) -> std::path::PathBuf {
    let stem = base
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("pulled");
    let ext = base
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("nautilus");
    let parent = base.parent().unwrap_or(std::path::Path::new("."));

    let mut i = 1usize;
    loop {
        let candidate = parent.join(format!("{}_{}.{}", stem, i, ext));
        if !candidate.exists() {
            return candidate;
        }
        i += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::resolve_database_url_for_pull;
    use crate::context::environment::CommandEnv;
    use std::path::{Path, PathBuf};
    use tempfile::TempDir;

    fn write_schema(dir: &Path, env_var: &str) -> PathBuf {
        let schema_path = dir.join("schema.nautilus");
        let schema = format!(
            r#"datasource db {{
  provider = "sqlite"
  url      = env("{env_var}")
}}

model User {{
  id Int @id
}}
"#
        );
        std::fs::write(&schema_path, schema).expect("failed to write schema");
        schema_path
    }

    #[test]
    fn resolve_database_url_for_pull_loads_dotenv_next_to_schema() {
        let env_key = "NAUTILUS_PULL_SCHEMA_DIR_URL";
        let project = TempDir::new().expect("temp dir");
        let working_dir = TempDir::new().expect("working temp dir");
        let schema_path = write_schema(project.path(), env_key);
        std::fs::write(
            project.path().join(".env"),
            format!("{env_key}=sqlite:./from-schema-dir.db\n"),
        )
        .expect("failed to write dotenv");

        let env = CommandEnv::fixed(working_dir.path()).with_dotenv(schema_path.to_str());
        let url = resolve_database_url_for_pull(schema_path.to_str(), None, &env)
            .expect("expected db pull URL from schema directory dotenv");

        assert_eq!(url, "sqlite:./from-schema-dir.db");
    }

    #[test]
    fn resolve_database_url_for_pull_falls_back_to_cwd_dotenv() {
        let env_key = "NAUTILUS_PULL_CWD_URL";
        let schema_dir = TempDir::new().expect("schema temp dir");
        let cwd_dir = TempDir::new().expect("cwd temp dir");
        let schema_path = write_schema(schema_dir.path(), env_key);

        std::fs::write(
            cwd_dir.path().join(".env"),
            format!("{env_key}=sqlite:./from-cwd.db\n"),
        )
        .expect("failed to write cwd dotenv");

        let env = CommandEnv::fixed(cwd_dir.path()).with_dotenv(schema_path.to_str());
        let url = resolve_database_url_for_pull(schema_path.to_str(), None, &env)
            .expect("expected db pull URL from cwd dotenv");

        assert_eq!(url, "sqlite:./from-cwd.db");
    }

    #[test]
    fn resolve_database_url_for_pull_auto_detects_first_nautilus_file() {
        let project = TempDir::new().expect("temp dir");

        std::fs::write(
            project.path().join("zeta.nautilus"),
            r#"datasource db {
  provider = "sqlite"
  url      = "sqlite:./zeta.db"
}

model User {
  id Int @id
}
"#,
        )
        .expect("failed to write zeta schema");
        std::fs::write(
            project.path().join("alpha.nautilus"),
            r#"datasource db {
  provider = "sqlite"
  url      = "sqlite:./alpha.db"
}

model Post {
  id Int @id
}
"#,
        )
        .expect("failed to write alpha schema");

        let env = CommandEnv::fixed(project.path()).with_dotenv(None);
        let url = resolve_database_url_for_pull(None, None, &env)
            .expect("expected db pull URL from auto-detected schema");

        assert_eq!(url, "sqlite:./alpha.db");
    }

    #[test]
    fn resolve_database_url_for_pull_prefers_direct_url_from_schema() {
        let env_key = "NAUTILUS_PULL_DIRECT_URL";
        let project = TempDir::new().expect("temp dir");
        let schema_path = project.path().join("schema.nautilus");
        std::fs::write(
            &schema_path,
            format!(
                r#"datasource db {{
  provider   = "postgresql"
  url        = "postgres://pooled/runtime"
  direct_url = env("{env_key}")
}}

model User {{
  id Int @id
}}
"#
            ),
        )
        .expect("failed to write schema");
        std::fs::write(
            project.path().join(".env"),
            format!("{env_key}=postgres://direct/admin\n"),
        )
        .expect("failed to write dotenv");

        let env = CommandEnv::fixed(project.path()).with_dotenv(schema_path.to_str());
        let url = resolve_database_url_for_pull(schema_path.to_str(), None, &env)
            .expect("expected db pull URL from direct_url");

        assert_eq!(url, "postgres://direct/admin");
    }

    #[test]
    fn resolve_database_url_for_pull_recovers_datasource_from_parse_errors() {
        let env_key = "NAUTILUS_PULL_RECOVERY_DIRECT_URL";
        let project = TempDir::new().expect("temp dir");
        let schema_path = project.path().join("schema.nautilus");
        std::fs::write(
            &schema_path,
            format!(
                r#"datasource db {{
  provider   = "postgresql"
  url        = "postgres://pooled/runtime"
  direct_url = env("{env_key}")
}}

model User {{
  id
}}
"#
            ),
        )
        .expect("failed to write schema");
        std::fs::write(
            project.path().join(".env"),
            format!("{env_key}=postgres://direct/admin\n"),
        )
        .expect("failed to write dotenv");

        let env = CommandEnv::fixed(project.path()).with_dotenv(schema_path.to_str());
        let url = resolve_database_url_for_pull(schema_path.to_str(), None, &env)
            .expect("expected db pull URL from recovered datasource");

        assert_eq!(url, "postgres://direct/admin");
    }
}
