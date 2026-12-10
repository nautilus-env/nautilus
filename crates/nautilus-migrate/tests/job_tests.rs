//! `job`: the statements that schedule pg_cron jobs, the diff that compares
//! them with the role's jobs, the order and reversal of the plan, and what
//! `db pull` writes.

mod common;

use nautilus_migrate::live::LiveSchema;
use nautilus_migrate::{
    ApplyPlan, Change, ChangeRisk, DatabaseProvider, DdlGenerator, DiffApplier, LiveExtension,
    LiveJob, SchemaDiff, check_pg_cron_jobs, order_changes_for_apply, serialize_live_schema,
};
use nautilus_schema::ir::SchemaIr;

const NIGHTLY: &str = r#"
#[schedule("0 3 * * *")]
job nightly {
  "DELETE FROM sessions WHERE expires_at < now()"
}
"#;

fn parse(datasource: &str, jobs: &str) -> SchemaIr {
    common::parse(&format!(
        r#"datasource db {{
  provider   = "postgresql"
  url        = env("DATABASE_URL")
  extensions = [pg_cron]
  {datasource}
}}

model Session {{
  id        Int      @id
  expiresAt DateTime @map("expires_at")
  @@map("sessions")
}}
{jobs}"#
    ))
    .unwrap()
}

fn schema(jobs: &str) -> SchemaIr {
    parse("", jobs)
}

fn managed(jobs: &str) -> SchemaIr {
    parse("manage_jobs = true", jobs)
}

fn live_job(id: i64, name: &str, schedule: &str, command: &str) -> LiveJob {
    LiveJob {
        id,
        name: Some(name.to_string()),
        schedule: schedule.to_string(),
        command: command.to_string(),
        active: true,
        database: None,
    }
}

fn nightly() -> LiveJob {
    live_job(
        1,
        "nightly",
        "0 3 * * *",
        "DELETE FROM sessions WHERE expires_at < now()",
    )
}

fn live_with(jobs: Vec<LiveJob>) -> LiveSchema {
    let mut live = common::make_live_schema(vec![]);
    live.extensions.insert(
        "pg_cron".to_string(),
        LiveExtension {
            version: "1.6".to_string(),
            schema: "pg_catalog".to_string(),
        },
    );
    live.jobs = jobs;
    live
}

fn job_changes(live: &LiveSchema, target: &SchemaIr) -> Vec<Change> {
    SchemaDiff::compute(live, target, DatabaseProvider::Postgres)
        .into_iter()
        .filter(|change| {
            matches!(
                change,
                Change::JobAdded { .. } | Change::JobDropped { .. } | Change::JobChanged { .. }
            )
        })
        .collect()
}

fn sql(target: &SchemaIr, live: &LiveSchema, change: &Change) -> Vec<String> {
    let ddl = DdlGenerator::new(DatabaseProvider::Postgres);
    DiffApplier::new(DatabaseProvider::Postgres, &ddl, target, live)
        .sql_for(change)
        .unwrap()
}

fn reversal(target: &SchemaIr, live: &LiveSchema, change: &Change) -> Vec<String> {
    let ddl = DdlGenerator::new(DatabaseProvider::Postgres);
    let applier = DiffApplier::new(DatabaseProvider::Postgres, &ddl, target, live);
    let plan = ApplyPlan::from_changes(
        DatabaseProvider::Postgres,
        vec![applier.plan_for(change).unwrap()],
    );
    let reversal = plan.changes()[0].reversal();
    assert!(reversal.is_automatic());
    reversal.statements().to_vec()
}

fn described(changes: &[Change]) -> Vec<(String, ChangeRisk)> {
    changes
        .iter()
        .map(|change| {
            let description = change.describe();
            (
                format!(
                    "{} {} {}",
                    description.sigil, description.subject, description.annotation
                ),
                change.risk(),
            )
        })
        .collect()
}

#[test]
fn a_declared_job_is_scheduled_with_its_command_as_written() {
    let target = schema(
        r#"
#[schedule("*/5 * * * *")]
#[active(false)]
job "refresh-stats" {
  """
  SELECT refresh('it''s');
  """
}
"#,
    );
    let live = live_with(vec![]);
    let changes = job_changes(&live, &target);
    assert_eq!(
        described(&changes),
        [(
            "+ job:refresh-stats cron.schedule, paused (safe)".to_string(),
            ChangeRisk::Safe
        )]
    );
    assert_eq!(
        sql(&target, &live, &changes[0]),
        [
            "SELECT cron.alter_job(cron.schedule('refresh-stats', '*/5 * * * *', $nautilus$SELECT refresh('it''s');$nautilus$), active := false)"
        ]
    );
}

