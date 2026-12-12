//! `job` blocks: pg_cron jobs with `#[schedule]` and `#[active]`.

use nautilus_schema::analysis::{DocumentSymbolKind, document_symbols};
use nautilus_schema::ir::JobIr;
use nautilus_schema::{
    CompletionKind, Severity, analyze, completion, format_schema, hover, validate_schema_source,
};

const DATASOURCE: &str = r#"datasource db {
  provider   = "postgresql"
  url        = env("DATABASE_URL")
  extensions = [pg_cron]
}

model Session {
  id Int @id
  @@map("sessions")
}
"#;

const JOBS: &str = r#"
#[schedule("0 3 * * *")]
job nightly_cleanup {
  """
  DELETE FROM sessions
  WHERE id < 0
  """
}

#[active(false)]
#[schedule("30 seconds")]
job "refresh-stats" {
  "SELECT 1"
}
"#;

fn schema(jobs: &str) -> String {
    format!("{DATASOURCE}{jobs}")
}

fn jobs_of(source: &str) -> Vec<JobIr> {
    validate_schema_source(source)
        .unwrap_or_else(|e| panic!("{e}"))
        .ir
        .jobs
}

fn errors_of(source: &str) -> Vec<String> {
    analyze(source)
        .diagnostics
        .into_iter()
        .filter(|d| d.severity == Severity::Error)
        .map(|d| d.message)
        .collect()
}

fn assert_error(source: &str, expected: &str) {
    let errors = errors_of(source);
    assert!(
        errors.iter().any(|e| e.contains(expected)),
        "expected an error containing {expected:?}, got {errors:#?}"
    );
}

fn labels_at(source: &str, marker: &str) -> Vec<String> {
    let offset = source.find(marker).expect("marker") + marker.len();
    let source = source.replacen(marker, &marker.replace('|', ""), 1);
    completion(&source, offset - 1)
        .into_iter()
        .map(|item| item.label)
        .collect()
}

#[test]
fn the_ir_holds_the_name_schedule_command_and_state() {
    let jobs = jobs_of(&schema(JOBS));
    let summary: Vec<(&str, &str, &str, bool)> = jobs
        .iter()
        .map(|job| {
            (
                job.name.as_str(),
                job.schedule.as_str(),
                job.command.as_str(),
                job.active,
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            (
                "nightly_cleanup",
                "0 3 * * *",
                "DELETE FROM sessions\nWHERE id < 0",
                true
            ),
            ("refresh-stats", "30 seconds", "SELECT 1", false),
        ]
    );
}

#[test]
fn the_grammar_rejects_what_a_job_cannot_be() {
    for (job, expected) in [
        ("job {\n  \"x\"\n}", "Expected the job name after `job`"),
        ("job a {\n}", "The body of a job is the SQL command it runs"),
        ("job a {\n  \"x\"\n  \"y\"\n}", "A job holds one string"),
        (
            "#[language(sql)]\njob a {\n  \"x\"\n}",
            "Unknown job attribute 'language'. Valid attributes: schedule, active",
        ),
        (
            "#[schedule]\njob a {\n  \"x\"\n}",
            "#[schedule] needs a value: #[schedule(\"0 3 * * *\")]",
        ),
        (
            "#[schedule(daily)]\njob a {\n  \"x\"\n}",
            "#[schedule] takes #[schedule(\"0 3 * * *\")]",
        ),
        (
            "#[active(\"no\")]\njob a {\n  \"x\"\n}",
            "#[active] takes #[active(false)]",
        ),
        (
            "#[schedule(\"* * * * *\")]\nfunction f() {\n  \"x\"\n}",
            "Unknown function attribute 'schedule'",
        ),
    ] {
        assert_error(&schema(job), expected);
    }
}

#[test]
fn a_parse_error_in_a_job_leaves_the_next_declaration_parsed() {
    let source =
        schema("job {\n  \"x\"\n}\n\njob next {\n  \"y\"\n}\n\nmodel After {\n  id Int @id\n}\n");
    let ast = analyze(&source).ast.unwrap();
    assert!(ast.jobs().any(|job| job.name.name == "next"));
    assert!(ast.models().any(|model| model.name.value == "After"));
}

#[test]
fn the_validator_applies_pg_cron_rules() {
    for (job, expected) in [
        (
            "job a {\n  \"x\"\n}",
            "Job 'a' needs #[schedule(\"...\")] above it",
        ),
        (
            "#[schedule(\"61 * * * *\")]\njob a {\n  \"x\"\n}",
            "Invalid schedule \"61 * * * *\" on job 'a': 61 is out of range for the minute (0-59)",
        ),
        (
            "#[schedule(\"0 3 * * * *\")]\njob a {\n  \"x\"\n}",
            "it has 6 fields; a schedule has five",
        ),
        (
            "#[schedule(\"90 seconds\")]\njob a {\n  \"x\"\n}",
            "an interval schedule takes 1 to 59 seconds",
        ),
        (
            "#[schedule(\"@daily\")]\n#[schedule(\"@hourly\")]\njob a {\n  \"x\"\n}",
            "#[schedule] is written twice on job 'a'",
        ),
        (
            "#[schedule(\"@daily\")]\njob a {\n  \"  \"\n}",
            "Job 'a' has an empty command",
        ),
        (
            "#[schedule(\"@daily\")]\njob \"\" {\n  \"x\"\n}",
            "A job name must not be empty",
        ),
        (
            &format!(
                "#[schedule(\"@daily\")]\njob \"{}\" {{\n  \"x\"\n}}",
                "j".repeat(64)
            ),
            "exceeds the 63-byte identifier limit",
        ),
        (
            "#[schedule(\"@daily\")]\njob a {\n  \"x\"\n}\n#[schedule(\"@daily\")]\njob \"a\" {\n  \"y\"\n}",
            "Job 'a' is declared twice",
        ),
    ] {
        assert_error(&schema(job), expected);
    }
}

#[test]
fn a_job_needs_pg_cron_and_postgres() {
    let without = r#"datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
}

#[schedule("@daily")]
job a {
  "SELECT 1"
}
"#;
    assert_error(
        without,
        "Job 'a' needs pg_cron: add it to the datasource's extensions",
    );

    let structured = without.replace(
        "url      = env(\"DATABASE_URL\")",
        "url        = env(\"DATABASE_URL\")\n  extensions = [extension(name = \"pg_cron\", schema = \"pg_catalog\")]",
    );
    assert_eq!(jobs_of(&structured).len(), 1);

    let mysql = schema(JOBS).replace("postgresql", "mysql");
    assert_error(
        &mysql,
        "Job 'nightly_cleanup' is not supported by provider 'mysql'",
    );
}

