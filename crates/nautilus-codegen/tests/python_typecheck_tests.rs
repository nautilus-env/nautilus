//! Check the generated package itself, as when it lives in an application's tree.
//! Silencing imported modules would hide errors in delegates and runtime helpers.

use nautilus_codegen::{GenerateOptions, InstallMode, generate_command};
use std::{env, fs, process::Command};

const SCHEMA: &str = include_str!("fixtures/schemas/python_typecheck.nautilus");
const CONSUMER: &str = include_str!("fixtures/python_typecheck_consumer.py.tpl");
const SIMPLE_SCHEMA: &str = r#"
datasource db {
  provider = "sqlite"
  url = "sqlite://unused.db"
}
model Order {
  id Int @id @default(autoincrement())
  note String
}
"#;

const LIST_FIELDS: &[&str] = &[
    "history",
    "notes",
    "prices",
    "times",
    "identifiers",
    "files",
    "weights",
    "flags",
    "quantities",
    "sequences",
    "addresses",
    "days",
    "windows",
];
/// The lists whose elements the list filters cannot compare: no `where`
/// entry and no `ListUpdate`.
const UNFILTERED_LISTS: &[&str] = &["files", "addresses"];

fn python() -> Option<String> {
    let candidates = env::var("NAUTILUS_PYTHON")
        .map(|value| vec![value])
        .unwrap_or_else(|_| vec!["python3".into(), "python".into()]);
    for candidate in candidates {
        if Command::new(&candidate)
            .args(["-c", "import mypy.version, pydantic"])
            .output()
            .is_ok_and(|output| output.status.success())
        {
            return Some(candidate);
        }
    }
    assert!(
        env::var_os("NAUTILUS_REQUIRE_E2E").is_none(),
        "Python with mypy and pydantic is required"
    );
    eprintln!("skipping Python type check: install mypy and pydantic");
    None
}

