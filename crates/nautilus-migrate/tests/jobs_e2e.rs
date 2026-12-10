//! `job` against a live PostgreSQL database with pg_cron: a push schedules the
//! declared jobs and leaves an unchanged schema without a diff, a job paused
//! by hand is resumed, `manage_jobs` unschedules the undeclared named jobs but
//! never the unnamed ones nor those of other databases, a change and its
//! reversal round-trip, a declared name taken in another database stops the
//! push, and `db pull` writes the jobs back.
//!
//! pg_cron must be in `shared_preload_libraries`, and the URL must name the
//! database of `cron.database_name`. The test owns the jobs of the role it
//! connects with: it unschedules all of them.

mod common;

use nautilus_migrate::live::LiveSchema;
use nautilus_migrate::{
    ApplyPlan, ChangeRisk, DatabaseProvider, DdlGenerator, DiffApplier, SchemaDiff,
    SchemaInspector, check_pg_cron_jobs, order_changes_for_apply,
};
use nautilus_schema::ir::SchemaIr;
use sqlx::AnyPool;

fn schema(datasource: &str, jobs: &str) -> String {
    format!(
        r#"datasource db {{
  provider   = "postgresql"
  url        = env("DATABASE_URL")
  extensions = [pg_cron]
  {datasource}
}}
{jobs}"#
    )
}

const FIRST: &str = r#"
#[schedule("0 3 * * *")]
job nightly {
  """
  DELETE FROM cron.job_run_details
  WHERE end_time < now() - interval '7 days'
  """
}

#[schedule("*/5 * * * *")]
#[active(false)]
job "refresh-stats" {
  "SELECT 'stats'"
}

#[schedule("30 seconds")]
job heartbeat {
  "SELECT 1"
}
"#;

const SECOND: &str = r#"
#[schedule("0 4 * * *")]
job nightly {
  """
  DELETE FROM cron.job_run_details
  WHERE end_time < now() - interval '7 days'
  """
}

#[schedule("*/5 * * * *")]
job "refresh-stats" {
  "SELECT 'totals'"
}

#[schedule("@hourly")]
job hourly {
  "SELECT 2"
}
"#;

async fn execute(pool: &AnyPool, statements: &[String]) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    for statement in statements {
        sqlx::query(sqlx::AssertSqlSafe(statement.clone()))
            .persistent(false)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await
}

async fn run(pool: &AnyPool, statement: &str) -> Result<(), sqlx::Error> {
    sqlx::query(sqlx::AssertSqlSafe(statement.to_string()))
        .persistent(false)
        .execute(pool)
        .await?;
    Ok(())
}

async fn inspect(url: &str) -> Result<LiveSchema, Box<dyn std::error::Error>> {
    Ok(SchemaInspector::new(DatabaseProvider::Postgres, url)
        .inspect()
        .await?)
}

/// `name schedule active`, or `- schedule active database` for an unnamed
/// job, of every job of the role.
fn jobs(live: &LiveSchema) -> Vec<String> {
    live.jobs
        .iter()
        .map(|job| {
            format!(
                "{} {} {}{}",
                job.name.as_deref().unwrap_or("-"),
                job.schedule,
                if job.active { "on" } else { "off" },
                job.database
                    .as_deref()
                    .map(|database| format!(" in {database}"))
                    .unwrap_or_default()
            )
        })
        .collect()
}

fn plan_for(target: &SchemaIr, live: &LiveSchema) -> Result<ApplyPlan, Box<dyn std::error::Error>> {
    let changes = order_changes_for_apply(
        &SchemaDiff::compute(live, target, DatabaseProvider::Postgres),
        live,
    );
    let ddl = DdlGenerator::new(DatabaseProvider::Postgres);
    let applier = DiffApplier::new(DatabaseProvider::Postgres, &ddl, target, live);
    Ok(ApplyPlan::from_changes(
        DatabaseProvider::Postgres,
        changes
            .iter()
            .map(|change| applier.plan_for(change))
            .collect::<Result<Vec<_>, _>>()?,
    ))
}