#[test]
fn manage_jobs_is_a_postgres_boolean_that_needs_pg_cron() {
    let managed = schema(JOBS).replace(
        "extensions = [pg_cron]",
        "extensions = [pg_cron]\n  manage_jobs = true",
    );
    let ir = validate_schema_source(&managed).unwrap().ir;
    assert!(ir.datasource.unwrap().manage_jobs);

    let without_extension = schema("").replace("extensions = [pg_cron]", "manage_jobs = true");
    assert_error(
        &without_extension,
        "Datasource 'manage_jobs' needs pg_cron among the datasource's extensions",
    );
    assert_error(
        &schema("").replace("extensions = [pg_cron]", "manage_jobs = \"yes\""),
        "Datasource 'manage_jobs' must be a boolean literal",
    );
    assert_error(
        &schema("")
            .replace("postgresql", "sqlite")
            .replace("extensions = [pg_cron]", "manage_jobs = true"),
        "Datasource field 'manage_jobs' is only supported for the 'postgresql' provider",
    );
}

#[test]
fn pg_cron_is_a_known_extension() {
    let warnings: Vec<String> = analyze(&schema(""))
        .diagnostics
        .into_iter()
        .filter(|d| d.severity == Severity::Warning)
        .map(|d| d.message)
        .collect();
    assert!(warnings.is_empty(), "{warnings:?}");
}

#[test]
fn format_orders_attributes_and_keeps_names_comments_and_commands() {
    let source = schema(
        r#"
// Paused for now.
#[active(false)] // until the import ends
#[schedule("0 3 * * *")]
job   "refresh-stats"   {
      """
      SELECT 1;
        SELECT 2
      """
}
job plain { "SELECT 3" }
"#,
    );
    let outcome = nautilus_schema::parse_schema_source_with_recovery(&source).unwrap();
    let output = format_schema(&outcome.ast, &source);
    assert!(
        output.contains(
            "// Paused for now.\n#[schedule(\"0 3 * * *\")]\n#[active(false)]  // until the import ends\njob \"refresh-stats\" {\n  \"\"\"\n  SELECT 1;\n    SELECT 2\n  \"\"\"\n}\n\njob plain {\n  \"SELECT 3\"\n}\n"
        ),
        "{output}"
    );
    let again = nautilus_schema::parse_schema_source_with_recovery(&output).unwrap();
    assert_eq!(format_schema(&again.ast, &output), output);
}