fn check_generated_client(interface: &str, source: &str) {
    let Some(python) = python() else { return };
    let fixture = tempfile::tempdir().unwrap();
    let schema = fixture.path().join("schema.nautilus");
    let generated = fixture.path().join("generated");
    fs::write(
        &schema,
        format!(
            "{source}\ngenerator client {{\n  provider = \"nautilus-client-py\"\n  interface = \"{interface}\"\n  output = {:?}\n}}\n", generated.to_str().unwrap()
        ),
    )
    .unwrap();
    generate_command(
        &schema,
        GenerateOptions {
            install: InstallMode::Never,
            ..Default::default()
        },
    )
    .expect("generate client");
    let await_call = if interface == "async" { "await " } else { "" };
    let async_def = if interface == "async" { "async " } else { "" };
    let mut consumer = CONSUMER
        .replace("__ASYNC__", async_def)
        .replace("__AWAIT__", await_call)
        .replace(
            "__TRANSACTION__",
            if interface == "async" {
                "transaction"
            } else {
                "sync_transaction"
            },
        );
    if interface == "async" {
        consumer.push_str(
            r#"


class CustomClient(Nautilus):
    def label(self) -> str:
        return "custom"


async def subclass_context() -> None:
    async with CustomClient() as client:
        assert_type(client, CustomClient)
        assert_type(client.label(), str)
        assert_type(await client.order.find_many(), list[Order])
"#,
        );
    }
    if source == SCHEMA {
        consumer.push_str(&format!(
            "\n\nimport datetime as _dt\nimport ipaddress as _ip\nfrom generated import Interval, QueryEvent, Sql, join, off_query, on_query, raw\nfrom generated.enums import OrderStatus\nfrom generated.models import Lesson\n\n{async_def}def lists(client: Nautilus) -> None:\n"
        ));
        for field in LIST_FIELDS {
            consumer.push_str(&format!(
                "    {await_call}client.order.update(data={{\"{field}\": []}})\n"
            ));
            if !UNFILTERED_LISTS.contains(field) {
                consumer.push_str(&format!(
                    "    {await_call}client.order.update(data={{\"{field}\": {{\"set\": []}}}})\n    {await_call}client.order.find_many(where={{\"{field}\": {{\"is_empty\": True}}}})\n"
                ));
            }
        }
        consumer.push_str(&format!(
            "    {await_call}client.order.find_many(where={{\"notes\": {{\"has\": \"a\", \"has_every\": [\"a\"], \"has_some\": []}}, \"history\": {{\"has\": OrderStatus.PENDING}}, \"quantities\": {{\"has_some\": [1, 2]}}, \"windows\": {{\"has\": _dt.timedelta(minutes=5)}}}})\n    {await_call}client.order.find_many(where={{\"NOT\": {{\"days\": {{\"has\": _dt.date(2026, 1, 2)}}}}}})\n    {await_call}client.order.update(data={{\"notes\": {{\"push\": \"a\"}}, \"history\": {{\"push\": [OrderStatus.SHIPPED]}}, \"windows\": {{\"push\": Interval(days=1)}}}})\n"
        ));
        consumer.push_str(&format!("    {await_call}client.order.aggregate(avg={{\"weight\": True}}, sum={{\"quantity\": True}}, count={{\"weights\": True}})\n"));
        consumer.push_str(&format!("    {await_call}client.order.create(data={{\"status\": OrderStatus.PENDING, \"customerId\": 1, \"xmlNote\": \"<a/>\"}})\n    {await_call}client.order.update(data={{\"xmlNote\": None}})\n    {await_call}client.order.find_many(where={{\"xmlNote\": {{\"is_null\": True}}}})\n    {await_call}client.order.find_many(where={{\"xmlNote\": {{\"is_not_null\": False}}}})\n    {await_call}client.order.aggregate(count={{\"xml_note\": True}})\n    {await_call}client.order.group_by([\"note\"], count={{\"xml_note\": True}}, order={{\"note\": \"asc\"}})\n"));
        consumer.push_str(&format!(
            "    row = {await_call}client.order.create(data={{\"status\": OrderStatus.PENDING, \"customerId\": 1, \"date\": _dt.date(2026, 1, 2), \"clock\": _dt.time(3, 4), \"startsAt\": _dt.datetime.now(_dt.timezone.utc), \"uptime\": _dt.timedelta(hours=1), \"windows\": [Interval(days=1), _dt.timedelta(minutes=5)], \"host\": _ip.ip_interface(\"10.0.0.1\"), \"seats\": 3, \"ratio\": 0.5}})\n    assert row is not None\n    when: _dt.date | None = row.date\n    span: Interval | None = row.uptime\n    {await_call}client.order.find_many(where={{\"date\": {{\"gte\": _dt.date(2026, 1, 1)}}, \"clock\": {{\"lt\": _dt.time(9)}}, \"uptime\": {{\"gt\": _dt.timedelta(hours=1)}}, \"host\": {{\"in_\": [\"10.0.0.1\"]}}, \"network\": None, \"seats\": {{\"lte\": 4}}, \"ratio\": 0.5}})\n    {await_call}client.order.update(data={{\"seats\": {{\"increment\": 1}}, \"uptime\": Interval(months=1)}})\n    {await_call}client.order.aggregate(sum={{\"seats\": True, \"ratio\": True}}, min={{\"date\": True, \"uptime\": True}}, max={{\"host\": True}})\n"
        ));
        consumer.push_str(&format!(
            "    {await_call}client.order.find_many(where={{\"note\": {{\"contains\": \"a\", \"mode\": \"insensitive\"}}}})\n    {await_call}client.order.find_many(where={{\"note\": {{\"in_\": [\"a\"], \"mode\": \"default\"}}}})\n"
        ));
        consumer.push_str(&format!(
            "    counted = {await_call}client.order.find_many(include={{\"_count\": {{\"select\": {{\"children\": True, \"tags\": {{\"where\": {{\"id\": 1}}}}}}}}, \"customer\": {{\"include\": {{\"_count\": True}}}}}}, order_by=[{{\"children\": {{\"_count\": \"desc\"}}}}, {{\"id\": \"asc\"}}])\n    count = counted[0].relation_count\n    children: int | None = count.children if count is not None else None\n    {await_call}client.order.find_many(select={{\"note\": True, \"_count\": True}})\n    {await_call}client.customer.find_many(include={{\"orders\": {{\"include\": {{\"_count\": {{\"select\": {{\"tags\": True}}}}}}}}}})\n"
        ));
        consumer.push_str(&format!(
            "    customers = {await_call}client.customer.find_many(omit={{\"secret\": False, \"name\": True}}, include={{\"orders\": {{\"omit\": {{\"note\": True}}}}, \"profile\": {{\"omit\": {{\"customer_id\": False}}}}}})
    secret: str | None = customers[0].secret
    {await_call}client.customer.create(data={{\"id\": 1, \"name\": \"a\", \"secret\": \"s\"}}, omit={{\"secret\": False}})
    {await_call}client.customer.find_unique(where={{\"id\": 1}}, omit={{\"secret\": False}})
    {await_call}client.customer.update(where={{\"id\": 1}}, data={{\"secret\": \"t\"}}, omit={{\"name\": True}})
"
        ));
        consumer.push_str(&format!(
            "    lessons = {await_call}client.lesson.find_many(where={{\"class\": \"intro\", \"from\": {{\"gte\": 1}}}}, include={{\"in\": True, \"global\": True}}, order_by={{\"class\": \"asc\"}})
    assert_type(lessons[0].class_, str)
    assert_type(lessons[0].from_, int | None)
    assert_type(lessons[0].in_, Lesson | None)
    assert_type(lessons[0].global_, list[Lesson])
    {await_call}client.lesson.create({{\"id\": 1, \"class\": \"intro\", \"slot\": {{\"from\": 9}}}})
"
        ));
        let transaction = if interface == "async" {
            "transaction"
        } else {
            "sync_transaction"
        };
        consumer.push_str(&format!(
            "    raw_rows = {await_call}client.query_raw(\"SELECT 1 AS one WHERE 1 = $1\", 1)
    one: object = raw_rows[0][\"one\"]
    changed: int = {await_call}client.execute_raw(Sql([\"UPDATE t SET d = \", \"\"], [_dt.date(2026, 1, 2)]))
    {await_call}client.query_raw(Sql([\"SELECT * FROM \", \" WHERE id IN (\", \")\"], [raw(\"t\"), join([1, 2])]))
    {async_def}with client.{transaction}() as raw_tx:
        removed: int = {await_call}raw_tx.execute_raw(\"DELETE FROM t WHERE id = ?\", 1)
"
        ));
        consumer.push_str(
            "    def log_query(event: QueryEvent) -> None:
        took: float = event.duration_ms
        text: str = event.sql
        values: list[object] = event.params
        started: _dt.datetime = event.started_at
        failed: bool = not event.success
        request: int | str | None = event.request_id
        transaction: str | None = event.transaction_id
    async def log_later(event: QueryEvent) -> None:
        operation: str = event.operation
    client.on_query(log_query)
    client.on_query(log_later)
    client.on_query(print)
    client.off_query(log_query)
    @client.on_query
    def decorated(event: QueryEvent) -> None:
        pass
    @on_query
    def everywhere(event: QueryEvent) -> None:
        owner: object = event.client
    on_query(log_later)
    off_query(everywhere)
",
        );
        for field in [
            "email",
            "path",
            "attributes",
            "footprint",
            "serviceArea",
            "embedding",
        ] {
            for operator in ["is_null", "is_not_null"] {
                for value in ["True", "False"] {
                    consumer.push_str(&format!(
                        "    {await_call}client.order.find_many(where={{\"{field}\": {{\"{operator}\": {value}}}}})\n"
                    ));
                }
            }
        }
    }
    fs::write(fixture.path().join("app.py"), consumer).unwrap();
    let imports = Command::new(&python)
        .args(["-c", "import app; from generated.models import Order; assert 'nautilus' not in Order.model_fields"])
        .current_dir(fixture.path())
        .output()
        .expect("import generated client and event handlers");
    assert!(
        imports.status.success(),
        "generated {interface} package must import with Pydantic:\n{}",
        String::from_utf8_lossy(&imports.stderr)
    );
    for plugin in [false, true] {
        fs::write(
            fixture.path().join("mypy.ini"),
            if plugin {
                "[mypy]\nplugins = pydantic.mypy\n"
            } else {
                "[mypy]\n"
            },
        )
        .unwrap();
        let output = Command::new(&python)
            .args([
                "-m",
                "mypy",
                "--strict",
                "--no-incremental",
                "--config-file",
                "mypy.ini",
                ".",
            ])
            .current_dir(fixture.path())
            .output()
            .expect("run mypy");
        assert!(
            output.status.success(),
            "{interface} client (pydantic plugin: {plugin}) failed mypy:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    // Match applications that silence generated imports, in both mypy modes.
    for strict in [false, true] {
        let mut command = Command::new(&python);
        command.args([
            "-m",
            "mypy",
            "--follow-imports=silent",
            "--no-incremental",
            "--config-file",
            "mypy.ini",
            "app.py",
        ]);
        if strict {
            command.arg("--strict");
        }
        let output = command
            .current_dir(fixture.path())
            .output()
            .expect("check consumer with silent imports");
        assert!(
            output.status.success(),
            "{interface} consumer (strict: {strict}) failed mypy with silent imports:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let runtime = include_str!("fixtures/python_context_manager.py.tpl")
        .replace("__ASYNC__", async_def)
        .replace(
            "__MOCK__",
            if interface == "async" {
                "AsyncMock"
            } else {
                "Mock"
            },
        )
        .replace(
            "__ASSERT_ONCE__",
            if interface == "async" {
                "assert_awaited_once"
            } else {
                "assert_called_once"
            },
        )
        .replace(
            "__RUN__",
            if interface == "async" {
                "asyncio.run(check_context_manager())"
            } else {
                "check_context_manager()"
            },
        );
    let output = Command::new(&python)
        .args(["-c", &runtime])
        .current_dir(fixture.path())
        .output()
        .expect("exercise generated context manager");
    assert!(
        output.status.success(),
        "{interface} context manager failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    // The package must still reject invalid calls: making delegates Any would
    // make the positive test pass while removing their useful type contract.
    fs::write(
        fixture.path().join("invalid.py"),
        format!(
            "from generated import Nautilus\n\n{async_def}def invalid(client: Nautilus) -> None:\n    {await_call}client.order.find_unique(where={{\"id\": \"wrong\"}})\n    {await_call}client.order.find_many(unknown=True)\n    async with client.transaction() as tx:\n        {await_call}tx.order.find_many(unknown=True)\n"
        ).replace("    async with client.transaction()", &format!("    {async_def}with client.{}()", if interface == "async" { "transaction" } else { "sync_transaction" })),
    ).unwrap();
    let invalid_path = fixture.path().join("invalid.py");
    let mut invalid = fs::read_to_string(&invalid_path).unwrap();
    invalid.push_str(&format!(
        "    {async_def}with Nautilus() as opened:\n        {await_call}opened.order.find_unique(where={{\"id\": \"wrong\"}})\n        {await_call}opened.order.find_many(unknown=True)\n"
    ));
    fs::write(&invalid_path, invalid).unwrap();
    let mut expected_errors = 5;
    if source == SCHEMA {
        let invalid_path = fixture.path().join("invalid.py");
        let mut invalid = fs::read_to_string(&invalid_path).unwrap();
        for field in LIST_FIELDS {
            for call in [
                format!("find_many(where={{\"{field}\": 1}})"),
                format!("find_many(where={{\"{field}\": {{\"equals\": 1}}}})"),
                format!("update(data={{\"{field}\": {{\"increment\": 1}}}})"),
                format!("update(data={{\"{field}\": 1.5}})"),
                format!("aggregate(avg={{\"{field}\": True}})"),
                format!("aggregate(sum={{\"{field}\": True}})"),
            ] {
                invalid.push_str(&format!("    {await_call}client.order.{call}\n"));
                expected_errors += 1;
            }
        }
        for field in UNFILTERED_LISTS {
            for call in [
                format!("update(data={{\"{field}\": {{\"set\": []}}}})"),
                format!("find_many(where={{\"{field}\": {{\"is_empty\": True}}}})"),
            ] {
                invalid.push_str(&format!("    {await_call}client.order.{call}\n"));
                expected_errors += 1;
            }
        }
        for call in [
            "find_many(where={\"notes\": {\"has\": 1}})",
            "find_many(where={\"notes\": {\"has_every\": \"a\"}})",
            "find_many(where={\"notes\": {\"is_empty\": 1}})",
            "update(data={\"notes\": {\"push\": 1}})",
            "update(data={\"history\": {\"push\": \"PENDING\"}})",
            "find_many(where={\"xmlNote\": \"<a/>\"})",
            "find_many(where={\"xmlNote\": {\"equals\": \"<a/>\"}})",
            "find_many(where={\"xmlNote\": {\"contains\": \"a\"}})",
            "find_many(where={\"xmlNote\": {\"is_null\": \"true\"}})",
            "find_many(where={\"note\": {\"contains\": \"a\", \"mode\": \"upper\"}})",
            "find_many(order_by={\"xmlNote\": \"asc\"})",
            "find_many(distinct=[\"xmlNote\"])",
            "stream_many(distinct=[\"xmlNote\"])",
            "explain(distinct=[\"xmlNote\"])",
            "group_by([\"xmlNote\"])",
            "group_by([\"note\"], order={\"xmlNote\": \"asc\"})",
            "aggregate(min={\"xml_note\": True})",
            "aggregate(max={\"xml_note\": True})",
            "find_many(include={\"_count\": {\"select\": {\"customer\": True}}})",
            "find_many(order_by={\"children\": {\"_count\": \"up\"}})",
            "find_many(include={\"_count\": {\"select\": {\"tags\": {\"where\": {\"nope\": 1}}}}})",
            "find_many(select={\"_count\": 1})",
            "find_many(omit={\"id\": True})",
            "find_many(omit={\"nope\": True})",
            "find_many(omit={\"note\": 1})",
            "create_many([], skip_duplicates=\"yes\")",
        ] {
            let prefix = if call.starts_with("stream_many") {
                ""
            } else {
                await_call
            };
            invalid.push_str(&format!("    {prefix}client.order.{call}\n"));
            expected_errors += 1;
        }
        invalid.push_str(&format!(
            "    {await_call}client.customer.find_many(include={{\"orders\": {{\"omit\": {{\"nope\": True}}}}}})
    hidden = {await_call}client.customer.find_first_or_throw()
    leaked: str = hidden.secret
    {await_call}client.query_raw(1)
    raw_count: str = {await_call}client.execute_raw(\"DELETE FROM t\")
    join(1)
    client.on_query(1)
    client.on_query(lambda event: event.nope)
"
        ));
        expected_errors += 7;
        invalid.push_str(
            "    from generated import on_query
    on_query(1)
    on_query(lambda event: event.nope)
",
        );
        expected_errors += 2;
        // A composite's keys are the schema's field names: the first call is
        // valid, the snake_case key of the second is not one of them.
        invalid.push_str(&format!(
            "    {await_call}client.order.update(data={{\"addresses\": [{{\"street\": \"s\", \"postCode\": \"p\"}}]}})
    {await_call}client.order.update(data={{\"addresses\": [{{\"street\": \"s\", \"post_code\": \"p\"}}]}})
"
        ));
        expected_errors += 1;
        for field in [
            "email",
            "path",
            "attributes",
            "footprint",
            "serviceArea",
            "embedding",
        ] {
            for operator in ["is_null", "is_not_null"] {
                invalid.push_str(&format!(
                    "    {await_call}client.order.find_many(where={{\"{field}\": {{\"{operator}\": 1}}}})\n"
                ));
                expected_errors += 1;
            }
        }
        fs::write(invalid_path, invalid).unwrap();
    }
    let output = Command::new(&python)
        .args([
            "-m",
            "mypy",
            "--strict",
            "--no-incremental",
            "--config-file",
            "mypy.ini",
            "invalid.py",
        ])
        .current_dir(fixture.path())
        .output()
        .expect("check invalid calls");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !output.status.success()
            && stdout.contains(&format!("Found {expected_errors} errors in 1 file")),
        "invalid calls must report {expected_errors} errors:\n{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn generated_async_client_passes_mypy_strict() {
    check_generated_client("async", SCHEMA);
}

#[test]
fn generated_sync_client_passes_mypy_strict() {
    check_generated_client("sync", SCHEMA);
}

#[test]
fn generated_simple_clients_pass_mypy_strict() {
    for interface in ["async", "sync"] {
        check_generated_client(interface, SIMPLE_SCHEMA);
    }
}