fn described(plan: &ApplyPlan) -> Vec<String> {
    let mut described: Vec<String> = plan
        .changes()
        .iter()
        .map(|change| {
            let description = change.change().describe();
            assert_eq!(
                change.change().risk() == ChangeRisk::Destructive,
                description.annotation.contains("destructive"),
                "{description:?}"
            );
            format!("{} {}", description.subject, description.annotation)
        })
        .collect();
    described.sort();
    described
}

#[tokio::test]
#[ignore = "requires PostgreSQL with pg_cron; set NAUTILUS_TEST_PG_CRON_URL"]
async fn pg_cron_jobs_round_trip() -> Result<(), Box<dyn std::error::Error>> {
    sqlx::any::install_default_drivers();
    let Ok(url) = std::env::var("NAUTILUS_TEST_PG_CRON_URL") else {
        eprintln!("skipping pg_cron E2E test: NAUTILUS_TEST_PG_CRON_URL is not set");
        return Ok(());
    };
    let namespace = format!("nautilus_cron_{}", std::process::id());
    let elsewhere = format!("{namespace}_elsewhere");
    let pool = AnyPool::connect(&url).await?;
    run(&pool, "CREATE EXTENSION IF NOT EXISTS pg_cron").await?;
    let forget_jobs = "SELECT cron.unschedule(jobid) FROM cron.job WHERE username = current_user";
    run(&pool, forget_jobs).await?;
    run(&pool, &format!("CREATE SCHEMA \"{namespace}\"")).await?;
    run(&pool, &format!("CREATE DATABASE \"{elsewhere}\"")).await?;
    let sep = if url.contains('?') { '&' } else { '?' };
    let url = format!("{url}{sep}options=-c%20search_path%3D{namespace}");

    let result = async {
        run(&pool, "SELECT cron.schedule('0 0 1 1 *', 'SELECT 0')").await?;
        run(
            &pool,
            &format!(
                "SELECT cron.schedule_in_database('reports', '@weekly', 'SELECT 3', '{elsewhere}')"
            ),
        )
        .await?;

        let first: SchemaIr = common::parse(&schema("", FIRST))?;
        let live = inspect(&url).await?;
        check_pg_cron_jobs(&live, &first)?;
        let plan = plan_for(&first, &live)?;
        assert_eq!(
            described(&plan),
            [
                "job:heartbeat cron.schedule (safe)",
                "job:nightly cron.schedule (safe)",
                "job:refresh-stats cron.schedule, paused (safe)",
            ]
        );
        execute(&pool, plan.statements()).await?;

        let live = inspect(&url).await?;
        assert_eq!(
            jobs(&live),
            [
                "heartbeat 30 seconds on",
                "nightly 0 3 * * * on",
                "refresh-stats */5 * * * * off",
                format!("reports @weekly on in {elsewhere}").as_str(),
                "- 0 0 1 1 * on",
            ]
        );
        let stored: String =
            sqlx::query_scalar("SELECT command FROM cron.job WHERE jobname = 'nightly'")
                .persistent(false)
                .fetch_one(&pool)
                .await?;
        assert_eq!(
            stored,
            "DELETE FROM cron.job_run_details\nWHERE end_time < now() - interval '7 days'"
        );
        let drift = SchemaDiff::compute(&live, &first, DatabaseProvider::Postgres);
        assert!(drift.is_empty(), "a fresh push left a diff: {drift:?}");

        run(
            &pool,
            "SELECT cron.alter_job(jobid, active := false) FROM cron.job WHERE jobname = 'heartbeat'",
        )
        .await?;
        let live = inspect(&url).await?;
        let plan = plan_for(&first, &live)?;
        assert_eq!(described(&plan), ["job:heartbeat cron.alter_job: resume (safe)"]);
        execute(&pool, plan.statements()).await?;
        let live = inspect(&url).await?;
        let drift = SchemaDiff::compute(&live, &first, DatabaseProvider::Postgres);
        assert!(drift.is_empty(), "resuming left a diff: {drift:?}");

        let second: SchemaIr = common::parse(&schema("manage_jobs = true", SECOND))?;
        let plan = plan_for(&second, &live)?;
        assert_eq!(
            described(&plan),
            [
                "job:heartbeat cron.unschedule (destructive — the schema does not declare it and manage_jobs is on)",
                "job:hourly cron.schedule (safe)",
                r#"job:nightly cron.schedule: schedule "0 3 * * *" -> "0 4 * * *" (safe)"#,
                "job:refresh-stats cron.schedule: command, resume (safe)",
            ]
        );
        execute(&pool, plan.statements()).await?;
        let after = inspect(&url).await?;
        assert_eq!(
            jobs(&after),
            [
                "hourly @hourly on",
                "nightly 0 4 * * * on",
                "refresh-stats */5 * * * * on",
                format!("reports @weekly on in {elsewhere}").as_str(),
                "- 0 0 1 1 * on",
            ]
        );
        let drift = SchemaDiff::compute(&after, &second, DatabaseProvider::Postgres);
        assert!(drift.is_empty(), "push left a diff: {drift:?}");

        let down: Vec<String> = plan
            .changes()
            .iter()
            .rev()
            .flat_map(|change| change.reversal().statements().to_vec())
            .collect();
        execute(&pool, &down).await?;
        let restored = inspect(&url).await?;
        assert_eq!(
            jobs(&restored),
            [
                "heartbeat 30 seconds on",
                "nightly 0 3 * * * on",
                "refresh-stats */5 * * * * off",
                format!("reports @weekly on in {elsewhere}").as_str(),
                "- 0 0 1 1 * on",
            ]
        );
        let drift = SchemaDiff::compute(&restored, &first, DatabaseProvider::Postgres);
        assert!(
            drift.is_empty(),
            "the down migration left a diff: {drift:?}"
        );

        let taken: SchemaIr = common::parse(&schema(
            "",
            r#"
#[schedule("@daily")]
job reports {
  "SELECT 4"
}
"#,
        ))?;
        let error = check_pg_cron_jobs(&restored, &taken)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(&format!(
                r#"pg_cron job "reports" of this role runs in database "{elsewhere}""#
            )),
            "{error}"
        );

        let pulled_source = nautilus_migrate::serialize_live_schema(
            &restored,
            DatabaseProvider::Postgres,
            "env(\"DATABASE_URL\")",
        );
        for expected in [
            "#[schedule(\"0 3 * * *\")]\njob nightly {\n  \"\"\"\n  DELETE FROM cron.job_run_details\n  WHERE end_time < now() - interval '7 days'\n  \"\"\"\n}",
            "#[schedule(\"*/5 * * * *\")]\n#[active(false)]\njob \"refresh-stats\" {\n  \"SELECT 'stats'\"\n}",
            "// pg_cron job ",
            "(\"0 0 1 1 *\") is not written: it has no name",
        ] {
            assert!(
                pulled_source.contains(expected),
                "{expected}\n{pulled_source}"
            );
        }
        assert!(!pulled_source.contains("reports"), "{pulled_source}");
        let pulled = common::parse(&pulled_source)?;
        let drift = SchemaDiff::compute(&restored, &pulled, DatabaseProvider::Postgres);
        assert!(
            drift.is_empty(),
            "the pulled schema differs from the database: {drift:?}\n{pulled_source}"
        );
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;

    let _ = run(&pool, forget_jobs).await;
    let _ = run(&pool, &format!("DROP DATABASE IF EXISTS \"{elsewhere}\"")).await;
    let _ = run(
        &pool,
        &format!("DROP SCHEMA IF EXISTS \"{namespace}\" CASCADE"),
    )
    .await;
    pool.close().await;
    result
}