#[test]
fn completion_offers_job_attributes_above_a_job() {
    let source = schema("#[schedule(\"@daily\")]\n#[|]\njob a {\n  \"x\"\n}\n");
    let labels = labels_at(&source, "#[|");
    assert_eq!(labels, ["active(false)"]);

    let below_nothing = schema("#[schedule(\"@daily\")]\n#[|]\n");
    assert_eq!(labels_at(&below_nothing, "#[|"), ["active(false)"]);

    let fresh = schema("#[|]\n");
    let labels = labels_at(&fresh, "#[|");
    assert!(labels.contains(&"schedule(\"\")".to_string()), "{labels:?}");
    assert!(labels.contains(&"language()".to_string()), "{labels:?}");

    let function = schema("#[|]\nfunction f() Int {\n  \"x\"\n}\n");
    let labels = labels_at(&function, "#[|");
    assert!(
        !labels.iter().any(|l| l.starts_with("schedule")),
        "{labels:?}"
    );

    let items = completion(&schema("#"), schema("#").len());
    let schedule = items.iter().find(|i| i.label == "schedule(\"\")").unwrap();
    assert_eq!(schedule.kind, CompletionKind::FunctionAttribute);
    assert_eq!(
        schedule.insert_text.as_deref(),
        Some("[schedule(\"${1:0 3 * * *}\")]")
    );
}

#[test]
fn completion_offers_schedules_states_and_the_header() {
    let labels = labels_at(
        &schema("#[schedule(|)]\njob a {\n  \"x\"\n}\n"),
        "#[schedule(|",
    );
    assert!(labels.contains(&"\"0 3 * * *\"".to_string()), "{labels:?}");
    assert!(labels.contains(&"\"30 seconds\"".to_string()), "{labels:?}");
    assert!(labels_at(&schema("#[schedule(\"0 |\")]\n"), "#[schedule(\"0 |").is_empty());
    assert_eq!(
        labels_at(&schema("#[active(|)]\n"), "#[active(|"),
        ["false", "true"]
    );

    let header = schema("#[schedule(\"@daily\")]\n|");
    assert_eq!(labels_at(&header, "\n|"), ["job"]);

    let top = completion(DATASOURCE, DATASOURCE.len());
    let job = top.iter().find(|i| i.label == "job").unwrap();
    assert!(job.is_snippet);
    assert!(
        job.insert_text
            .as_deref()
            .unwrap()
            .starts_with("#[schedule(\"${1:0 3 * * *}\")]\njob ${2:name} {")
    );

    let body = schema("#[schedule(\"@daily\")]\njob a {\n  |\n}\n");
    assert_eq!(labels_at(&body, "  |"), ["\"\"\""]);
    let name = schema("#[schedule(\"@daily\")]\njob |");
    assert!(labels_at(&name, "job |").is_empty());
}

#[test]
fn hover_explains_the_keyword_attributes_and_the_job() {
    let source = schema(JOBS);
    let at = |needle: &str, shift: usize| {
        hover(&source, source.find(needle).unwrap() + shift)
            .unwrap()
            .content
    };
    assert!(at("job nightly", 1).starts_with("**job**  \nA pg_cron job"));
    let schedule = at("schedule(\"0 3", 2);
    assert!(schedule.starts_with("**#[schedule(\"0 3 \\* \\* \\*\")]**  \n"));
    assert!(schedule.contains("Times are in GMT"));
    assert!(at("active(false)", 2).starts_with("**#[active(false)]**"));
    assert_eq!(
        at("nightly_cleanup", 2),
        "**job** `nightly_cleanup`  \n**Schedule:** `0 3 * * *`, in GMT unless the server sets `cron.timezone`"
    );
    assert!(at("\"refresh-stats\"", 2).ends_with("Paused: pg_cron keeps it but does not run it."));
    assert_eq!(hover(&source, source.find("DELETE").unwrap()), None);
}

#[test]
fn outline_lists_jobs_with_their_schedule() {
    let source = schema(JOBS);
    let ast = analyze(&source).ast.unwrap();
    let jobs: Vec<_> = document_symbols(&ast)
        .into_iter()
        .filter(|s| s.kind == DocumentSymbolKind::Job)
        .map(|s| (s.name, s.detail.unwrap_or_default()))
        .collect();
    assert_eq!(
        jobs,
        [
            ("nightly_cleanup".to_string(), "0 3 * * *".to_string()),
            ("refresh-stats".to_string(), "30 seconds".to_string()),
        ]
    );
}

#[test]
fn a_model_field_named_job_is_still_a_field() {
    let source = schema("model Worker {\n  id  Int    @id\n  job String\n}\n");
    assert!(errors_of(&source).is_empty(), "{:?}", errors_of(&source));
}