#[test]
fn the_diff_compares_jobs_by_name() {
    let target = schema(NIGHTLY);
    assert!(job_changes(&live_with(vec![nightly()]), &target).is_empty());

    let mut laid_out = nightly();
    laid_out.command = "\r\n    DELETE FROM sessions WHERE expires_at < now()  \r\n".to_string();
    assert!(
        job_changes(&live_with(vec![laid_out]), &target).is_empty(),
        "blank lines, shared indentation and line endings do not count"
    );

    let mut moved = nightly();
    moved.schedule = "0 4 * * *".to_string();
    let mut rewritten = nightly();
    rewritten.command = "DELETE FROM sessions".to_string();
    let mut paused = nightly();
    paused.active = false;
    for (current, annotation) in [
        (
            moved,
            r#"cron.schedule: schedule "0 4 * * *" -> "0 3 * * *" (safe)"#,
        ),
        (rewritten, "cron.schedule: command (safe)"),
        (paused, "cron.alter_job: resume (safe)"),
    ] {
        let live = live_with(vec![current]);
        let changes = job_changes(&live, &target);
        assert_eq!(
            described(&changes),
            [(format!("~ job:nightly {annotation}"), ChangeRisk::Safe)]
        );
    }
}

#[test]
fn a_change_sets_active_only_when_it_differs() {
    let target = schema(NIGHTLY);
    let mut moved = nightly();
    moved.schedule = "0 4 * * *".to_string();
    let live = live_with(vec![moved]);
    let changes = job_changes(&live, &target);
    assert_eq!(
        sql(&target, &live, &changes[0]),
        [
            "SELECT cron.schedule('nightly', '0 3 * * *', $nautilus$DELETE FROM sessions WHERE expires_at < now()$nautilus$)"
        ]
    );

    let mut paused = nightly();
    paused.active = false;
    let live = live_with(vec![paused]);
    let changes = job_changes(&live, &target);
    assert_eq!(
        sql(&target, &live, &changes[0]),
        [
            "SELECT cron.alter_job(cron.schedule('nightly', '0 3 * * *', $nautilus$DELETE FROM sessions WHERE expires_at < now()$nautilus$), active := true)"
        ]
    );
}

#[test]
fn removing_a_job_leaves_it_unless_jobs_are_managed() {
    let live = live_with(vec![
        nightly(),
        live_job(2, "vacuum", "@daily", "VACUUM"),
        LiveJob {
            name: None,
            ..live_job(3, "", "@hourly", "SELECT 1")
        },
        LiveJob {
            database: Some("other".to_string()),
            ..live_job(4, "reports", "@weekly", "SELECT 2")
        },
    ]);
    assert!(job_changes(&live, &schema(NIGHTLY)).is_empty());

    let changes = job_changes(&live, &managed(NIGHTLY));
    assert_eq!(
        described(&changes),
        [(
            "- job:vacuum cron.unschedule (destructive — the schema does not declare it and manage_jobs is on)"
                .to_string(),
            ChangeRisk::Destructive
        )]
    );
    assert_eq!(
        sql(&managed(NIGHTLY), &live, &changes[0]),
        ["SELECT cron.unschedule('vacuum')"]
    );
}

#[test]
fn a_job_of_another_database_is_not_compared_and_stops_a_declared_namesake() {
    let elsewhere = LiveJob {
        database: Some("analytics".to_string()),
        ..nightly()
    };
    let live = live_with(vec![elsewhere]);
    let target = schema(NIGHTLY);
    let error = check_pg_cron_jobs(&live, &target).unwrap_err().to_string();
    assert!(
        error.contains(r#"pg_cron job "nightly" of this role runs in database "analytics""#),
        "{error}"
    );
    assert!(check_pg_cron_jobs(&live, &schema("")).is_ok());
    assert!(check_pg_cron_jobs(&live_with(vec![nightly()]), &target).is_ok());
}

#[test]
fn only_postgres_compares_jobs() {
    let target = schema(NIGHTLY);
    let live = live_with(vec![]);
    let changes = SchemaDiff::compute(&live, &target, DatabaseProvider::Mysql);
    assert!(
        !changes
            .iter()
            .any(|change| matches!(change, Change::JobAdded { .. })),
        "{changes:?}"
    );
}

#[test]
fn jobs_are_scheduled_after_everything_else() {
    let target = schema(NIGHTLY);
    let statements = DdlGenerator::new(DatabaseProvider::Postgres)
        .generate_create_tables(&target)
        .unwrap();
    assert!(
        statements
            .last()
            .is_some_and(|sql| sql.starts_with("SELECT cron.schedule('nightly'")),
        "{statements:?}"
    );

    let live = LiveSchema::default();
    let changes = SchemaDiff::compute(&live, &target, DatabaseProvider::Postgres);
    let ordered = order_changes_for_apply(&changes, &live);
    let position = |predicate: &dyn Fn(&Change) -> bool| {
        ordered
            .iter()
            .position(predicate)
            .unwrap_or_else(|| panic!("{ordered:?}"))
    };
    let extension = position(&|c| matches!(c, Change::CreateExtension { .. }));
    let table = position(&|c| matches!(c, Change::NewTable(_)));
    let job = position(&|c| matches!(c, Change::JobAdded { .. }));
    assert!(extension < job && table < job, "{ordered:?}");
    assert_eq!(job, ordered.len() - 1, "{ordered:?}");
}

#[test]
fn the_plan_reverses_every_job_change() {
    let target = schema(NIGHTLY);
    let declared = target.jobs[0].clone();
    let live = live_with(vec![]);

    let added = Change::JobAdded {
        job: declared.clone(),
    };
    assert_eq!(
        reversal(&target, &live, &added),
        ["SELECT cron.unschedule('nightly')"]
    );

    let mut gone = live_job(2, "vacuum", "@daily", "VACUUM");
    gone.active = false;
    let dropped = Change::JobDropped { job: gone };
    assert_eq!(
        reversal(&target, &live, &dropped),
        [
            "SELECT cron.alter_job(cron.schedule('vacuum', '@daily', $nautilus$VACUUM$nautilus$), active := false)"
        ]
    );

    let mut moved = nightly();
    moved.schedule = "0 4 * * *".to_string();
    let changed = Change::JobChanged {
        from: moved,
        to: declared.clone(),
    };
    assert_eq!(
        reversal(&target, &live, &changed),
        [
            "SELECT cron.schedule('nightly', '0 4 * * *', $nautilus$DELETE FROM sessions WHERE expires_at < now()$nautilus$)"
        ]
    );

    let mut paused = nightly();
    paused.active = false;
    let resumed = Change::JobChanged {
        from: paused,
        to: declared,
    };
    assert_eq!(
        reversal(&target, &live, &resumed),
        [
            "SELECT cron.alter_job(cron.schedule('nightly', '0 3 * * *', $nautilus$DELETE FROM sessions WHERE expires_at < now()$nautilus$), active := false)"
        ]
    );
}

#[test]
fn db_pull_writes_the_jobs_and_pushes_back_unchanged() {
    let mut refresh = live_job(
        2,
        "refresh-stats",
        "*/5 * * * *",
        "\n  SELECT refresh('stats');\n  SELECT refresh(\"totals\");\n",
    );
    refresh.active = false;
    let mut live = live_with(vec![
        nightly(),
        refresh,
        LiveJob {
            name: None,
            ..live_job(3, "", "@hourly", "SELECT 1")
        },
        live_job(4, "odd", "5/10 * * * *", "SELECT 2"),
        LiveJob {
            database: Some("analytics".to_string()),
            ..live_job(5, "reports", "@weekly", "SELECT 3")
        },
    ]);

    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");
    let start = out
        .find("// pg_cron job")
        .unwrap_or_else(|| panic!("{out}"));
    assert_eq!(
        &out[start..],
        r#"// pg_cron job 3 ("@hourly") is not written: it has no name
// pg_cron job 4 ("5/10 * * * *") is not written: its schedule is not one a schema takes: a step needs * or a range before it: write "*/10" or "5-59/10", not "5/10"

#[schedule("0 3 * * *")]
job nightly {
  "DELETE FROM sessions WHERE expires_at < now()"
}

#[schedule("*/5 * * * *")]
#[active(false)]
job "refresh-stats" {
  """
  SELECT refresh('stats');
  SELECT refresh("totals");
  """
}
"#
    );
    assert!(!out.contains("manage_jobs"), "{out}");
    assert!(!out.contains("reports"), "{out}");

    let pulled = common::parse(&out).unwrap();
    let changes = job_changes(&live, &pulled);
    assert!(
        changes.is_empty(),
        "the pulled schema must match: {changes:?}"
    );

    live.manage_jobs = true;
    let out = serialize_live_schema(&live, DatabaseProvider::Postgres, "postgres://localhost/db");
    assert!(out.contains("  manage_jobs = true\n"), "{out}");
}
