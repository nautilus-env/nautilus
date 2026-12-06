use nautilus_codegen::{
    GenerateOptions, InstallMode, generate_command,
    java::generate_java_client,
    js::{
        generate_all_js_models, generate_js_client, generate_js_enums, generate_js_models_index,
        js_runtime_files,
    },
    writer::{JsOutput, write_java_code, write_js_code},
};
use nautilus_schema::{ir::SchemaIr, validate_schema_source};
use std::{
    collections::BTreeMap,
    env,
    ffi::OsString,
    fs,
    io::Write,
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::OnceLock,
};
use tempfile::TempDir;

const ROW_COUNT: usize = 10_050;
const BREAK_AFTER: usize = 10;
const TAIL_SKIP: usize = ROW_COUNT - 1;
const EXPECTED_FOLLOW: &str = "User-00001,User-00002,User-00003,User-00004,User-00005";
const EXPECTED_TAIL: &str = "User-10050";
const JAVA_JACKSON_VERSION: &str = "2.23.0";
const JAVA_JACKSON_ANNOTATIONS_VERSION: &str = "2.23";
const PYDANTIC_STUB: &str = include_str!("fixtures/stream_runtime_e2e/pydantic_stub.py");
const PYTHON_RUNNER_TEMPLATE: &str =
    include_str!("fixtures/stream_runtime_e2e/run_python_stream_many.py.tpl");
const JS_PACKAGE_JSON: &str = include_str!("fixtures/stream_runtime_e2e/package.json");
const JS_RUNNER_TEMPLATE: &str =
    include_str!("fixtures/stream_runtime_e2e/run_js_stream_many.mjs.tpl");
const JAVA_RUNNER_TEMPLATE: &str =
    include_str!("fixtures/stream_runtime_e2e/StreamManyE2e.java.tpl");

const BASE_SCHEMA: &str = r#"
datasource db {
  provider = "sqlite"
  url      = env("DATABASE_URL")
}

model User {
  id   Int    @id @default(autoincrement())
  name String
}
"#;

const JAVA_SCHEMA: &str = r#"
datasource db {
  provider = "sqlite"
  url      = env("DATABASE_URL")
}

generator client {
  provider    = "nautilus-client-java"
  output      = "./generated-java"
  package     = "com.acme.db"
  group_id    = "com.acme"
  artifact_id = "db-client"
  interface   = "sync"
}

model User {
  id   Int    @id @default(autoincrement())
  name String
}
"#;

const ENUM_FILTER_SCHEMA: &str = r#"
datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
}

enum Status {
  PENDING
  DONE
}

model Task {
  id       Int     @id @default(autoincrement())
  status   Status
  previous Status?
}
"#;

struct Fixture {
    _tempdir: TempDir,
    root: PathBuf,
    schema_path: PathBuf,
    bin_path: PathBuf,
    path_env: OsString,
}

fn validate(source: &str) -> SchemaIr {
    validate_schema_source(source)
        .expect("schema validation failed")
        .ir
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crate dir should have a parent")
        .parent()
        .expect("workspace root should exist")
        .to_path_buf()
}

fn binary_name() -> &'static str {
    if cfg!(windows) {
        "nautilus.exe"
    } else {
        "nautilus"
    }
}

fn command_exists(name: &str) -> bool {
    Command::new(name)
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn skip_missing_prerequisite(reason: &str) {
    assert!(
        env::var_os("NAUTILUS_REQUIRE_E2E").is_none(),
        "required E2E prerequisite missing: {reason}"
    );
    eprintln!("skipping codegen runtime E2E test: {reason}");
}

fn commands_available(commands: &[&str]) -> bool {
    for command in commands {
        if !command_exists(command) {
            skip_missing_prerequisite(&format!("{command} is not available"));
            return false;
        }
    }
    true
}

fn python_executable() -> Option<&'static str> {
    let executable = ["python3", "python"]
        .into_iter()
        .find(|name| command_exists(name));
    if executable.is_none() {
        skip_missing_prerequisite("python3/python is not available");
    }
    executable
}

fn prefixed_path(dir: &Path) -> OsString {
    let mut paths = vec![dir.to_path_buf()];
    if let Some(current) = env::var_os("PATH") {
        paths.extend(env::split_paths(&current));
    }
    env::join_paths(paths).expect("failed to construct PATH")
}

fn format_name(index: usize) -> String {
    format!("User-{index:05}")
}

fn assert_common_output(values: &BTreeMap<String, String>) {
    let expected_count = BREAK_AFTER.to_string();
    let expected_first = format_name(1);
    let expected_tenth = format_name(BREAK_AFTER);

    assert_eq!(
        values.get("count").map(String::as_str),
        Some(expected_count.as_str())
    );
    assert_eq!(
        values.get("first").map(String::as_str),
        Some(expected_first.as_str())
    );
    assert_eq!(
        values.get("tenth").map(String::as_str),
        Some(expected_tenth.as_str())
    );
    assert_eq!(
        values.get("follow").map(String::as_str),
        Some(EXPECTED_FOLLOW)
    );
    assert_eq!(values.get("tail").map(String::as_str), Some(EXPECTED_TAIL));
}

fn parse_key_values(stdout: &str) -> BTreeMap<String, String> {
    stdout
        .lines()
        .filter_map(|line| line.trim().split_once('='))
        .map(|(key, value)| (key.trim().to_string(), value.trim().to_string()))
        .collect()
}

fn render_fixture(template: &str, replacements: &[(&str, &str)]) -> String {
    let mut rendered = template.to_string();
    for (placeholder, value) in replacements {
        rendered = rendered.replace(placeholder, value);
    }
    rendered
}

fn render_output(output: &Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    format!("stdout:\n{stdout}\n\nstderr:\n{stderr}")
}

fn run_checked(command: &mut Command, context: &str) -> String {
    let output = command
        .env_remove("DATABASE_URL")
        .output()
        .unwrap_or_else(|error| panic!("{context}: failed to execute command: {error}"));
    assert!(
        output.status.success(),
        "{context}: command failed\n{}",
        render_output(&output)
    );
    String::from_utf8(output.stdout).expect("stdout should be valid utf-8")
}

fn ensure_nautilus_binary() -> PathBuf {
    static BIN: OnceLock<PathBuf> = OnceLock::new();

    BIN.get_or_init(|| {
        let root = workspace_root();
        let path = root.join("target").join("debug").join(binary_name());
        if path.is_file() {
            return path;
        }

        let status = Command::new("cargo")
            .args([
                "build",
                "--quiet",
                "--offline",
                "--package",
                "nautilus-orm",
                "--bin",
                "nautilus",
            ])
            .current_dir(&root)
            .status()
            .expect("failed to run cargo build for nautilus binary");

        assert!(
            status.success(),
            "failed to build workspace nautilus binary"
        );
        assert!(
            path.is_file(),
            "nautilus binary was not produced at {path:?}"
        );
        path
    })
    .clone()
}

fn create_fixture(prefix: &str) -> Fixture {
    let root = workspace_root();
    let tempdir = tempfile::tempdir_in(&root).expect("failed to create tempdir in workspace");
    let fixture_root = tempdir.path().to_path_buf();
    let db_path = fixture_root.join("stream-many-e2e.sqlite");
    let schema_path = fixture_root.join("schema.nautilus");
    let db_url = format!("sqlite:///{}", db_path.to_string_lossy().replace('\\', "/"));
    let dot_env = fixture_root.join(".env");

    seed_sqlite_database(&db_path, prefix);
    fs::write(&schema_path, BASE_SCHEMA).expect("failed to write schema");
    fs::write(&dot_env, format!("DATABASE_URL={db_url}\n")).expect("failed to write .env");

    let bin_path = ensure_nautilus_binary();
    let bin_dir = bin_path
        .parent()
        .expect("nautilus binary should have a parent directory")
        .to_path_buf();

    Fixture {
        _tempdir: tempdir,
        root: fixture_root,
        schema_path,
        bin_path,
        path_env: prefixed_path(&bin_dir),
    }
}

fn seed_sqlite_database(db_path: &Path, label: &str) {
    let sql = format!(
        r#"
PRAGMA journal_mode = WAL;
CREATE TABLE "User" (
  id   INTEGER PRIMARY KEY AUTOINCREMENT,
  name TEXT NOT NULL
);
WITH RECURSIVE seq(x) AS (
  SELECT 1
  UNION ALL
  SELECT x + 1 FROM seq WHERE x < {ROW_COUNT}
)
INSERT INTO "User"(name)
SELECT printf('User-%05d', x) FROM seq;
"#
    );

    let mut child = Command::new("sqlite3")
        .arg(db_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|error| panic!("failed to spawn sqlite3 for {label}: {error}"));

    child
        .stdin
        .as_mut()
        .expect("sqlite3 stdin should be available")
        .write_all(sql.as_bytes())
        .expect("failed to write sqlite seed SQL");

    let output = child
        .wait_with_output()
        .expect("failed to wait for sqlite3");
    assert!(
        output.status.success(),
        "sqlite3 failed while creating fixture {label}\n{}",
        render_output(&output)
    );
}

fn generate_python_client_fixture(output_dir: &Path, schema_path: &str) {
    fs::write(
        schema_path,
        format!(
            "{BASE_SCHEMA}\ngenerator client {{\n  provider = \"nautilus-client-py\"\n  interface = \"async\"\n  output = {:?}\n}}\n",
            output_dir.to_str().expect("python output path should be utf-8"),
        ),
    )
    .expect("failed to write Python generator configuration");
    generate_command(
        Path::new(schema_path),
        GenerateOptions {
            install: InstallMode::Never,
            ..Default::default()
        },
    )
    .expect("failed to generate Python client");
}

#[test]
fn generated_python_modules_preserve_public_imports() {
    use nautilus_codegen::{
        extension_types::{ExtensionRegistry, generate_python_extension_files},
        python::{
            generate_all_python_models, generate_python_client, generate_python_composite_types,
            generate_python_enums, python_runtime_files,
        },
        writer::write_python_code,
    };

    let Some(python) = python_executable() else {
        return;
    };
    let fixture = tempfile::tempdir_in(workspace_root()).unwrap();
    let schema_path = fixture.path().join("schema.nautilus");
    let modular_output = fixture.path().join("modular_client");
    let source = format!(
        "{}\ngenerator client {{\n  provider = \"nautilus-client-py\"\n  interface = \"async\"\n  output = {:?}\n}}\n",
        include_str!("fixtures/schemas/python_imports.nautilus"),
        modular_output.to_str().unwrap(),
    );
    fs::write(&schema_path, &source).unwrap();
    let ir = validate(&source);
    let extensions = ExtensionRegistry::from_schema(&ir);
    write_python_code(
        fixture.path().join("source_client").to_str().unwrap(),
        &generate_all_python_models(&ir, true, 5).unwrap(),
        Some(generate_python_enums(&ir.enums).unwrap()),
        generate_python_composite_types(&ir.composite_types).unwrap(),
        &generate_python_extension_files(&extensions).unwrap(),
        Some(generate_python_client(&ir.models, "schema.nautilus", true).unwrap()),
        &python_runtime_files(),
    )
    .unwrap();
    generate_command(
        &schema_path,
        GenerateOptions {
            install: InstallMode::Never,
            ..Default::default()
        },
    )
    .unwrap();
    fs::write(fixture.path().join("pydantic.py"), PYDANTIC_STUB).unwrap();
    let runner = fixture.path().join("check_imports.py");
    fs::write(
        &runner,
        include_str!("fixtures/stream_runtime_e2e/check_python_imports.py"),
    )
    .unwrap();
    run_checked(
        Command::new(python)
            .arg(runner)
            .env("PYTHONPATH", fixture.path()),
        "Python public import compatibility",
    );
}

#[test]
fn generated_python_extension_null_filters_preserve_booleans() {
    let Some(python) = env::var("NAUTILUS_PYTHON")
        .ok()
        .or_else(|| python_executable().map(str::to_string))
    else {
        return;
    };
    for interface in ["async", "sync"] {
        let fixture = tempfile::tempdir_in(workspace_root()).unwrap();
        let schema = fixture.path().join("schema.nautilus");
        let output = fixture.path().join("pyclient");
        fs::write(
            &schema,
            format!(
                r#"
datasource db {{ provider = "postgresql" url = env("DATABASE_URL") extensions = [citext, ltree, hstore, postgis, vector] }}
generator client {{ provider = "nautilus-client-py" interface = "{interface}" output = {:?} }}
model Order {{
  id Int @id
  emailAddress Citext? @map("email_value")
  routePath Ltree? @map("route_value")
  attributeMap Hstore? @map("attribute_value")
  footprint Geometry? @map("footprint_value")
  serviceArea Geography? @map("service_value")
  embedding Vector(3)? @map("embedding_value")
}}
"#,
                output.to_str().unwrap()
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
        .unwrap();
        if env::var_os("NAUTILUS_PYTHON").is_none() {
            fs::write(fixture.path().join("pydantic.py"), PYDANTIC_STUB).unwrap();
        }
        let runner = fixture.path().join("check_null_filters.py");
        fs::write(
            &runner,
            include_str!("fixtures/stream_runtime_e2e/check_python_extension_null_filters.py"),
        )
        .unwrap();
        let stdout = run_checked(
            Command::new(&python)
                .arg(runner)
                .env("PYTHONPATH", fixture.path()),
            &format!("Python {interface} extension null filters"),
        );
        assert_eq!(
            parse_key_values(&stdout)
                .get("extension_null_filters")
                .map(String::as_str),
            Some("ok")
        );
    }
}

fn generate_js_client_fixture(output_dir: &Path, schema_path: &str) {
    write_js_client(&validate(BASE_SCHEMA), output_dir, schema_path);
}

fn write_js_client(ir: &SchemaIr, output_dir: &Path, schema_path: &str) {
    use nautilus_codegen::extension_types::{ExtensionRegistry, generate_js_extension_files};

    let (js_models, dts_models) =
        generate_all_js_models(ir).expect("generate_all_js_models should succeed");
    let (js_client, dts_client) =
        generate_js_client(&ir.models, schema_path).expect("generate_js_client should succeed");
    let (js_models_index, dts_models_index) =
        generate_js_models_index(&js_models).expect("generate_js_models_index should succeed");
    let (js_enums, dts_enums) = if ir.enums.is_empty() {
        (None, None)
    } else {
        let (js, dts) = generate_js_enums(&ir.enums).expect("generate_js_enums should succeed");
        (Some(js), Some(dts))
    };
    let runtime_files = js_runtime_files();
    let (js_extension_files, dts_extension_files) =
        generate_js_extension_files(&ExtensionRegistry::from_schema(ir)).unwrap();

    write_js_code(
        output_dir.to_str().expect("js output path should be utf-8"),
        JsOutput {
            js_models: &js_models,
            dts_models: &dts_models,
            js_enums,
            dts_enums,
            js_extension_files: &js_extension_files,
            dts_extension_files: &dts_extension_files,
            js_client: Some(js_client),
            dts_client: Some(dts_client),
            js_models_index: Some(js_models_index),
            dts_models_index: Some(dts_models_index),
            runtime_files: &runtime_files,
            ..JsOutput::default()
        },
    )
    .expect("failed to write generated js client");
}

/// The `node_modules` of `tools/js-runtime`, or `None` after reporting why the
/// TypeScript check is skipped.
fn typescript_dependencies() -> Option<PathBuf> {
    if !commands_available(&["node"]) {
        return None;
    }
    let dependencies = workspace_root().join("tools/js-runtime/node_modules");
    if !dependencies.join("typescript/bin/tsc").is_file() {
        skip_missing_prerequisite("run npm ci in tools/js-runtime to install TypeScript");
        return None;
    }
    Some(dependencies)
}

/// Type-check `consumer`, which imports the client generated from `ir` as
/// `./jsclient`, in strict mode.
fn check_typescript_consumer(dependencies: &Path, ir: &SchemaIr, consumer: &str, context: &str) {
    let fixture = tempfile::tempdir().expect("failed to create TypeScript fixture");
    write_js_client(ir, &fixture.path().join("jsclient"), "schema.nautilus");
    fs::write(fixture.path().join("package.json"), JS_PACKAGE_JSON)
        .expect("failed to write TypeScript fixture package.json");
    let consumer_path = fixture.path().join("consumer.ts");
    fs::write(&consumer_path, consumer).expect("failed to write TypeScript consumer");
    run_checked(
        Command::new("node")
            .arg(dependencies.join("typescript/bin/tsc"))
            .args([
                "--noEmit",
                "--strict",
                "--target",
                "ES2020",
                "--module",
                "NodeNext",
                "--types",
                "node",
                "--typeRoots",
            ])
            .arg(dependencies.join("@types"))
            .arg(consumer_path),
        context,
    );
}

#[test]
fn generated_js_declarations_compile() {
    let Some(dependencies) = typescript_dependencies() else {
        return;
    };
    check_typescript_consumer(
        &dependencies,
        &validate(BASE_SCHEMA),
        include_str!("fixtures/stream_runtime_e2e/js_type_consumer.ts"),
        "generated TypeScript declarations",
    );
}

#[test]
fn generated_js_relations_and_transaction_delegates_compile() {
    let Some(dependencies) = typescript_dependencies() else {
        return;
    };
    check_typescript_consumer(
        &dependencies,
        &validate(include_str!("fixtures/schemas/blog_relations.nautilus")),
        r#"
import { Nautilus, type PostModel, type StringFilter, type TransactionClient } from './jsclient/index.js';

const db = new Nautilus();
const displayName: StringFilter = { startsWith: 'A' };
async function read(tx: TransactionClient): Promise<PostModel[]> {
    await tx.user.findMany({
        where: { displayName },
        include: { posts: { where: { authorId: 1 }, take: 2, include: { comments: true } } },
    });
    // @ts-expect-error unknown field of the included model
    await tx.user.findMany({ include: { posts: { where: { displayName } } } });
    // @ts-expect-error the transaction has only generated model delegates
    await tx.missing.findMany();
    return tx.post.findMany();
}
const result: Promise<PostModel[]> = db.$transaction(read);
"#,
        "generated declarations for relations and transactions",
    );
}

#[test]
fn generated_js_filter_operators_match_scalar_types() {
    let Some(dependencies) = typescript_dependencies() else {
        return;
    };
    check_typescript_consumer(
        &dependencies,
        &validate(
            r#"
datasource db {
  provider = "postgresql"
  url = env("DATABASE_URL")
  extensions = [postgis, ltree]
}
model Point {
  id Uuid @id
  label String
  score Decimal(10, 2)
  path Ltree
  shape Geometry?
}
"#,
        ),
        r#"
import type { PointWhereInput } from './jsclient/index.js';
const filter: PointWhereInput = {
    id: { equals: 'a', notIn: ['b'] },
    label: { contains: 'a', mode: 'insensitive' },
    score: { gte: '2.50', in: ['2.50', '3.75'] },
    path: { startsWith: 'top.' },
    shape: { equals: 'POINT(1 1)', isNotNull: true },
};
// @ts-expect-error UUID does not take text pattern filters
const uuidPattern: PointWhereInput = { id: { contains: 'a' } };
// @ts-expect-error Decimal does not take text pattern filters
const decimalPattern: PointWhereInput = { score: { endsWith: '50' } };
// @ts-expect-error Geometry takes equality or null checks
const spatialPattern: PointWhereInput = { shape: { contains: 'POINT' } };
// @ts-expect-error Ltree does not take a case-insensitive mode
const ltreeMode: PointWhereInput = { path: { mode: 'insensitive' } };
"#,
        "generated scalar filter types",
    );
}

#[test]
fn generated_js_enum_filters_compile() {
    let Some(dependencies) = typescript_dependencies() else {
        return;
    };
    check_typescript_consumer(
        &dependencies,
        &validate(ENUM_FILTER_SCHEMA),
        include_str!("fixtures/stream_runtime_e2e/js_enum_filter_consumer.ts"),
        "generated TypeScript enum filters",
    );
}

const JS_LIST_SCHEMA: &str = r#"
datasource db { provider = "postgresql" url = env("DATABASE_URL") }
enum Role {
  ADMIN
  MEMBER
}
model Player {
  id      Int        @id
  tags    String[]
  roles   Role[]
  scores  Int[]
  windows Interval[]
  files   Bytes[]
}
"#;

/// `ListFilter<T>` and `ListUpdate<T>` take the list's element type, and a
/// list whose elements the filters cannot compare takes neither.
#[test]
fn generated_js_list_filters_compile() {
    let Some(dependencies) = typescript_dependencies() else {
        return;
    };
    check_typescript_consumer(
        &dependencies,
        &validate(JS_LIST_SCHEMA),
        include_str!("fixtures/stream_runtime_e2e/js_list_filter_consumer.ts"),
        "generated TypeScript list filters",
    );
}

const JS_SCALAR_SCHEMA: &str = r#"
datasource db { provider = "postgresql" url = env("DATABASE_URL") }
model Host {
  id      Int        @id
  day     Date
  clock   Time?
  at      DateTimeTz
  address Inet
  network Cidr?
  uptime  Interval
  windows Interval[]
  seats   SmallInt
  ratio   Float4
  @@map("__TABLE__")
}
"#;

#[test]
fn generated_js_scalar_types_compile() {
    let Some(dependencies) = typescript_dependencies() else {
        return;
    };
    check_typescript_consumer(
        &dependencies,
        &validate(JS_SCALAR_SCHEMA),
        include_str!("fixtures/stream_runtime_e2e/js_scalar_consumer.ts"),
        "generated TypeScript date, time, interval and network types",
    );
}

/// A generated JavaScript client against PostgreSQL: dates and times stay
/// text, an instant becomes a `Date`, an interval an `Interval`, in rows,
/// projections, filters and updates.
#[test]
#[ignore = "requires PostgreSQL and Node; set NAUTILUS_TEST_POSTGRES_URL"]
fn generated_js_postgres_interval_and_network_types() {
    let database = env::var("NAUTILUS_TEST_POSTGRES_URL").expect("PostgreSQL test URL");
    if !commands_available(&["node"]) {
        return;
    }
    let table = format!(
        "js_scalar_client_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let dir = tempfile::tempdir_in(workspace_root()).unwrap();
    let root = dir.path();
    let schema_source = JS_SCALAR_SCHEMA.replace("__TABLE__", &table);
    let schema_path = root.join("schema.nautilus");
    fs::write(&schema_path, &schema_source).unwrap();
    fs::write(root.join(".env"), format!("DATABASE_URL={database}\n")).unwrap();
    fs::write(root.join("package.json"), JS_PACKAGE_JSON).unwrap();
    write_js_client(
        &validate(&schema_source),
        &root.join("jsclient"),
        &schema_path.to_string_lossy().replace('\\', "/"),
    );
    let runner = root.join("run_js_postgres_scalars.mjs");
    fs::write(
        &runner,
        include_str!("fixtures/stream_runtime_e2e/run_js_postgres_scalars.mjs")
            .replace("__TABLE__", &table),
    )
    .unwrap();
    let binary = ensure_nautilus_binary();
    let output = run_checked(
        Command::new("node")
            .arg(&runner)
            .current_dir(root)
            .env("PATH", prefixed_path(binary.parent().unwrap())),
        "JavaScript PostgreSQL interval and network types",
    );
    assert_eq!(
        parse_key_values(&output)
            .get("postgres_scalars")
            .map(String::as_str),
        Some("ok")
    );
}

#[test]
fn generated_js_xml_inputs_compile() {
    let Some(dependencies) = typescript_dependencies() else {
        return;
    };
    check_typescript_consumer(
        &dependencies,
        &validate(
            r#"
datasource db { provider = "postgresql" url = env("DATABASE_URL") }
model Order { id Int @id invoice Xml? region String }
"#,
        ),
        include_str!("fixtures/stream_runtime_e2e/js_xml_consumer.ts"),
        "generated TypeScript XML inputs",
    );
}

fn java_test_classpath() -> Option<OsString> {
    if let Some(explicit) = env::var_os("NAUTILUS_JAVA_TEST_CLASSPATH")
        && !explicit.is_empty()
    {
        return Some(explicit);
    }

    let base = workspace_root()
        .join("target")
        .join("test-jars")
        .join(format!("jackson-{JAVA_JACKSON_VERSION}"));
    let jars = [
        base.join(format!(
            "jackson-annotations-{JAVA_JACKSON_ANNOTATIONS_VERSION}.jar"
        )),
        base.join(format!("jackson-core-{JAVA_JACKSON_VERSION}.jar")),
        base.join(format!("jackson-databind-{JAVA_JACKSON_VERSION}.jar")),
        base.join(format!(
            "jackson-datatype-jsr310-{JAVA_JACKSON_VERSION}.jar"
        )),
    ];

    if jars.iter().all(|jar| jar.is_file()) {
        Some(env::join_paths(jars).expect("failed to build Java classpath"))
    } else {
        None
    }
}

fn generate_java_client_fixture(output_dir: &Path, schema_path: &str) {
    let ir = validate(JAVA_SCHEMA);
    let files =
        generate_java_client(&ir, schema_path, false).expect("failed to generate Java client");
    write_java_code(
        output_dir
            .to_str()
            .expect("java output path should be utf-8"),
        &files,
    )
    .expect("failed to write generated Java client");
}

fn write_java_runner(output_dir: &Path) {
    let runner_path = output_dir.join("src/main/java/com/acme/db/e2e/StreamManyE2e.java");
    fs::create_dir_all(
        runner_path
            .parent()
            .expect("java runner should have a parent directory"),
    )
    .expect("failed to create Java runner directory");
    let break_after = BREAK_AFTER.to_string();
    let tail_skip = TAIL_SKIP.to_string();
    fs::write(
        &runner_path,
        render_fixture(
            JAVA_RUNNER_TEMPLATE,
            &[
                ("__BREAK_AFTER__", break_after.as_str()),
                ("__TAIL_SKIP__", tail_skip.as_str()),
            ],
        ),
    )
    .expect("failed to write Java runner");
}

fn collect_java_sources(root: &Path) -> Vec<PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    let mut sources = Vec::new();

    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).expect("failed to read directory") {
            let entry = entry.expect("failed to read directory entry");
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().and_then(|ext| ext.to_str()) == Some("java") {
                sources.push(path);
            }
        }
    }

    sources.sort();
    sources
}

#[test]
fn generated_python_stream_many_early_break_cleans_up() {
    let Some(python) = python_executable() else {
        return;
    };
    if !commands_available(&["sqlite3"]) {
        return;
    }

    let fixture = create_fixture("python-stream-many-e2e");
    let package_root = fixture.root.join("pyclient");
    let schema_path = fixture.schema_path.to_string_lossy().replace('\\', "/");
    generate_python_client_fixture(&package_root, &schema_path);
    fs::write(fixture.root.join("pydantic.py"), PYDANTIC_STUB)
        .expect("failed to write local pydantic stub");

    let runner = fixture.root.join("run_python_stream_many.py");
    let break_after = BREAK_AFTER.to_string();
    let tail_skip = TAIL_SKIP.to_string();
    fs::write(
        &runner,
        render_fixture(
            PYTHON_RUNNER_TEMPLATE,
            &[
                ("__BREAK_AFTER__", break_after.as_str()),
                ("__TAIL_SKIP__", tail_skip.as_str()),
            ],
        ),
    )
    .expect("failed to write Python runner");

    let stdout = run_checked(
        Command::new(python)
            .arg(&runner)
            .env("PYTHONPATH", &fixture.root)
            .env("PATH", &fixture.path_env),
        "python stream_many e2e",
    );
    let values = parse_key_values(&stdout);

    assert_common_output(&values);
    assert_eq!(values.get("partial_data").map(String::as_str), Some("0"));
    assert_eq!(values.get("stream_queues").map(String::as_str), Some("0"));
}

/// Generate the async Python client of `schema` into `./pyclient` and run
/// `runner` beside it against a SQLite database named `database`, which the
/// runner creates, or a PostgreSQL URL. `None` when Python is missing.
fn run_generated_python(
    schema: &str,
    database: &str,
    runner: (&str, &str),
    context: &str,
) -> Option<BTreeMap<String, String>> {
    let python = env::var("NAUTILUS_PYTHON")
        .ok()
        .or_else(|| python_executable().map(str::to_string))?;
    let postgres = database.starts_with("postgresql://") || database.starts_with("postgres://");
    let mut runs = run_generated_python_with(
        &python,
        schema,
        database,
        runner,
        context,
        !postgres,
        &[&[]],
    );
    Some(runs.remove(0))
}

/// A Python interpreter that has Pydantic itself, for the tests that check
/// what Pydantic does with the models. `None` when there is none, which
/// fails under `NAUTILUS_REQUIRE_E2E`.
fn python_with_pydantic() -> Option<String> {
    let python = env::var("NAUTILUS_PYTHON")
        .ok()
        .or_else(|| python_executable().map(str::to_string));
    let python = python.filter(|python| python_imports(python, "pydantic"));
    assert!(
        python.is_some() || env::var_os("NAUTILUS_REQUIRE_E2E").is_none(),
        "Python with pydantic is required"
    );
    python
}

fn python_imports(python: &str, module: &str) -> bool {
    Command::new(python)
        .args(["-c", &format!("import {module}")])
        .output()
        .is_ok_and(|output| output.status.success())
}

/// [`run_generated_python`] with a given interpreter, with or without the
/// Pydantic stub, running `runner` once per entry of `runs` with that entry
/// as its arguments.
fn run_generated_python_with(
    python: &str,
    schema: &str,
    database: &str,
    runner: (&str, &str),
    context: &str,
    pydantic_stub: bool,
    runs: &[&[&str]],
) -> Vec<BTreeMap<String, String>> {
    let dir = tempfile::tempdir_in(workspace_root()).unwrap();
    let root = dir.path();
    let schema_path = root.join("schema.nautilus");
    let postgres = database.starts_with("postgresql://") || database.starts_with("postgres://");
    let database_url = if postgres {
        database.to_string()
    } else {
        format!(
            "sqlite:///{}",
            root.join(database).to_string_lossy().replace('\\', "/")
        )
    };
    fs::write(
        &schema_path,
        schema.replace(
            "./pyclient",
            &root.join("pyclient").to_string_lossy().replace('\\', "/"),
        ),
    )
    .unwrap();
    fs::write(root.join(".env"), format!("DATABASE_URL={database_url}\n")).unwrap();
    generate_command(
        &schema_path,
        GenerateOptions {
            install: InstallMode::Never,
            ..Default::default()
        },
    )
    .unwrap();
    if pydantic_stub {
        fs::write(root.join("pydantic.py"), PYDANTIC_STUB).unwrap();
    }
    if postgres {
        fs::write(
            root.join("postgres_extensions.py"),
            include_str!("fixtures/stream_runtime_e2e/postgres_extensions.py"),
        )
        .unwrap();
    }
    let (runner_name, runner_source) = runner;
    let runner_path = root.join(runner_name);
    fs::write(&runner_path, runner_source).unwrap();
    let binary = ensure_nautilus_binary();
    runs.iter()
        .map(|args| {
            let output = run_checked(
                Command::new(python)
                    .arg(&runner_path)
                    .args(*args)
                    .env("PYTHONPATH", root)
                    .env("PATH", prefixed_path(binary.parent().unwrap())),
                context,
            );
            parse_key_values(&output)
        })
        .collect()
}

#[test]
#[ignore = "requires PostgreSQL and Pydantic; set NAUTILUS_TEST_POSTGRES_URL"]
fn generated_python_postgres_xml_round_trip() {
    let database = env::var("NAUTILUS_TEST_POSTGRES_URL").expect("PostgreSQL test URL");
    let table = format!(
        "xml_client_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let source = format!(
        r#"
datasource db {{ provider = "postgresql" url = env("DATABASE_URL") }}
generator client {{ provider = "nautilus-client-py" interface = "async" output = "./pyclient" }}
model Order {{
  id Int @id
  invoice Xml? @map("invoice_xml")
  regionName String @map("region_code")
  @@map("{table}")
}}
"#
    );
    let runner =
        include_str!("fixtures/stream_runtime_e2e/run_python_xml.py").replace("__TABLE__", &table);
    let values = run_generated_python(
        &source,
        &database,
        ("run_python_xml.py", &runner),
        "Python PostgreSQL XML",
    )
    .expect("Python prerequisites");
    assert_eq!(values.get("xml").map(String::as_str), Some("ok"));
}

#[test]
#[ignore = "requires PostgreSQL and Pydantic; set NAUTILUS_TEST_POSTGRES_URL"]
fn generated_python_postgres_result_aliases() {
    let database = env::var("NAUTILUS_TEST_POSTGRES_URL").expect("PostgreSQL test URL");
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos()
        .to_string();
    for table in [
        format!("orders_{nonce:a<42}"),
        format!("ordini_{}_{nonce}", "è".repeat(16)),
    ] {
        let source = format!(
            r#"
datasource db {{ provider = "postgresql" url = env("DATABASE_URL") extensions = [citext] }}
generator client {{ provider = "nautilus-client-py" interface = "async" output = "./pyclient" }}
model Order {{
  id Int @id @map("order_identifier")
  contactNames Citext[] @map("contact_names")
  contactNamex Citext[] @map("contact_namex")
  contactNotes String? @map("contact_notes")
  @@map("{table}")
}}
"#
        );
        let runner = include_str!("fixtures/stream_runtime_e2e/run_python_result_aliases.py")
            .replace("__TABLE__", &table);
        let values = run_generated_python(
            &source,
            &database,
            ("run_python_result_aliases.py", &runner),
            "Python PostgreSQL result aliases",
        )
        .expect("Python prerequisites");
        assert_eq!(values.get("result_aliases").map(String::as_str), Some("ok"));
    }
}

#[test]
#[ignore = "requires PostgreSQL and Pydantic; set NAUTILUS_TEST_POSTGRES_URL"]
fn generated_python_postgres_ltree_round_trip() {
    let database = env::var("NAUTILUS_TEST_POSTGRES_URL").expect("PostgreSQL test URL");
    let table = format!(
        "ltree_client_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let source = format!(
        r#"
datasource db {{ provider = "postgresql" url = env("DATABASE_URL") extensions = [ltree, citext] }}
generator client {{ provider = "nautilus-client-py" interface = "async" output = "./pyclient" }}
model Order {{
  id Int @id
  routePath Ltree? @map("route_path")
  routePaths Ltree[] @map("route_paths")
  contactNames Citext[] @map("contact_names")
  @@map("{table}")
}}
"#
    );
    let runner = include_str!("fixtures/stream_runtime_e2e/run_python_ltree.py")
        .replace("__TABLE__", &table);
    let values = run_generated_python(
        &source,
        &database,
        ("run_python_ltree.py", &runner),
        "Python PostgreSQL ltree",
    )
    .expect("Python prerequisites");
    assert_eq!(values.get("ltree").map(String::as_str), Some("ok"));
}

#[test]
#[ignore = "requires PostgreSQL and Pydantic; set NAUTILUS_TEST_POSTGRES_URL"]
fn generated_python_postgres_extension_null_filters() {
    let database = env::var("NAUTILUS_TEST_POSTGRES_URL").expect("PostgreSQL test URL");
    let table = format!(
        "extension_null_client_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let source = format!(
        r#"
datasource db {{ provider = "postgresql" url = env("DATABASE_URL") extensions = [citext, ltree, hstore] }}
generator client {{ provider = "nautilus-client-py" interface = "async" output = "./pyclient" }}
model Order {{
  id Int @id
  emailAddress Citext? @map("email_value")
  routePath Ltree? @map("route_value")
  attributeMap Hstore? @map("attribute_value")
  @@map("{table}")
}}
"#
    );
    let runner = include_str!("fixtures/stream_runtime_e2e/run_python_extension_null_filters.py")
        .replace("__TABLE__", &table);
    let values = run_generated_python(
        &source,
        &database,
        ("run_python_extension_null_filters.py", &runner),
        "Python PostgreSQL extension null filters",
    )
    .expect("Python prerequisites");
    assert_eq!(
        values.get("extension_null_filters").map(String::as_str),
        Some("ok")
    );
}

#[test]
fn generated_python_bytes_round_trip() {
    let Some(values) = run_generated_python(
        r#"
datasource db { provider = "sqlite" url = env("DATABASE_URL") }
generator client { provider = "nautilus-client-py" interface = "async" output = "./pyclient" }
model Blob {
  id Int @id
  binaryData Bytes @map("binary_data")
  optionalData Bytes? @map("optional_data")
  @@map("blobs")
}
"#,
        "bytes.sqlite",
        (
            "run_python_bytes.py",
            include_str!("fixtures/stream_runtime_e2e/run_python_bytes.py"),
        ),
        "Python Bytes round trip",
    ) else {
        return;
    };
    assert_eq!(
        values.get("bytes_round_trip").map(String::as_str),
        Some("ok")
    );
}

/// The keys of a Python composite type are the field names of the schema,
/// which the engine reads and writes: a camelCase field is written, stored
/// and read back under its name.
#[test]
fn generated_python_composite_fields_keep_their_schema_names() {
    let Some(values) = run_generated_python(
        r#"
datasource db { provider = "sqlite" url = env("DATABASE_URL") }
generator client { provider = "nautilus-client-py" interface = "async" output = "./pyclient" }
type Delivery {
  etaMinutes      Int     @map("eta_minutes")
  weekendDelivery Boolean
  carrier         String
}
model Shipment {
  id       Int      @id
  delivery Delivery @store(json)
  @@map("shipments")
}
"#,
        "composite.sqlite",
        (
            "run_python_composite_names.py",
            include_str!("fixtures/stream_runtime_e2e/run_python_composite_names.py"),
        ),
        "Python composite field names",
    ) else {
        return;
    };
    assert_eq!(
        values.get("composite_names").map(String::as_str),
        Some("ok")
    );
}

#[test]
fn generated_python_composite_annotations_resolve() {
    let Some(python) = python_with_pydantic() else {
        return;
    };
    let runs = run_generated_python_with(
        &python,
        r#"
datasource db { provider = "sqlite" url = env("DATABASE_URL") }
generator client { provider = "nautilus-client-py" interface = "async" output = "./pyclient" }
enum Role { Admin Member }
type Details {
  confirmedAt DateTime
  price Decimal(10, 2)
  roles Role[]
}
model Shipment {
  id Int @id
  details Details @store(json)
}
"#,
        "composite.sqlite",
        (
            "check_composite_annotations.py",
            r#"
import asyncio
from datetime import datetime
from decimal import Decimal
from pathlib import Path
from typing import List, get_type_hints

from pyclient import Nautilus
from pyclient.enums import Role
from pyclient.models import Shipment
from pyclient.types import Details

assert get_type_hints(Details) == {
    "confirmedAt": datetime, "price": Decimal, "roles": List[Role],
}
shipment = Shipment.model_validate({
    "id": 1, "details": {"confirmedAt": "2026-01-01T01:02:03", "price": "12.50", "roles": ["Admin"]},
})
assert shipment.details["confirmedAt"] == datetime(2026, 1, 1, 1, 2, 3)
assert shipment.details["price"] == Decimal("12.50")
assert shipment.details["roles"] == [Role.Admin]

async def main():
    Path(__file__).with_name("composite.sqlite").touch()
    db = Nautilus()
    await db.connect()
    try:
        assert await db.query_raw("SELECT 1 AS ready") == [{"ready": 1}]
    finally:
        await db.disconnect()
    print("composite_annotations=ok")

asyncio.run(main())
"#,
        ),
        "Python composite annotations with Pydantic",
        false,
        &[&[]],
    );
    assert_eq!(
        runs[0].get("composite_annotations").map(String::as_str),
        Some("ok")
    );
}

/// A Python create leaves out the fields whose `cuid()`, `nanoid()` and
/// `ulid()` defaults the engine generates, in `create`, `create_many` and a
/// nested create alike, and reads the generated values back as `str`.
#[test]
fn generated_python_creates_rows_with_generated_ids() {
    let Some(values) = run_generated_python(
        r#"
datasource db { provider = "sqlite" url = env("DATABASE_URL") }
generator client { provider = "nautilus-client-py" interface = "async" output = "./pyclient" }
model Ticket {
  id    String  @id @default(cuid())
  code  String  @default(nanoid(8))
  stamp String? @default(ulid())
  label String  @default(dbgenerated("'draft'"))
  name  String
  notes Note[]
  @@map("tickets")
}
model Note {
  id       String @id @default(nanoid())
  ticketId String @map("ticket_id")
  ticket   Ticket @relation(fields: [ticketId], references: [id])
  body     String
  @@map("notes")
}
"#,
        "generated_ids.sqlite",
        (
            "run_python_generated_ids.py",
            include_str!("fixtures/stream_runtime_e2e/run_python_generated_ids.py"),
        ),
        "Python generated ids",
    ) else {
        return;
    };
    assert_eq!(values.get("generated_ids").map(String::as_str), Some("ok"));
}

/// `group_by` and `aggregate` take Python or schema field names. Grouped
/// fields come back under the Python names the result types declare; a field
/// inside `_count`, `_min`, … under the spelling the request used, or its
/// Python name when `True` asked for every field. Grouped values and
/// `_min`/`_max` are decoded as the field's type.
#[test]
fn generated_python_group_by_uses_python_names() {
    let Some(values) = run_generated_python(
        r#"
datasource db { provider = "sqlite" url = env("DATABASE_URL") }
generator client { provider = "nautilus-client-py" interface = "async" output = "./pyclient" }
enum Status {
  PENDING
  SHIPPED
}
model Order {
  id          Int      @id
  customerId  Int      @map("customer_id")
  orderStatus Status   @map("order_status")
  createdAt   DateTime
  @@map("orders")
}
"#,
        "group_by.sqlite",
        (
            "run_python_group_by.py",
            include_str!("fixtures/stream_runtime_e2e/run_python_group_by.py"),
        ),
        "Python group_by names",
    ) else {
        return;
    };
    assert_eq!(values.get("group_by_names").map(String::as_str), Some("ok"));
}

/// The engine sends `Decimal`, `Uuid` and `DateTime` values as text. Full
/// reads, `select` projections, grouped values and `_min`/`_max` all hold the
/// `Decimal`, `UUID` and `datetime` the generated types declare, array
/// elements included.
#[test]
fn generated_python_decodes_values_as_declared_types() {
    let Some(values) = run_generated_python(
        r#"
datasource db { provider = "sqlite" url = env("DATABASE_URL") }
generator client { provider = "nautilus-client-py" interface = "async" output = "./pyclient" }
model Product {
  id           Int               @id
  sku          Uuid
  unitPrice    Decimal(10, 2)    @map("unit_price")
  discount     Decimal(10, 2)?
  supplierId   Uuid?             @map("supplier_id")
  priceHistory Decimal(10, 2)[]  @store(json) @map("price_history")
  relatedSkus  Uuid[]            @store(json) @map("related_skus")
  restockedAt  DateTime[]        @store(json) @map("restocked_at")
  @@map("products")
}
"#,
        "value_types.sqlite",
        (
            "run_python_value_types.py",
            include_str!("fixtures/stream_runtime_e2e/run_python_value_types.py"),
        ),
        "Python value types",
    ) else {
        return;
    };
    assert_eq!(values.get("value_types").map(String::as_str), Some("ok"));
}

/// `Date`, `Time` and `DateTimeTz` fields hold `date`, `time` and aware
/// `datetime` values in full reads, projections and aggregates; a `Float4`
/// keeps the digits it was written with and matches them in a filter.
#[test]
fn generated_python_decodes_temporal_and_narrow_numeric_types() {
    let Some(values) = run_generated_python(
        r#"
datasource db { provider = "sqlite" url = env("DATABASE_URL") }
generator client { provider = "nautilus-client-py" interface = "async" output = "./pyclient" }
model Shift {
  id       Int        @id
  day      Date
  starts   Time
  startsAt DateTimeTz @map("starts_at")
  seats    SmallInt
  ratio    Float4
  holidays Date[]     @store(json)
  @@map("shifts")
}
"#,
        "temporal_types.sqlite",
        (
            "run_python_temporal_types.py",
            include_str!("fixtures/stream_runtime_e2e/run_python_temporal_types.py"),
        ),
        "Python temporal types",
    ) else {
        return;
    };
    assert_eq!(values.get("temporal_types").map(String::as_str), Some("ok"));
}

/// With Pydantic itself: `Interval`, `Inet` and `Cidr` fields become
/// `Interval` and `ipaddress` values, the same models validation would build
/// from them, inputs take `timedelta` and `ipaddress` objects, and a field
/// named `date` keeps its `date` type.
#[test]
#[ignore = "requires PostgreSQL and Pydantic; set NAUTILUS_TEST_POSTGRES_URL"]
fn generated_python_postgres_interval_and_network_types() {
    let database = env::var("NAUTILUS_TEST_POSTGRES_URL").expect("PostgreSQL test URL");
    let table = format!(
        "scalar_client_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let source = format!(
        r#"
datasource db {{ provider = "postgresql" url = env("DATABASE_URL") }}
generator client {{ provider = "nautilus-client-py" interface = "async" output = "./pyclient" }}
model Host {{
  id      Int        @id
  date    Date
  time    Time?
  at      DateTimeTz
  address Inet
  network Cidr?
  uptime  Interval
  windows Interval[]
  seats   SmallInt
  ratio   Float4
  @@map("{table}")
}}
"#
    );
    let runner = include_str!("fixtures/stream_runtime_e2e/run_python_postgres_scalars.py")
        .replace("__TABLE__", &table);
    let values = run_generated_python(
        &source,
        &database,
        ("run_python_postgres_scalars.py", &runner),
        "Python PostgreSQL interval and network types",
    )
    .expect("Python prerequisites");
    assert_eq!(
        values.get("postgres_scalars").map(String::as_str),
        Some("ok")
    );
}

/// The elements of an enum array field become members of the enum in the
/// rows a write returns, full reads and `select` projections, empty arrays
/// included.
#[test]
fn generated_python_decodes_enum_array_elements() {
    let Some(values) = run_generated_python(
        r#"
datasource db { provider = "sqlite" url = env("DATABASE_URL") }
generator client { provider = "nautilus-client-py" interface = "async" output = "./pyclient" }
enum OrderStatus {
  PENDING
  SHIPPED
  DELIVERED
}
model Order {
  id      Int           @id
  status  OrderStatus
  history OrderStatus[] @store(json)
  @@map("orders")
}
"#,
        "enum_arrays.sqlite",
        (
            "run_python_enum_arrays.py",
            include_str!("fixtures/stream_runtime_e2e/run_python_enum_arrays.py"),
        ),
        "Python enum arrays",
    ) else {
        return;
    };
    assert_eq!(values.get("enum_arrays").map(String::as_str), Some("ok"));
}

#[test]
fn generated_python_rejects_list_operators_without_losing_readable_rows() {
    let Some(values) = run_generated_python(
        r#"
datasource db { provider = "sqlite" url = env("DATABASE_URL") }
generator client { provider = "nautilus-client-py" interface = "async" output = "./pyclient" }
model Order {
  id Int @id
  weights Float[] @store(json)
  notes String[] @store(json)
  metadata Json
  @@map("orders")
}
"#,
        "list_inputs.sqlite",
        (
            "run_python_list_inputs.py",
            include_str!("fixtures/stream_runtime_e2e/run_python_list_inputs.py"),
        ),
        "Python list inputs",
    ) else {
        return;
    };
    assert_eq!(values.get("list_inputs").map(String::as_str), Some("ok"));
}

/// A response line longer than the reader's 16 MB buffer arrives whole, and
/// the client keeps answering after it.
#[test]
fn generated_python_reads_responses_past_the_buffer_limit() {
    let Some(values) = run_generated_python(
        r#"
datasource db { provider = "sqlite" url = env("DATABASE_URL") }
generator client { provider = "nautilus-client-py" interface = "async" output = "./pyclient" }
model Note {
  id   Int    @id
  body String
  @@map("notes")
}
"#,
        "large_response.sqlite",
        (
            "run_python_large_response.py",
            include_str!("fixtures/stream_runtime_e2e/run_python_large_response.py"),
        ),
        "Python large response",
    ) else {
        return;
    };
    assert_eq!(values.get("large_response").map(String::as_str), Some("ok"));
}

#[test]
fn generated_js_stream_many_early_break_cleans_up() {
    if !commands_available(&["node", "sqlite3"]) {
        return;
    }

    let fixture = create_fixture("js-stream-many-e2e");
    let package_root = fixture.root.join("jsclient");
    let schema_path = fixture.schema_path.to_string_lossy().replace('\\', "/");
    generate_js_client_fixture(&package_root, &schema_path);

    fs::write(fixture.root.join("package.json"), JS_PACKAGE_JSON)
        .expect("failed to write package.json for JS fixture");

    let runner = fixture.root.join("run_js_stream_many.mjs");
    let break_after = BREAK_AFTER.to_string();
    let tail_skip = TAIL_SKIP.to_string();
    fs::write(
        &runner,
        render_fixture(
            JS_RUNNER_TEMPLATE,
            &[
                ("__BREAK_AFTER__", break_after.as_str()),
                ("__TAIL_SKIP__", tail_skip.as_str()),
            ],
        ),
    )
    .expect("failed to write JS runner");

    let stdout = run_checked(
        Command::new("node")
            .arg(&runner)
            .env("PATH", &fixture.path_env),
        "js streamMany e2e",
    );
    let values = parse_key_values(&stdout);

    assert_common_output(&values);
    assert_eq!(values.get("partialData").map(String::as_str), Some("0"));
    assert_eq!(values.get("streams").map(String::as_str), Some("0"));
}

#[test]
fn generated_python_cud_events_can_stop_propagation() {
    let Some(python) = python_executable() else {
        return;
    };
    if !commands_available(&["sqlite3"]) {
        return;
    }

    let fixture = create_fixture("python-cud-events-e2e");
    let package_root = fixture.root.join("pyclient");
    let schema_path = fixture.schema_path.to_string_lossy().replace('\\', "/");
    generate_python_client_fixture(&package_root, &schema_path);
    fs::write(fixture.root.join("pydantic.py"), PYDANTIC_STUB)
        .expect("failed to write local pydantic stub");

    let runner = fixture.root.join("run_python_cud_events.py");
    fs::write(
        &runner,
        r#"
import asyncio

from pyclient import EventPhase, Nautilus, StopPropagation
from pyclient.models import User, UserCreateEventContext, UserUpdateEventContext

events = []


@User.onCreate
async def before_create(ctx: UserCreateEventContext):
    events.append(f"before:{ctx.operation}:{ctx.model_name}:{ctx.args['data']['name']}")
    ctx.state["marker"] = "shared"


@User.onCreate(EventPhase.AFTER)
async def after_create(ctx: UserCreateEventContext):
    events.append(f"after:{ctx.state['marker']}:{ctx.result.name}")


@User.onUpdate(priority=1)
async def skipped_update(ctx: UserUpdateEventContext):
    events.append("late")


@User.onUpdate(priority=2)
async def stop_update(ctx: UserUpdateEventContext):
    events.append(f"stop:{ctx.payload['returnData']}")
    raise StopPropagation(result=77)


async def main():
    db = Nautilus()
    await db.connect()
    try:
        created = await db.user.create({"name": "Created"})
        stopped = await db.user.update(
            where={"id": created.id},
            data={"name": "Blocked"},
            return_data=False,
        )
        reloaded = await db.user.find_unique(where={"id": created.id})

        print(f"created={created.name}")
        print(f"stopped={stopped}")
        print(f"reloaded={reloaded.name}")
        print("events=" + "|".join(events))
    finally:
        await db.disconnect()


asyncio.run(main())
"#,
    )
    .expect("failed to write Python CUD events runner");

    let stdout = run_checked(
        Command::new(python)
            .arg(&runner)
            .env("PYTHONPATH", &fixture.root)
            .env("PATH", &fixture.path_env),
        "python CUD events e2e",
    );
    let values = parse_key_values(&stdout);

    assert_eq!(values.get("created").map(String::as_str), Some("Created"));
    assert_eq!(values.get("stopped").map(String::as_str), Some("77"));
    assert_eq!(values.get("reloaded").map(String::as_str), Some("Created"));
    assert_eq!(
        values.get("events").map(String::as_str),
        Some("before:create:User:Created|after:shared:Created|stop:False")
    );
}

#[test]
fn generated_js_cud_events_can_stop_propagation() {
    if !commands_available(&["node", "sqlite3"]) {
        return;
    }

    let fixture = create_fixture("js-cud-events-e2e");
    let package_root = fixture.root.join("jsclient");
    let schema_path = fixture.schema_path.to_string_lossy().replace('\\', "/");
    generate_js_client_fixture(&package_root, &schema_path);
    fs::write(fixture.root.join("package.json"), JS_PACKAGE_JSON)
        .expect("failed to write package.json for JS fixture");

    let runner = fixture.root.join("run_js_cud_events.mjs");
    fs::write(
        &runner,
        r#"
import { EventPhase, Nautilus, StopPropagation, User } from './jsclient/index.js';

const events = [];

User.onCreate((ctx) => {
  events.push(`before:${ctx.operation}:${ctx.modelName}:${ctx.model_name}:${ctx.args.data.name}`);
  ctx.state.marker = 'shared';
});

User.onCreate(EventPhase.After)((ctx) => {
  events.push(`after:${ctx.state.marker}:${ctx.result.name}`);
});

User.onUpdate({ priority: 1 })((ctx) => {
  events.push('late');
});

User.onUpdate({ priority: 2 })((ctx) => {
  events.push(`stop:${ctx.payload.returnData}`);
  throw new StopPropagation({ result: 77 });
});

const db = new Nautilus();
await db.connect();
try {
  const created = await db.user.create({ data: { name: 'Created' } });
  const stopped = await db.user.update({
    where: { id: created.id },
    data: { name: 'Blocked' },
    returnData: false,
  });
  const reloaded = await db.user.findUnique({ where: { id: created.id } });

  console.log(`created=${created.name}`);
  console.log(`stopped=${stopped}`);
  console.log(`reloaded=${reloaded.name}`);
  console.log(`events=${events.join('|')}`);
} finally {
  await db.disconnect();
}
"#,
    )
    .expect("failed to write JS CUD events runner");

    let stdout = run_checked(
        Command::new("node")
            .arg(&runner)
            .env("PATH", &fixture.path_env),
        "js CUD events e2e",
    );
    let values = parse_key_values(&stdout);

    assert_eq!(values.get("created").map(String::as_str), Some("Created"));
    assert_eq!(values.get("stopped").map(String::as_str), Some("77"));
    assert_eq!(values.get("reloaded").map(String::as_str), Some("Created"));
    assert_eq!(
        values.get("events").map(String::as_str),
        Some("before:create:User:User:Created|after:shared:Created|stop:false")
    );
}

#[test]
fn generated_java_cud_events_can_stop_propagation() {
    if !commands_available(&["javac", "java", "sqlite3"]) {
        return;
    }

    let Some(classpath) = java_test_classpath() else {
        skip_missing_prerequisite(&format!(
            "set NAUTILUS_JAVA_TEST_CLASSPATH or cache Jackson jars under target/test-jars/jackson-{JAVA_JACKSON_VERSION}"
        ));
        return;
    };

    let fixture = create_fixture("java-cud-events-e2e");
    let output_dir = fixture.root.join("javaclient");
    let schema_path = fixture.schema_path.to_string_lossy().replace('\\', "/");
    generate_java_client_fixture(&output_dir, &schema_path);

    let runner_path = output_dir.join("src/main/java/com/acme/db/e2e/JavaCudEventsE2e.java");
    fs::create_dir_all(
        runner_path
            .parent()
            .expect("java CUD runner should have a parent directory"),
    )
    .expect("failed to create Java CUD runner directory");
    fs::write(
        &runner_path,
        r#"
package com.acme.db.e2e;

import com.acme.db.client.Nautilus;
import com.acme.db.client.NautilusOptions;
import com.acme.db.events.CrudEventContext;
import com.acme.db.events.EventPhase;
import com.acme.db.events.OnCreate;
import com.acme.db.events.OnUpdate;
import com.acme.db.events.StopPropagation;
import com.acme.db.model.User;
import java.util.ArrayList;
import java.util.List;

public final class JavaCudEventsE2e {
    private static final List<String> EVENTS = new ArrayList<>();

    public JavaCudEventsE2e() {
    }

    @OnCreate(User.class)
    public static void beforeCreate(CrudEventContext ctx) {
        EVENTS.add("before:" + ctx.operation() + ":" + ctx.modelName() + ":" + ctx.payload().get("data").get("name").asText());
        ctx.state().put("marker", "shared");
    }

    @OnCreate(value = User.class, phase = EventPhase.AFTER)
    public void afterCreate(CrudEventContext ctx) {
        User user = (User) ctx.result();
        EVENTS.add("after:" + ctx.state().get("marker") + ":" + user.name());
    }

    @OnUpdate(value = User.class, priority = 1)
    public static void skippedUpdate(CrudEventContext ctx) {
        EVENTS.add("late");
    }

    @OnUpdate(value = User.class, priority = 2)
    public static void stopUpdate(CrudEventContext ctx) {
        String tx = ctx.transactionId();
        EVENTS.add("stop:" + (tx == null || tx.isBlank() ? "no-tx" : "tx"));
        throw new StopPropagation(List.of());
    }

    public static void main(String[] args) {
        NautilusOptions options = new NautilusOptions()
            .maxConnections(1)
            .eventPackages("com.acme.db.e2e");
        String enginePath = System.getenv("NAUTILUS_BIN");
        if (enginePath != null && !enginePath.isBlank()) {
            options.enginePath(enginePath);
        }

        try (Nautilus db = new Nautilus(options)) {
            User created = db.user().create(input -> input.name("Created"));
            List<User> stopped = db.user().update(update -> update
                .where(where -> where.id(created.id()))
                .data(data -> data.name("Blocked"))
            );
            User reloaded = db.user().findUnique(find -> find.where(where -> where.id(created.id())));

            db.transaction(tx -> {
                User txCreated = tx.user().create(input -> input.name("Tx Created"));
                tx.user().update(update -> update
                    .where(where -> where.id(txCreated.id()))
                    .data(data -> data.name("Tx Blocked"))
                );
                return null;
            });

            System.out.println("created=" + created.name());
            System.out.println("stopped=" + stopped.size());
            System.out.println("reloaded=" + reloaded.name());
            System.out.println("events=" + String.join("|", EVENTS));
        }
    }
}
"#,
    )
    .expect("failed to write Java CUD events runner");

    let classes_dir = fixture.root.join("javaclient-classes");
    fs::create_dir_all(&classes_dir).expect("failed to create javac output directory");

    let sources = collect_java_sources(&output_dir.join("src/main/java"));
    assert!(!sources.is_empty(), "expected generated Java sources");

    let mut javac = Command::new("javac");
    javac
        .arg("--release")
        .arg("21")
        .arg("-cp")
        .arg(&classpath)
        .arg("-d")
        .arg(&classes_dir);
    for source in &sources {
        javac.arg(source);
    }
    run_checked(&mut javac, "javac CUD events e2e");

    let runtime_classpath =
        env::join_paths(std::iter::once(classes_dir.clone()).chain(env::split_paths(&classpath)))
            .expect("failed to build Java runtime classpath");

    let stdout = run_checked(
        Command::new("java")
            .arg("-cp")
            .arg(runtime_classpath)
            .arg("com.acme.db.e2e.JavaCudEventsE2e")
            .env("NAUTILUS_BIN", &fixture.bin_path),
        "java CUD events e2e",
    );
    let values = parse_key_values(&stdout);

    assert_eq!(values.get("created").map(String::as_str), Some("Created"));
    assert_eq!(values.get("stopped").map(String::as_str), Some("0"));
    assert_eq!(values.get("reloaded").map(String::as_str), Some("Created"));
    assert_eq!(
        values.get("events").map(String::as_str),
        Some(
            "before:create:User:Created|after:shared:Created|stop:no-tx|before:create:User:Tx Created|after:shared:Tx Created|stop:tx"
        )
    );
}

/// Java uses generated sources plus Jackson jars on the compile/runtime classpath.
/// Missing prerequisites are reported as skips locally and failures in CI.
/// A generated Java client against PostgreSQL: `LocalDate`, `LocalTime`,
/// `OffsetDateTime`, `Short`, `Float` and `JsonSupport.Interval` values
/// round-trip through writes, reads and filters.
#[test]
#[ignore = "requires PostgreSQL and a JDK; set NAUTILUS_TEST_POSTGRES_URL"]
fn generated_java_postgres_interval_and_network_types() {
    let database = env::var("NAUTILUS_TEST_POSTGRES_URL").expect("PostgreSQL test URL");
    if !commands_available(&["javac", "java"]) {
        return;
    }
    let Some(classpath) = java_test_classpath() else {
        skip_missing_prerequisite(&format!(
            "set NAUTILUS_JAVA_TEST_CLASSPATH or cache Jackson jars under target/test-jars/jackson-{JAVA_JACKSON_VERSION}"
        ));
        return;
    };
    let table = format!(
        "java_scalar_client_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let dir = tempfile::tempdir_in(workspace_root()).unwrap();
    let root = dir.path();
    let schema_source = format!(
        r#"
datasource db {{ provider = "postgresql" url = env("DATABASE_URL") }}
generator client {{
  provider    = "nautilus-client-java"
  output      = "./javaclient"
  package     = "com.acme.db"
  group_id    = "com.acme"
  artifact_id = "db-client"
  interface   = "sync"
}}
model Host {{
  id      Int        @id
  day     Date
  clock   Time?
  at      DateTimeTz
  address Inet
  network Cidr?
  uptime  Interval
  windows Interval[]
  seats   SmallInt
  ratio   Float4
  @@map("{table}")
}}
"#
    );
    let schema_path = root.join("schema.nautilus");
    fs::write(&schema_path, &schema_source).unwrap();
    fs::write(root.join(".env"), format!("DATABASE_URL={database}\n")).unwrap();
    let output_dir = root.join("javaclient");
    let files = generate_java_client(
        &validate(&schema_source),
        &schema_path.to_string_lossy().replace('\\', "/"),
        false,
    )
    .expect("failed to generate Java client");
    write_java_code(output_dir.to_str().unwrap(), &files)
        .expect("failed to write generated Java client");
    let runner_path = output_dir.join("src/main/java/com/acme/db/e2e/ScalarTypesE2e.java");
    fs::create_dir_all(runner_path.parent().unwrap()).unwrap();
    fs::write(
        &runner_path,
        include_str!("fixtures/stream_runtime_e2e/ScalarTypesE2e.java.tpl")
            .replace("__TABLE__", &table),
    )
    .unwrap();

    let classes_dir = root.join("javaclient-classes");
    fs::create_dir_all(&classes_dir).unwrap();
    let mut javac = Command::new("javac");
    javac
        .args(["--release", "21", "-cp"])
        .arg(&classpath)
        .arg("-d")
        .arg(&classes_dir);
    for source in collect_java_sources(&output_dir.join("src/main/java")) {
        javac.arg(source);
    }
    run_checked(&mut javac, "javac scalar types e2e");

    let runtime_classpath =
        env::join_paths(std::iter::once(classes_dir.clone()).chain(env::split_paths(&classpath)))
            .unwrap();
    let binary = ensure_nautilus_binary();
    let stdout = run_checked(
        Command::new("java")
            .arg("-cp")
            .arg(runtime_classpath)
            .arg("com.acme.db.e2e.ScalarTypesE2e")
            .current_dir(root)
            .env("NAUTILUS_BIN", &binary),
        "java scalar types e2e",
    );
    assert_eq!(
        parse_key_values(&stdout)
            .get("postgres_scalars")
            .map(String::as_str),
        Some("ok")
    );
}

/// The model of the rows PostgreSQL writes with values JSON has no number
/// for: NaN and infinite floats and decimals, infinite timestamps and dates,
/// and years past 9999 or before 1.
const SPECIAL_VALUES_MODEL: &str = r#"
model Reading {
  id     Int         @id
  ratio  Float?
  ratios Float[]
  weight Float4?
  amount Decimal(20, 2)?
  at     DateTime?
  seen   DateTimeTz?
  day    Date?
  @@map("__TABLE__")
}
"#;

fn special_values_table(client: &str) -> String {
    format!(
        "{client}_special_values_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}

/// A generated Python client reads PostgreSQL's NaN and infinite floats and
/// decimals as such, apart from NULL, and names the field of a date Python
/// has no value for.
#[test]
#[ignore = "requires PostgreSQL and Pydantic; set NAUTILUS_TEST_POSTGRES_URL"]
fn generated_python_postgres_special_values() {
    let database = env::var("NAUTILUS_TEST_POSTGRES_URL").expect("PostgreSQL test URL");
    let table = special_values_table("python");
    let source = format!(
        "datasource db {{ provider = \"postgresql\" url = env(\"DATABASE_URL\") }}\n\
         generator client {{ provider = \"nautilus-client-py\" interface = \"async\" output = \"./pyclient\" }}\n{}",
        SPECIAL_VALUES_MODEL.replace("__TABLE__", &table)
    );
    let runner = include_str!("fixtures/stream_runtime_e2e/run_python_postgres_special_values.py")
        .replace("__TABLE__", &table);
    let values = run_generated_python(
        &source,
        &database,
        ("run_python_postgres_special_values.py", &runner),
        "Python PostgreSQL special values",
    )
    .expect("Python prerequisites");
    assert_eq!(
        values.get("postgres_special_values").map(String::as_str),
        Some("ok")
    );
}

/// A generated JavaScript client reads PostgreSQL's NaN and infinite floats
/// as numbers, its expanded and negative years as dates, and names the field
/// of an infinite timestamp.
#[test]
#[ignore = "requires PostgreSQL and Node; set NAUTILUS_TEST_POSTGRES_URL"]
fn generated_js_postgres_special_values() {
    let database = env::var("NAUTILUS_TEST_POSTGRES_URL").expect("PostgreSQL test URL");
    if !commands_available(&["node"]) {
        return;
    }
    let table = special_values_table("js");
    let dir = tempfile::tempdir_in(workspace_root()).unwrap();
    let root = dir.path();
    let schema_source = format!(
        "datasource db {{ provider = \"postgresql\" url = env(\"DATABASE_URL\") }}\n{}",
        SPECIAL_VALUES_MODEL.replace("__TABLE__", &table)
    );
    let schema_path = root.join("schema.nautilus");
    fs::write(&schema_path, &schema_source).unwrap();
    fs::write(root.join(".env"), format!("DATABASE_URL={database}\n")).unwrap();
    fs::write(root.join("package.json"), JS_PACKAGE_JSON).unwrap();
    write_js_client(
        &validate(&schema_source),
        &root.join("jsclient"),
        &schema_path.to_string_lossy().replace('\\', "/"),
    );
    let runner = root.join("run_js_postgres_special_values.mjs");
    fs::write(
        &runner,
        include_str!("fixtures/stream_runtime_e2e/run_js_postgres_special_values.mjs")
            .replace("__TABLE__", &table),
    )
    .unwrap();
    let binary = ensure_nautilus_binary();
    let output = run_checked(
        Command::new("node")
            .arg(&runner)
            .current_dir(root)
            .env("PATH", prefixed_path(binary.parent().unwrap())),
        "JavaScript PostgreSQL special values",
    );
    assert_eq!(
        parse_key_values(&output)
            .get("postgres_special_values")
            .map(String::as_str),
        Some("ok")
    );
}

/// A generated Java client reads PostgreSQL's infinite timestamps and dates
/// as the `MAX` and `MIN` of their types, as the PostgreSQL JDBC driver does,
/// and names the field of a decimal `BigDecimal` has no value for.
#[test]
#[ignore = "requires PostgreSQL and a JDK; set NAUTILUS_TEST_POSTGRES_URL"]
fn generated_java_postgres_special_values() {
    let database = env::var("NAUTILUS_TEST_POSTGRES_URL").expect("PostgreSQL test URL");
    if !commands_available(&["javac", "java"]) {
        return;
    }
    let Some(classpath) = java_test_classpath() else {
        skip_missing_prerequisite(&format!(
            "set NAUTILUS_JAVA_TEST_CLASSPATH or cache Jackson jars under target/test-jars/jackson-{JAVA_JACKSON_VERSION}"
        ));
        return;
    };
    let table = special_values_table("java");
    let dir = tempfile::tempdir_in(workspace_root()).unwrap();
    let root = dir.path();
    let schema_source = format!(
        r#"
datasource db {{ provider = "postgresql" url = env("DATABASE_URL") }}
generator client {{
  provider    = "nautilus-client-java"
  output      = "./javaclient"
  package     = "com.acme.db"
  group_id    = "com.acme"
  artifact_id = "db-client"
  interface   = "sync"
}}
{}"#,
        SPECIAL_VALUES_MODEL.replace("__TABLE__", &table)
    );
    let schema_path = root.join("schema.nautilus");
    fs::write(&schema_path, &schema_source).unwrap();
    fs::write(root.join(".env"), format!("DATABASE_URL={database}\n")).unwrap();
    let output_dir = root.join("javaclient");
    let files = generate_java_client(
        &validate(&schema_source),
        &schema_path.to_string_lossy().replace('\\', "/"),
        false,
    )
    .expect("failed to generate Java client");
    write_java_code(output_dir.to_str().unwrap(), &files)
        .expect("failed to write generated Java client");
    let runner_path = output_dir.join("src/main/java/com/acme/db/e2e/SpecialValuesE2e.java");
    fs::create_dir_all(runner_path.parent().unwrap()).unwrap();
    fs::write(
        &runner_path,
        include_str!("fixtures/stream_runtime_e2e/SpecialValuesE2e.java.tpl")
            .replace("__TABLE__", &table),
    )
    .unwrap();

    let classes_dir = root.join("javaclient-classes");
    fs::create_dir_all(&classes_dir).unwrap();
    let mut javac = Command::new("javac");
    javac
        .args(["--release", "21", "-cp"])
        .arg(&classpath)
        .arg("-d")
        .arg(&classes_dir);
    for source in collect_java_sources(&output_dir.join("src/main/java")) {
        javac.arg(source);
    }
    run_checked(&mut javac, "javac special values e2e");

    let runtime_classpath =
        env::join_paths(std::iter::once(classes_dir.clone()).chain(env::split_paths(&classpath)))
            .unwrap();
    let binary = ensure_nautilus_binary();
    let stdout = run_checked(
        Command::new("java")
            .arg("-cp")
            .arg(runtime_classpath)
            .arg("com.acme.db.e2e.SpecialValuesE2e")
            .current_dir(root)
            .env("NAUTILUS_BIN", &binary),
        "java special values e2e",
    );
    assert_eq!(
        parse_key_values(&stdout)
            .get("postgres_special_values")
            .map(String::as_str),
        Some("ok")
    );
}

#[test]
fn generated_java_stream_many_early_break_cleans_up() {
    if !commands_available(&["javac", "java", "sqlite3"]) {
        return;
    }

    let Some(classpath) = java_test_classpath() else {
        skip_missing_prerequisite(&format!(
            "set NAUTILUS_JAVA_TEST_CLASSPATH or cache Jackson jars under target/test-jars/jackson-{JAVA_JACKSON_VERSION}"
        ));
        return;
    };

    let fixture = create_fixture("java-stream-many-e2e");
    let output_dir = fixture.root.join("javaclient");
    let schema_path = fixture.schema_path.to_string_lossy().replace('\\', "/");
    generate_java_client_fixture(&output_dir, &schema_path);
    write_java_runner(&output_dir);

    let classes_dir = fixture.root.join("javaclient-classes");
    fs::create_dir_all(&classes_dir).expect("failed to create javac output directory");

    let sources = collect_java_sources(&output_dir.join("src/main/java"));
    assert!(!sources.is_empty(), "expected generated Java sources");

    let mut javac = Command::new("javac");
    javac
        .arg("--release")
        .arg("21")
        .arg("-cp")
        .arg(&classpath)
        .arg("-d")
        .arg(&classes_dir);
    for source in &sources {
        javac.arg(source);
    }
    run_checked(&mut javac, "javac streamMany e2e");

    let runtime_classpath =
        env::join_paths(std::iter::once(classes_dir.clone()).chain(env::split_paths(&classpath)))
            .expect("failed to build Java runtime classpath");

    let stdout = run_checked(
        Command::new("java")
            .arg("-cp")
            .arg(runtime_classpath)
            .arg("com.acme.db.e2e.StreamManyE2e")
            .env("NAUTILUS_BIN", &fixture.bin_path),
        "java streamMany e2e",
    );
    let values = parse_key_values(&stdout);

    assert_common_output(&values);
    assert_eq!(values.get("partialData").map(String::as_str), Some("0"));
    assert_eq!(values.get("streams").map(String::as_str), Some("0"));
}

/// The models the row-shape tests read through each client: a to-many
/// relation one way, an optional to-one the other.
const ROWS_MODELS: &str = r#"
model Author {
  id    Int     @id
  name  String
  email String?
  posts Post[]
  @@map("authors")
}

model Post {
  id       Int     @id
  title    String
  views    Int     @map("view_count")
  authorId Int?    @map("author_id")
  author   Author? @relation(fields: [authorId], references: [id])
  @@map("posts")
}
"#;

/// A directory holding `schema_source`, an empty SQLite database and the
/// `.env` that names it.
/// [`rows_fixture`], or the same with `.env` naming the PostgreSQL database
/// `postgres` when given one.
fn database_fixture(schema_source: &str, postgres: Option<&str>) -> (TempDir, PathBuf) {
    let Some(url) = postgres else {
        return rows_fixture(schema_source);
    };
    let dir = tempfile::tempdir_in(workspace_root()).unwrap();
    let schema_path = dir.path().join("schema.nautilus");
    fs::write(&schema_path, schema_source).unwrap();
    fs::write(dir.path().join(".env"), format!("DATABASE_URL={url}\n")).unwrap();
    (dir, schema_path)
}

fn rows_fixture(schema_source: &str) -> (TempDir, PathBuf) {
    let dir = tempfile::tempdir_in(workspace_root()).unwrap();
    let schema_path = dir.path().join("schema.nautilus");
    fs::write(&schema_path, schema_source).unwrap();
    let database = dir.path().join("rows.sqlite");
    fs::File::create(&database).unwrap();
    fs::write(
        dir.path().join(".env"),
        format!(
            "DATABASE_URL=sqlite:///{}\n",
            database.to_string_lossy().replace('\\', "/")
        ),
    )
    .unwrap();
    (dir, schema_path)
}

/// The engine answers a client with compact row sets. Every shape still
/// reaches the Python models: to-many, to-one, absent and nested includes,
/// chunked and streamed reads, a projection, writes that return rows, an empty
/// result, a raw query and the results of a batch.
#[test]
fn generated_python_reads_every_row_shape() {
    let schema = format!(
        r#"
datasource db {{ provider = "sqlite" url = env("DATABASE_URL") }}
generator client {{ provider = "nautilus-client-py" interface = "async" output = "./pyclient" }}
{ROWS_MODELS}"#
    );
    let Some(values) = run_generated_python(
        &schema,
        "rows.sqlite",
        (
            "run_python_rows.py",
            include_str!("fixtures/stream_runtime_e2e/run_python_rows.py"),
        ),
        "Python row shapes",
    ) else {
        return;
    };
    assert_eq!(values.get("rows").map(String::as_str), Some("ok"));
}

/// The Python runtime takes a model's cells out of a row by position, also
/// from the logical names of an include and when a column is missing, merges
/// the chunks of one reply into one row set (skipping a chunk without rows,
/// refusing chunks that name different columns), and reads no model out of a
/// result without rows.
#[test]
fn generated_python_runtime_reads_row_sets() {
    let Some(values) = run_generated_python(
        r#"
datasource db { provider = "sqlite" url = env("DATABASE_URL") }
generator client { provider = "nautilus-client-py" interface = "async" output = "./pyclient" }
model Note {
  id Int @id
  @@map("notes")
}
"#,
        "row_sets.sqlite",
        (
            "run_python_row_sets.py",
            include_str!("fixtures/stream_runtime_e2e/run_python_row_sets.py"),
        ),
        "Python row sets",
    ) else {
        return;
    };
    assert_eq!(values.get("row_sets").map(String::as_str), Some("ok"));
}

/// The Python client builds its models from the rows without validating
/// them. With Pydantic itself, every model of every read and write — each
/// scalar type SQLite has, NULLs, includes nested and chunked, a stream —
/// equals the model validation builds from its dump, holds values of the
/// same types, prints, serializes, pickles and copies the same, and counts
/// as set every column it was read with and the relations it includes. Once
/// with the standard `json` decoder, once with `orjson` when installed.
#[test]
fn generated_python_models_are_the_models_validation_builds() {
    let Some(python) = python_with_pydantic() else {
        return;
    };
    let schema = r#"
datasource db { provider = "sqlite" url = env("DATABASE_URL") }
generator client { provider = "nautilus-client-py" interface = "async" output = "./pyclient" }
enum Role {
  ADMIN
  MEMBER
}
model Account {
  id        Int            @id
  name      String
  nickname  String?
  big       BigInt
  small     SmallInt
  ratio     Float
  narrow    Float4
  price     Decimal(10, 2)
  active    Boolean
  createdAt DateTime       @map("created_at")
  startsAt  DateTimeTz     @map("starts_at")
  day       Date
  opens     Time
  avatar    Bytes?
  settings  Json?
  token     Uuid
  role      Role
  roles     Role[]         @store(json)
  tags      String[]       @store(json)
  scores    Float[]        @store(json)
  entries   Entry[]
  @@map("accounts")
}
model Entry {
  id        Int      @id
  title     String
  accountId Int?     @map("account_id")
  account   Account? @relation(fields: [accountId], references: [id])
  @@map("entries")
}
"#;
    let mut decoders: Vec<&[&str]> = vec![&["json"]];
    if python_imports(&python, "orjson") {
        decoders.push(&["orjson"]);
    }
    let runs = run_generated_python_with(
        &python,
        schema,
        "unvalidated.sqlite",
        (
            "run_python_unvalidated_models.py",
            include_str!("fixtures/stream_runtime_e2e/run_python_unvalidated_models.py"),
        ),
        "Python models without validation",
        false,
        &decoders,
    );
    for (values, decoder) in runs.iter().zip(&decoders) {
        assert_eq!(
            values
                .get(&format!("unvalidated_models_{}", decoder[0]))
                .map(String::as_str),
            Some("ok")
        );
    }
}

/// Run the JavaScript `runner` against a client generated from `models` on an
/// empty SQLite database, returning the `key=value` lines it prints. `None`
/// without Node.
fn run_generated_js(
    models: &str,
    runner: (&str, &str),
    context: &str,
) -> Option<BTreeMap<String, String>> {
    run_generated_js_on(None, models, runner, context)
}

/// [`run_generated_js`] on the PostgreSQL database `postgres` when given one.
fn run_generated_js_on(
    postgres: Option<&str>,
    models: &str,
    runner: (&str, &str),
    context: &str,
) -> Option<BTreeMap<String, String>> {
    if !commands_available(&["node"]) {
        return None;
    }
    let provider = if postgres.is_some() {
        "postgresql"
    } else {
        "sqlite"
    };
    let schema_source = format!(
        "datasource db {{ provider = \"{provider}\" url = env(\"DATABASE_URL\") }}\n{models}"
    );
    let (dir, schema_path) = database_fixture(&schema_source, postgres);
    let root = dir.path();
    fs::write(root.join("package.json"), JS_PACKAGE_JSON).unwrap();
    write_js_client(
        &validate(&schema_source),
        &root.join("jsclient"),
        &schema_path.to_string_lossy().replace('\\', "/"),
    );
    let (runner_name, runner_source) = runner;
    let runner = root.join(runner_name);
    fs::write(&runner, runner_source).unwrap();
    let binary = ensure_nautilus_binary();
    let output = run_checked(
        Command::new("node")
            .arg(&runner)
            .current_dir(root)
            .env("PATH", prefixed_path(binary.parent().unwrap())),
        context,
    );
    Some(parse_key_values(&output))
}

/// Compile the Java `runner` class (`com.acme.db.e2e.<class>`) with a client
/// generated from `models` and run it against an empty SQLite database,
/// returning the `key=value` lines it prints. `None` without a JDK or the
/// Jackson jars.
fn run_generated_java(
    models: &str,
    runner: (&str, &str),
    context: &str,
) -> Option<BTreeMap<String, String>> {
    run_generated_java_on(None, models, runner, context)
}

/// [`run_generated_java`] on the PostgreSQL database `postgres` when given one.
fn run_generated_java_on(
    postgres: Option<&str>,
    models: &str,
    runner: (&str, &str),
    context: &str,
) -> Option<BTreeMap<String, String>> {
    run_generated_java_with(
        postgres,
        models,
        runner,
        context,
        &JavaRun {
            interface: "sync",
            sources: &[],
            env: &[],
        },
    )
}

/// How [`run_generated_java_with`] builds and runs the client.
struct JavaRun<'a> {
    /// The generator's `interface`.
    interface: &'a str,
    /// More sources compiled with the client, as paths under `src/main/java`.
    sources: &'a [(&'a str, &'a str)],
    /// Variables set for the runner, and the engine it starts.
    env: &'a [(&'a str, String)],
}

/// [`run_generated_java_on`] with the client and the process set up by `run`.
fn run_generated_java_with(
    postgres: Option<&str>,
    models: &str,
    runner: (&str, &str),
    context: &str,
    run: &JavaRun<'_>,
) -> Option<BTreeMap<String, String>> {
    if !commands_available(&["javac", "java"]) {
        return None;
    }
    let Some(classpath) = java_test_classpath() else {
        skip_missing_prerequisite(&format!(
            "set NAUTILUS_JAVA_TEST_CLASSPATH or cache Jackson jars under target/test-jars/jackson-{JAVA_JACKSON_VERSION}"
        ));
        return None;
    };
    let provider = if postgres.is_some() {
        "postgresql"
    } else {
        "sqlite"
    };
    let schema_source = format!(
        r#"
datasource db {{ provider = "{provider}" url = env("DATABASE_URL") }}
generator client {{
  provider    = "nautilus-client-java"
  output      = "./javaclient"
  package     = "com.acme.db"
  group_id    = "com.acme"
  artifact_id = "db-client"
  interface   = "{interface}"
}}
{models}"#,
        interface = run.interface
    );
    let (dir, schema_path) = database_fixture(&schema_source, postgres);
    let root = dir.path();
    let output_dir = root.join("javaclient");
    let files = generate_java_client(
        &validate(&schema_source),
        &schema_path.to_string_lossy().replace('\\', "/"),
        run.interface == "async",
    )
    .expect("failed to generate Java client");
    write_java_code(output_dir.to_str().unwrap(), &files)
        .expect("failed to write generated Java client");
    let (class_name, runner_source) = runner;
    let runner_path = output_dir.join(format!("src/main/java/com/acme/db/e2e/{class_name}.java"));
    fs::create_dir_all(runner_path.parent().unwrap()).unwrap();
    fs::write(&runner_path, runner_source).unwrap();
    for (path, source) in run.sources {
        let source_path = output_dir.join("src/main/java").join(path);
        fs::create_dir_all(source_path.parent().unwrap()).unwrap();
        fs::write(source_path, source).unwrap();
    }

    let classes_dir = root.join("javaclient-classes");
    fs::create_dir_all(&classes_dir).unwrap();
    let mut javac = Command::new("javac");
    javac
        .args(["--release", "21", "-cp"])
        .arg(&classpath)
        .arg("-d")
        .arg(&classes_dir);
    for source in collect_java_sources(&output_dir.join("src/main/java")) {
        javac.arg(source);
    }
    run_checked(&mut javac, &format!("javac {context}"));

    let runtime_classpath =
        env::join_paths(std::iter::once(classes_dir.clone()).chain(env::split_paths(&classpath)))
            .unwrap();
    let binary = ensure_nautilus_binary();
    let mut java = Command::new("java");
    java.arg("-cp")
        .arg(runtime_classpath)
        .arg(format!("com.acme.db.e2e.{class_name}"))
        .current_dir(root)
        .env("NAUTILUS_BIN", &binary)
        .env("NAUTILUS_ENGINE_PATH", &binary);
    for (key, value) in run.env {
        java.env(key, value);
    }
    let stdout = run_checked(&mut java, context);
    Some(parse_key_values(&stdout))
}

#[test]
fn generated_java_async_cancel_rolls_back_before_callback_returns() {
    let Some(values) = run_generated_java_with(
        None,
        "model Item { id Int @id }",
        (
            "AsyncTransactionCancelE2e",
            include_str!("fixtures/stream_runtime_e2e/AsyncTransactionCancelE2e.java"),
        ),
        "Java async transaction cancellation",
        &JavaRun {
            interface: "async",
            sources: &[],
            env: &[],
        },
    ) else {
        return;
    };
    assert_eq!(values["transaction_cancel"], "ok");
}

/// The shapes of [`generated_python_reads_every_row_shape`] through the
/// JavaScript client, plus a raw column named `__proto__`, which has to stay a
/// key of the row.
#[test]
fn generated_js_reads_every_row_shape() {
    let Some(values) = run_generated_js(
        ROWS_MODELS,
        (
            "run_js_rows.mjs",
            include_str!("fixtures/stream_runtime_e2e/run_js_rows.mjs"),
        ),
        "JavaScript row shapes",
    ) else {
        return;
    };
    assert_eq!(values.get("rows").map(String::as_str), Some("ok"));
}

/// The shapes of [`generated_python_reads_every_row_shape`] through the Java
/// client.
#[test]
fn generated_java_reads_every_row_shape() {
    let Some(values) = run_generated_java(
        ROWS_MODELS,
        (
            "RowsE2e",
            include_str!("fixtures/stream_runtime_e2e/RowsE2e.java.tpl"),
        ),
        "java row shapes e2e",
    ) else {
        return;
    };
    assert_eq!(values.get("rows").map(String::as_str), Some("ok"));
}

/// A Python filter with `mode: "insensitive"` ignores case on every string
/// operator and in a relation filter, keeps the wildcards of `contains`
/// literal, and leaves the default mode case-sensitive.
#[test]
fn generated_python_filters_ignore_case() {
    let schema = format!(
        r#"
datasource db {{ provider = "sqlite" url = env("DATABASE_URL") }}
generator client {{ provider = "nautilus-client-py" interface = "async" output = "./pyclient" }}
{ROWS_MODELS}"#
    );
    let Some(values) = run_generated_python(
        &schema,
        "ignore_case.sqlite",
        (
            "run_python_ignore_case.py",
            include_str!("fixtures/stream_runtime_e2e/run_python_ignore_case.py"),
        ),
        "Python case-insensitive filters",
    ) else {
        return;
    };
    assert_eq!(values.get("ignore_case").map(String::as_str), Some("ok"));
}

/// [`generated_python_filters_ignore_case`] through the JavaScript client.
#[test]
fn generated_js_filters_ignore_case() {
    let Some(values) = run_generated_js(
        ROWS_MODELS,
        (
            "run_js_ignore_case.mjs",
            include_str!("fixtures/stream_runtime_e2e/run_js_ignore_case.mjs"),
        ),
        "JavaScript case-insensitive filters",
    ) else {
        return;
    };
    assert_eq!(values.get("ignore_case").map(String::as_str), Some("ok"));
}

/// The `…IgnoreCase` methods of the Java client, alone and beside an operator
/// of the default mode on the same field, which goes into an `AND`.
#[test]
fn generated_java_filters_ignore_case() {
    let Some(values) = run_generated_java(
        ROWS_MODELS,
        (
            "IgnoreCaseE2e",
            include_str!("fixtures/stream_runtime_e2e/IgnoreCaseE2e.java.tpl"),
        ),
        "java case-insensitive filters",
    ) else {
        return;
    };
    assert_eq!(values.get("ignore_case").map(String::as_str), Some("ok"));
}

/// Conditions written one after another on the same field of a Java `Where`
/// all hold: an equality beside an operator, an operator given twice and a
/// second `not` go into an `AND` instead of replacing what was there.
#[test]
fn generated_java_where_keeps_every_condition() {
    let Some(values) = run_generated_java(
        ROWS_MODELS,
        (
            "WhereConditionsE2e",
            include_str!("fixtures/stream_runtime_e2e/WhereConditionsE2e.java.tpl"),
        ),
        "java where conditions",
    ) else {
        return;
    };
    assert_eq!(
        values.get("where_conditions").map(String::as_str),
        Some("ok")
    );
}

const LIST_MODELS: &str = r#"
enum Role {
  ADMIN
  MEMBER
}

model Team {
  id      Int      @id
  name    String
  players Player[]
  @@map("teams")
}

model Player {
  id     Int      @id
  teamId Int?     @map("team_id")
  team   Team?    @relation(fields: [teamId], references: [id])
  tags   String[] @store(json)
  roles  Role[]   @store(json)
  scores Int[]    @store(json)
  @@map("players")
}
"#;

/// The list filters of the Python client — `has`, `has_every`, `has_some`,
/// `is_empty`, negated, in a relation filter and a count — and `push` and
/// `set` through `update`, `update_many` and `upsert`. A list never written
/// counts as empty and becomes the elements pushed.
#[test]
fn generated_python_list_filters_and_push() {
    let schema = format!(
        r#"
datasource db {{ provider = "sqlite" url = env("DATABASE_URL") }}
generator client {{ provider = "nautilus-client-py" interface = "async" output = "./pyclient" }}
{LIST_MODELS}"#
    );
    let Some(values) = run_generated_python(
        &schema,
        "list_filters.sqlite",
        (
            "run_python_list_filters.py",
            include_str!("fixtures/stream_runtime_e2e/run_python_list_filters.py"),
        ),
        "Python list filters",
    ) else {
        return;
    };
    assert_eq!(values.get("list_filters").map(String::as_str), Some("ok"));
}

/// [`generated_python_list_filters_and_push`] through the JavaScript client.
#[test]
fn generated_js_list_filters_and_push() {
    let models = LIST_MODELS.replace(
        r#"  @@map("players")"#,
        "  dates DateTime[] @store(json)\n  @@map(\"players\")",
    );
    let Some(values) = run_generated_js(
        &models,
        (
            "run_js_list_filters.mjs",
            include_str!("fixtures/stream_runtime_e2e/run_js_list_filters.mjs"),
        ),
        "JavaScript list filters",
    ) else {
        return;
    };
    assert_eq!(values.get("list_filters").map(String::as_str), Some("ok"));
}

const RELATION_COUNT_MODELS: &str = r#"
model Author {
  id             Int      @id
  name           String
  invitedById    Int?     @map("invited_by_id")
  invitedBy      Author?  @relation(name: "Invites", fields: [invitedById], references: [id])
  invitedAuthors Author[] @relation(name: "Invites")
  posts          Post[]
  @@map("authors")
}

model Post {
  id       Int       @id
  title    String
  authorId Int       @map("author_id")
  author   Author    @relation(fields: [authorId], references: [id])
  comments Comment[]
  @@map("posts")
}

model Comment {
  id     Int    @id
  body   String
  postId Int    @map("post_id")
  post   Post   @relation(fields: [postId], references: [id])
  @@map("comments")
}
"#;

/// Relation counts through the Python client: `_count` in `include` and
/// `select`, filtered, on included rows, on a self relation whose Python name
/// differs from the schema's, an ordering by a count, and a streamed read.
#[test]
fn generated_python_relation_counts() {
    let schema = format!(
        r#"
datasource db {{ provider = "sqlite" url = env("DATABASE_URL") }}
generator client {{ provider = "nautilus-client-py" interface = "async" output = "./pyclient" }}
{RELATION_COUNT_MODELS}"#
    );
    let Some(values) = run_generated_python(
        &schema,
        "relation_counts.sqlite",
        (
            "run_python_relation_counts.py",
            include_str!("fixtures/stream_runtime_e2e/run_python_relation_counts.py"),
        ),
        "Python relation counts",
    ) else {
        return;
    };
    assert_eq!(
        values.get("relation_counts").map(String::as_str),
        Some("ok")
    );
}

/// [`generated_python_relation_counts`] through the JavaScript client.
#[test]
fn generated_js_relation_counts() {
    let Some(values) = run_generated_js(
        RELATION_COUNT_MODELS,
        (
            "run_js_relation_counts.mjs",
            include_str!("fixtures/stream_runtime_e2e/run_js_relation_counts.mjs"),
        ),
        "JavaScript relation counts",
    ) else {
        return;
    };
    assert_eq!(
        values.get("relation_counts").map(String::as_str),
        Some("ok")
    );
}

/// [`generated_python_relation_counts`] through `relationCount(...)` and the
/// relation orderings of the Java client.
#[test]
fn generated_java_relation_counts() {
    let Some(values) = run_generated_java(
        RELATION_COUNT_MODELS,
        (
            "RelationCountsE2e",
            include_str!("fixtures/stream_runtime_e2e/RelationCountsE2e.java.tpl"),
        ),
        "java relation counts e2e",
    ) else {
        return;
    };
    assert_eq!(
        values.get("relation_counts").map(String::as_str),
        Some("ok")
    );
}

const OMIT_MODELS: &str = r#"
model Member {
  id           Int       @id
  email        String
  displayName  String    @map("display_name")
  passwordHash String    @omit @map("password_hash")
  apiToken     String?   @omit @map("api_token")
  tags         String[]  @omit @store(json)
  posts        Article[]
  @@map("members")
}

model Article {
  id       Int    @id
  title    String
  body     String @omit
  memberId Int    @omit @map("member_id")
  member   Member @relation(fields: [memberId], references: [id])
  @@map("articles")
}
"#;

/// `@omit` fields and `omit` through the Python client: reads, a single-row
/// read that goes through `findFirst`, included rows and their grouping key,
/// a streamed read and every write that returns rows, each field read as
/// `None` and left out of `model_fields_set` when the result omits it.
#[test]
fn generated_python_omit() {
    let schema = format!(
        r#"
datasource db {{ provider = "sqlite" url = env("DATABASE_URL") }}
generator client {{ provider = "nautilus-client-py" interface = "async" output = "./pyclient" }}
{OMIT_MODELS}"#
    );
    let Some(values) = run_generated_python(
        &schema,
        "omit.sqlite",
        (
            "run_python_omit.py",
            include_str!("fixtures/stream_runtime_e2e/run_python_omit.py"),
        ),
        "Python omit",
    ) else {
        return;
    };
    assert_eq!(values.get("omit").map(String::as_str), Some("ok"));
}

/// [`generated_python_omit`] through the JavaScript client, where an omitted
/// field is a key the object does not have.
#[test]
fn generated_js_omit() {
    let Some(values) = run_generated_js(
        OMIT_MODELS,
        (
            "run_js_omit.mjs",
            include_str!("fixtures/stream_runtime_e2e/run_js_omit.mjs"),
        ),
        "JavaScript omit",
    ) else {
        return;
    };
    assert_eq!(values.get("omit").map(String::as_str), Some("ok"));
}

/// [`generated_python_omit`] through `omit(...)` on the Java builders and the
/// `create`/`createMany` overloads that take one.
#[test]
fn generated_java_omit() {
    let Some(values) = run_generated_java(
        OMIT_MODELS,
        (
            "OmitE2e",
            include_str!("fixtures/stream_runtime_e2e/OmitE2e.java.tpl"),
        ),
        "java omit e2e",
    ) else {
        return;
    };
    assert_eq!(values.get("omit").map(String::as_str), Some("ok"));
}

const JS_OMIT_SCHEMA: &str = r#"
datasource db { provider = "sqlite" url = env("DATABASE_URL") }
model Member {
  id           Int      @id
  name         String
  passwordHash String   @omit @map("password_hash")
  bio          String?  @omit
  invitedById  Int?     @map("invited_by_id")
  invitedBy    Member?  @relation(name: "Invites", fields: [invitedById], references: [id])
  invitees     Member[] @relation(name: "Invites")
}
"#;

/// The TypeScript types of `@omit` and `omit`: an `@omit` field is optional on
/// the model, a read or write with a literal `omit` drops the fields it leaves
/// out and makes the ones it brings back required, and an `omit` names the
/// model's own fields other than the primary key. A `createMany` also takes a
/// boolean `skipDuplicates`.
#[test]
fn generated_js_omit_compiles() {
    let Some(dependencies) = typescript_dependencies() else {
        return;
    };
    check_typescript_consumer(
        &dependencies,
        &validate(JS_OMIT_SCHEMA),
        include_str!("fixtures/stream_runtime_e2e/js_omit_consumer.ts"),
        "generated TypeScript omit",
    );
}

const JS_RELATION_COUNT_SCHEMA: &str = r#"
datasource db { provider = "sqlite" url = env("DATABASE_URL") }
model Author {
  id             Int      @id
  name           String
  invitedById    Int?     @map("invited_by_id")
  invitedBy      Author?  @relation(name: "Invites", fields: [invitedById], references: [id])
  invitedAuthors Author[] @relation(name: "Invites")
}
"#;

/// The TypeScript types of `_count`: in `include` and `select`, which a
/// projection then carries, and ordering by a count; a to-one relation and
/// another model's fields are refused.
#[test]
fn generated_js_relation_counts_compile() {
    let Some(dependencies) = typescript_dependencies() else {
        return;
    };
    check_typescript_consumer(
        &dependencies,
        &validate(JS_RELATION_COUNT_SCHEMA),
        include_str!("fixtures/stream_runtime_e2e/js_relation_count_consumer.ts"),
        "generated TypeScript relation counts",
    );
}

/// [`generated_python_list_filters_and_push`] through the `…Has`, `…HasEvery`,
/// `…HasSome`, `…IsEmpty` and `…Push` methods of the Java client.
#[test]
fn generated_java_list_filters_and_push() {
    let Some(values) = run_generated_java(
        LIST_MODELS,
        (
            "ListFiltersE2e",
            include_str!("fixtures/stream_runtime_e2e/ListFiltersE2e.java.tpl"),
        ),
        "java list filters e2e",
    ) else {
        return;
    };
    assert_eq!(values.get("list_filters").map(String::as_str), Some("ok"));
}

const CREATE_MANY_MODELS: &str = r#"
model Account {
  id       Int     @id @default(autoincrement())
  email    String  @unique
  nickname String?
  score    Int     @default(7)
  @@map("accounts")
}
"#;

/// `create_many` through the Python client: rows that leave different fields
/// to their defaults, `skip_duplicates` against stored rows and rows of the
/// same call (returning rows and counting), and a duplicate without it, which
/// writes nothing.
#[test]
fn generated_python_create_many() {
    let schema = format!(
        r#"
datasource db {{ provider = "sqlite" url = env("DATABASE_URL") }}
generator client {{ provider = "nautilus-client-py" interface = "async" output = "./pyclient" }}
{CREATE_MANY_MODELS}"#
    );
    let Some(values) = run_generated_python(
        &schema,
        "create_many.sqlite",
        (
            "run_python_create_many.py",
            include_str!("fixtures/stream_runtime_e2e/run_python_create_many.py"),
        ),
        "Python createMany",
    ) else {
        return;
    };
    assert_eq!(values.get("create_many").map(String::as_str), Some("ok"));
}

/// [`generated_python_create_many`] through `skipDuplicates` of the
/// JavaScript client.
#[test]
fn generated_js_create_many() {
    let Some(values) = run_generated_js(
        CREATE_MANY_MODELS,
        (
            "run_js_create_many.mjs",
            include_str!("fixtures/stream_runtime_e2e/run_js_create_many.mjs"),
        ),
        "JavaScript createMany",
    ) else {
        return;
    };
    assert_eq!(values.get("create_many").map(String::as_str), Some("ok"));
}

const BIGINT_MODEL: &str = r#"model Ledger {
  id      BigInt @id
  label   String
  samples BigInt[] @store(json)
  payload Json?
}"#;

const NON_FINITE_MODEL: &str = "model Sample { id Int @id value Float? payload Json? }";

#[test]
fn generated_python_rejects_non_finite_request_numbers() {
    let schema = format!(
        r#"
datasource db {{ provider = "sqlite" url = env("DATABASE_URL") }}
generator client {{ provider = "nautilus-client-py" interface = "async" output = "./pyclient" }}
{NON_FINITE_MODEL}"#
    );
    let Some(values) = run_generated_python(
        &schema,
        "non_finite.sqlite",
        (
            "non_finite.py",
            r#"
import asyncio
import sqlite3
from pathlib import Path
from pyclient import Nautilus

async def main():
    sqlite3.connect(Path(__file__).parent / "non_finite.sqlite").close()
    async with Nautilus(rpc_timeout=2) as db:
        await db.execute_raw('CREATE TABLE "Sample" (id INTEGER PRIMARY KEY, value REAL, payload TEXT)')
        for data in ({"value": float("nan")}, {"payload": {"x": float("inf")}}):
            try:
                await db.sample.create({"id": 1, **data})
            except ValueError:
                pass
            else:
                raise AssertionError("non-finite number sent to the engine")
        assert await db.sample.count() == 0
        await db.sample.create({"id": 1, "value": 0.5})
        assert await db.sample.count() == 1
    print("non_finite=ok")

asyncio.run(main())
"#,
        ),
        "Python non-finite numbers",
    ) else {
        return;
    };
    assert_eq!(values.get("non_finite").map(String::as_str), Some("ok"));
}

#[test]
fn generated_js_rejects_non_finite_request_numbers() {
    let Some(values) = run_generated_js(
        NON_FINITE_MODEL,
        (
            "non_finite.mjs",
            r#"
import assert from 'node:assert/strict';
import { Nautilus } from './jsclient/index.js';
const db = new Nautilus();
await db.connect();
try {
  await db.$executeRawUnsafe('CREATE TABLE "Sample" (id INTEGER PRIMARY KEY, value REAL, payload TEXT)');
  for (const data of [{value: NaN}, {value: Infinity}, {payload: {x: [-Infinity]}}]) {
    await assert.rejects(db.sample.create({data: {id: 1, ...data}}), /numbers must be finite/);
  }
  assert.equal(await db.sample.count(), 0);
  await db.sample.create({data: {id: 1, value: 0.5}});
  assert.equal(await db.sample.count(), 1);
} finally {
  await db.disconnect();
}
console.log('non_finite=ok');
"#,
        ),
        "JavaScript non-finite numbers",
    ) else {
        return;
    };
    assert_eq!(values.get("non_finite").map(String::as_str), Some("ok"));
}

#[test]
fn generated_java_rejects_non_finite_request_numbers() {
    let Some(values) = run_generated_java(
        NON_FINITE_MODEL,
        (
            "NonFinite",
            r#"
package com.acme.db.e2e;
import com.acme.db.client.Nautilus;
import com.acme.db.internal.JsonSupport;

public class NonFinite {
    public static void main(String[] args) throws Exception {
        try (Nautilus db = new Nautilus()) {
            db.executeRaw("CREATE TABLE \"Sample\" (id INTEGER PRIMARY KEY, value REAL, payload TEXT)");
            for (double n : new double[] {Double.NaN, Double.POSITIVE_INFINITY, Double.NEGATIVE_INFINITY}) {
                var params = JsonSupport.object();
                params.put("protocolVersion", JsonSupport.PROTOCOL_VERSION);
                params.put("model", "Sample");
                params.putObject("data").put("id", 1).putObject("payload").put("x", n);
                try {
                    db.rpc("query.create", params);
                    throw new AssertionError("non-finite number sent to the engine");
                } catch (RuntimeException error) {
                    if (!error.getMessage().contains("numbers must be finite")) throw error;
                }
            }
            if (db.sample().count() != 0) throw new AssertionError("unexpected row");
            db.sample().create(data -> data.id(1).value(0.5));
            if (db.sample().count() != 1) throw new AssertionError("valid row missing");
        }
        System.out.println("non_finite=ok");
    }
}
"#,
        ),
        "Java non-finite numbers",
    ) else {
        return;
    };
    assert_eq!(values.get("non_finite").map(String::as_str), Some("ok"));
}

#[test]
fn generated_js_preserves_exact_bigint_keys() {
    let Some(values) = run_generated_js(
        BIGINT_MODEL,
        (
            "run_js_bigint.mjs",
            include_str!("fixtures/stream_runtime_e2e/run_js_bigint.mjs"),
        ),
        "JavaScript BigInt keys",
    ) else {
        return;
    };
    assert_eq!(values.get("bigint_keys").map(String::as_str), Some("ok"));
}

#[test]
fn generated_js_preserves_fields_named_like_object_properties() {
    let Some(values) = run_generated_js(
        "model Sample { id Int @id constructor String toString String isPrototypeOf String valueOf String hasOwnProperty String __proto__ String }",
        (
            "object_fields.mjs",
            r#"
import assert from 'node:assert/strict';
import { Nautilus } from './jsclient/index.js';
const db = new Nautilus();
await db.connect();
try {
  const keys = ['constructor', 'toString', 'isPrototypeOf', 'valueOf', 'hasOwnProperty', '__proto__'];
  await db.$executeRawUnsafe('CREATE TABLE "Sample" (id INTEGER PRIMARY KEY, '
    + keys.map(key => `"${key}" TEXT NOT NULL`).join(', ') + ')');
  const data = Object.fromEntries([['id', 1], ...keys.map(key => [key, `value for ${key}`])]);
  const row = await db.sample.create({data});
  assert.deepEqual(row, data);
  for (const key of keys) {
    assert.deepEqual(await db.sample.findMany({where: {[key]: data[key]}}), [data]);
  }
  const updated = await db.sample.update({where: {id: 1}, data: {['__proto__']: 'updated'}});
  assert.equal(updated[0].__proto__, 'updated');
} finally {
  await db.disconnect();
}
console.log('object_fields=ok');
"#,
        ),
        "JavaScript object keys as fields",
    ) else {
        return;
    };
    assert_eq!(values.get("object_fields").map(String::as_str), Some("ok"));
}

#[test]
fn generated_js_bigint_declarations_compile() {
    let Some(dependencies) = typescript_dependencies() else {
        return;
    };
    check_typescript_consumer(
        &dependencies,
        &validate(BIGINT_MODEL),
        r#"
import { Nautilus, type LedgerModel } from './jsclient/index.js';
const db = new Nautilus();
async function copy(row: LedgerModel) {
    const id: number | bigint = row.id;
    const samples: (number | bigint)[] = row.samples;
    await db.ledger.create({ data: { id, label: row.label, samples, payload: { id } } });
    await db.ledger.findMany({ where: { id: { gt: 9007199254740992n } } });
}
"#,
        "generated BigInt declarations",
    );
}

/// [`generated_python_create_many`] through `createManySkipDuplicates` of the
/// Java client, with and without `omit`.
#[test]
fn generated_java_create_many() {
    let Some(values) = run_generated_java(
        CREATE_MANY_MODELS,
        (
            "CreateManyE2e",
            include_str!("fixtures/stream_runtime_e2e/CreateManyE2e.java.tpl"),
        ),
        "java createMany e2e",
    ) else {
        return;
    };
    assert_eq!(values.get("create_many").map(String::as_str), Some("ok"));
}

/// The model of the raw SQL runners, which create its table themselves.
const RAW_SQL_MODELS: &str = r#"
model Event {
  id      Int            @id
  name    String         @unique
  at      DateTime
  day     Date
  amount  Decimal(10, 2)
  payload Bytes
  ref     Uuid
  big     BigInt
  @@map("__TABLE__")
}
"#;

/// A table name no earlier run of a PostgreSQL test left behind.
fn fresh_table(prefix: &str) -> String {
    format!(
        "{prefix}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}

/// A raw SQL runner for `provider`, on the table `table`.
fn raw_sql_runner(source: &str, provider: &str, table: &str) -> String {
    source
        .replace("__PROVIDER__", provider)
        .replace("__TABLE__", table)
}

fn python_raw_sql_schema(provider: &str, table: &str) -> String {
    format!(
        r#"
datasource db {{ provider = "{provider}" url = env("DATABASE_URL") }}
generator client {{ provider = "nautilus-client-py" interface = "async" output = "./pyclient" }}
{}"#,
        RAW_SQL_MODELS.replace("__TABLE__", table)
    )
}

/// `query_raw` and `execute_raw` of the Python client: the database's own
/// placeholders with each value bound as its type, `Sql` pieces with `join`
/// and `raw`, matching what the client wrote, a transaction that rolls back,
/// t-strings on Python 3.14, and the calls it refuses.
#[test]
fn generated_python_raw_sql() {
    let runner = raw_sql_runner(
        include_str!("fixtures/stream_runtime_e2e/run_python_raw_sql.py"),
        "sqlite",
        "events",
    );
    let Some(values) = run_generated_python(
        &python_raw_sql_schema("sqlite", "events"),
        "raw_sql.sqlite",
        ("run_python_raw_sql.py", &runner),
        "Python raw SQL",
    ) else {
        return;
    };
    assert_eq!(values.get("raw_sql").map(String::as_str), Some("ok"));
}

/// [`generated_python_raw_sql`] on PostgreSQL, where a parameter bound as text
/// would not compare with a timestamp, date, numeric, bytea or uuid column.
#[test]
#[ignore = "requires PostgreSQL and Pydantic; set NAUTILUS_TEST_POSTGRES_URL"]
fn generated_python_postgres_raw_sql() {
    let database = env::var("NAUTILUS_TEST_POSTGRES_URL").expect("PostgreSQL test URL");
    let table = fresh_table("raw_py");
    let runner = raw_sql_runner(
        include_str!("fixtures/stream_runtime_e2e/run_python_raw_sql.py"),
        "postgresql",
        &table,
    );
    let values = run_generated_python(
        &python_raw_sql_schema("postgresql", &table),
        &database,
        ("run_python_raw_sql.py", &runner),
        "Python PostgreSQL raw SQL",
    )
    .expect("Python prerequisites");
    assert_eq!(values.get("raw_sql").map(String::as_str), Some("ok"));
}

/// The raw SQL of the JavaScript client: `$queryRaw` and `$executeRaw` as
/// tagged templates with `sql`, `join` and `raw`, the `Unsafe` forms with the
/// database's placeholders, a transaction, and the calls they refuse.
#[test]
fn generated_js_raw_sql() {
    let runner = raw_sql_runner(
        include_str!("fixtures/stream_runtime_e2e/run_js_raw_sql.mjs"),
        "sqlite",
        "events",
    );
    let Some(values) = run_generated_js(
        &RAW_SQL_MODELS.replace("__TABLE__", "events"),
        ("run_js_raw_sql.mjs", &runner),
        "JavaScript raw SQL",
    ) else {
        return;
    };
    assert_eq!(values.get("raw_sql").map(String::as_str), Some("ok"));
}

/// The TypeScript types of the raw SQL methods: tagged templates and `Sql`
/// for the safe forms, a string for the `Unsafe` ones, a typed row, a count,
/// and the same methods on a transaction's client.
#[test]
fn generated_js_raw_sql_compiles() {
    let Some(dependencies) = typescript_dependencies() else {
        return;
    };
    let schema = format!(
        "datasource db {{ provider = \"sqlite\" url = env(\"DATABASE_URL\") }}\n{}",
        RAW_SQL_MODELS.replace("__TABLE__", "events")
    );
    check_typescript_consumer(
        &dependencies,
        &validate(&schema),
        include_str!("fixtures/stream_runtime_e2e/js_raw_sql_consumer.ts"),
        "generated TypeScript raw SQL",
    );
}

/// [`generated_js_raw_sql`] on PostgreSQL.
#[test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
fn generated_js_postgres_raw_sql() {
    let database = env::var("NAUTILUS_TEST_POSTGRES_URL").expect("PostgreSQL test URL");
    let table = fresh_table("raw_js");
    let runner = raw_sql_runner(
        include_str!("fixtures/stream_runtime_e2e/run_js_raw_sql.mjs"),
        "postgresql",
        &table,
    );
    let Some(values) = run_generated_js_on(
        Some(&database),
        &RAW_SQL_MODELS.replace("__TABLE__", &table),
        ("run_js_raw_sql.mjs", &runner),
        "JavaScript PostgreSQL raw SQL",
    ) else {
        return;
    };
    assert_eq!(values.get("raw_sql").map(String::as_str), Some("ok"));
}

/// `queryRaw` and `executeRaw` of the Java client, on the client and on a
/// transaction, with `java.time`, `BigDecimal`, `UUID` and `byte[]` values.
#[test]
fn generated_java_raw_sql() {
    let runner = raw_sql_runner(
        include_str!("fixtures/stream_runtime_e2e/RawSqlE2e.java.tpl"),
        "sqlite",
        "events",
    );
    let Some(values) = run_generated_java(
        &RAW_SQL_MODELS.replace("__TABLE__", "events"),
        ("RawSqlE2e", &runner),
        "java raw SQL e2e",
    ) else {
        return;
    };
    assert_eq!(values.get("raw_sql").map(String::as_str), Some("ok"));
}

/// [`generated_java_raw_sql`] on PostgreSQL.
#[test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
fn generated_java_postgres_raw_sql() {
    let database = env::var("NAUTILUS_TEST_POSTGRES_URL").expect("PostgreSQL test URL");
    let table = fresh_table("raw_java");
    let runner = raw_sql_runner(
        include_str!("fixtures/stream_runtime_e2e/RawSqlE2e.java.tpl"),
        "postgresql",
        &table,
    );
    let Some(values) = run_generated_java_on(
        Some(&database),
        &RAW_SQL_MODELS
            .replace("__TABLE__", &table)
            .replace("Decimal(10, 2)", "Decimal(38, 18)"),
        ("RawSqlE2e", &runner),
        "java PostgreSQL raw SQL e2e",
    ) else {
        return;
    };
    assert_eq!(values.get("raw_sql").map(String::as_str), Some("ok"));
}

const QUERY_EVENT_MODELS: &str = r#"
model Account {
  id    Int    @id @default(autoincrement())
  email String @unique
  score Int    @default(7)
  @@map("accounts")
}
"#;

fn python_query_events_schema(interface: &str) -> String {
    format!(
        r#"
datasource db {{ provider = "sqlite" url = env("DATABASE_URL") }}
generator client {{ provider = "nautilus-client-py" interface = "{interface}" output = "./pyclient" }}
{QUERY_EVENT_MODELS}"#
    )
}

#[test]
fn generated_python_restarts_engine() {
    let Some(python) = env::var("NAUTILUS_PYTHON")
        .ok()
        .or_else(|| python_executable().map(str::to_string))
    else {
        return;
    };
    let runner = (
        "run_python_engine_restart.py",
        include_str!("fixtures/stream_runtime_e2e/run_python_engine_restart.py"),
    );
    for interface in ["async", "sync"] {
        let values = run_generated_python_with(
            &python,
            &python_query_events_schema(interface),
            "engine_restart.sqlite",
            runner,
            "Python engine restart",
            true,
            &[&[interface]],
        );
        assert_eq!(values[0]["engine_restart"], "ok");
    }

    let (_listener, url) = stalled_postgres();
    let schema = python_query_events_schema("async").replace("\"sqlite\"", "\"postgresql\"");
    let values = run_generated_python_with(
        &python,
        &schema,
        &url,
        runner,
        "Python engine startup timeout",
        true,
        &[&["timeout"]],
    );
    assert_eq!(values[0]["engine_restart"], "ok");
}

// The OS accepts connections, but nothing sends a PostgreSQL startup reply.
fn stalled_postgres() -> (TcpListener, String) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let url = format!("postgresql://user@{address}/test?ssl-mode=disable");
    (listener, url)
}

#[test]
fn generated_js_restarts_engine() {
    let name = "run_js_engine_restart.mjs";
    let runner = include_str!("fixtures/stream_runtime_e2e/run_js_engine_restart.mjs");
    let Some(values) = run_generated_js(QUERY_EVENT_MODELS, (name, runner), "JS engine restart")
    else {
        return;
    };
    assert_eq!(values["engine_restart"], "ok");

    let (_listener, url) = stalled_postgres();
    let timeout_runner = format!("process.env.NAUTILUS_TEST_STARTUP_TIMEOUT = '1';\n{runner}");
    let values = run_generated_js_on(
        Some(&url),
        QUERY_EVENT_MODELS,
        (name, &timeout_runner),
        "JS engine startup timeout",
    )
    .unwrap();
    assert_eq!(values["engine_restart"], "ok");
}

#[test]
fn generated_java_restarts_engine() {
    let runner = (
        "EngineRestartE2e",
        include_str!("fixtures/stream_runtime_e2e/EngineRestartE2e.java.tpl"),
    );
    let Some(values) = run_generated_java(QUERY_EVENT_MODELS, runner, "Java engine restart") else {
        return;
    };
    assert_eq!(values["engine_restart"], "ok");

    let (_listener, url) = stalled_postgres();
    let values = run_generated_java_with(
        Some(&url),
        QUERY_EVENT_MODELS,
        runner,
        "Java engine startup timeout",
        &JavaRun {
            interface: "sync",
            sources: &[],
            env: &[("NAUTILUS_TEST_STARTUP_TIMEOUT", "1".into())],
        },
    )
    .unwrap();
    assert_eq!(values["engine_restart"], "ok");
}

/// `on_query` of the async Python client: a listener registered before
/// connecting, a coroutine one and one that raises, failed statements and a
/// transaction's, the switch turned off and on while connected, and the
/// `traceparent` of the active span reaching the spans the engine exports to a
/// local collector.
#[test]
fn generated_python_query_events() {
    let Some(values) = run_generated_python(
        &python_query_events_schema("async"),
        "query_events.sqlite",
        (
            "run_python_query_events.py",
            include_str!("fixtures/stream_runtime_e2e/run_python_query_events.py"),
        ),
        "Python query events",
    ) else {
        return;
    };
    assert_eq!(values.get("query_events").map(String::as_str), Some("ok"));
}

/// [`generated_python_query_events`] with the sync interface, whose listeners
/// run on the background loop's thread.
#[test]
fn generated_python_sync_query_events() {
    let Some(python) = env::var("NAUTILUS_PYTHON")
        .ok()
        .or_else(|| python_executable().map(str::to_string))
    else {
        return;
    };
    let runs = run_generated_python_with(
        &python,
        &python_query_events_schema("sync"),
        "query_events.sqlite",
        (
            "run_python_query_events.py",
            include_str!("fixtures/stream_runtime_e2e/run_python_query_events.py"),
        ),
        "Python sync query events",
        true,
        &[&["sync"]],
    );
    assert_eq!(runs[0].get("query_events").map(String::as_str), Some("ok"));
}

/// The module-level `on_query` of the Python package: registered before any
/// client exists, it gets the statements of every client with the client that
/// ran them; registered or removed later, it switches the events of the
/// clients already connected, except where a client keeps a listener of its
/// own; a client that reconnects turns them on again. Then the same from the
/// sync interface's calling thread.
#[test]
fn generated_python_process_query_events() {
    let Some(python) = env::var("NAUTILUS_PYTHON")
        .ok()
        .or_else(|| python_executable().map(str::to_string))
    else {
        return;
    };
    for interface in ["async", "sync"] {
        let runs = run_generated_python_with(
            &python,
            &python_query_events_schema(interface),
            "process_query_events.sqlite",
            (
                "run_python_process_query_events.py",
                include_str!("fixtures/stream_runtime_e2e/run_python_process_query_events.py"),
            ),
            &format!("Python {interface} process query listeners"),
            true,
            &[&[interface]],
        );
        assert_eq!(
            runs[0].get("process_query_events").map(String::as_str),
            Some("ok")
        );
    }
}

/// [`generated_python_query_events`] through `$on('query', ...)` of the
/// JavaScript client, with `@opentelemetry/api` standing in for the trace
/// context.
#[test]
fn generated_js_query_events() {
    let Some(values) = run_generated_js(
        QUERY_EVENT_MODELS,
        (
            "run_js_query_events.mjs",
            include_str!("fixtures/stream_runtime_e2e/run_js_query_events.mjs"),
        ),
        "JavaScript query events",
    ) else {
        return;
    };
    assert_eq!(values.get("query_events").map(String::as_str), Some("ok"));
}

/// The TypeScript types of `$on('query', ...)`: the event's fields, the
/// function that removes a listener, and the calls they refuse.
#[test]
fn generated_js_query_events_compile() {
    let Some(dependencies) = typescript_dependencies() else {
        return;
    };
    let schema = format!(
        "datasource db {{ provider = \"sqlite\" url = env(\"DATABASE_URL\") }}\n{QUERY_EVENT_MODELS}"
    );
    check_typescript_consumer(
        &dependencies,
        &validate(&schema),
        include_str!("fixtures/stream_runtime_e2e/js_query_events_consumer.ts"),
        "generated TypeScript query events",
    );
}

/// A stand-in for `io.opentelemetry.api.trace`: the members the Java client
/// reads through reflection, with the active span in a thread local.
const FAKE_OPENTELEMETRY_API: &[(&str, &str)] = &[
    (
        "io/opentelemetry/api/trace/Span.java",
        r#"package io.opentelemetry.api.trace;

public interface Span {
    ThreadLocal<Span> ACTIVE = new ThreadLocal<>();

    static Span current() {
        Span span = ACTIVE.get();
        return span != null ? span : () -> SpanContext.INVALID;
    }

    SpanContext getSpanContext();
}
"#,
    ),
    (
        "io/opentelemetry/api/trace/SpanContext.java",
        r#"package io.opentelemetry.api.trace;

public interface SpanContext {
    SpanContext INVALID = of("00000000000000000000000000000000", "0000000000000000", "");

    static SpanContext of(String traceId, String spanId, String state) {
        return new SpanContext() {
            public boolean isValid() { return !traceId.startsWith("0000"); }
            public String getTraceId() { return traceId; }
            public String getSpanId() { return spanId; }
            public TraceFlags getTraceFlags() { return () -> "01"; }
            public TraceState getTraceState() {
                return action -> {
                    if (!state.isEmpty()) {
                        String[] member = state.split("=");
                        action.accept(member[0], member[1]);
                    }
                };
            }
        };
    }

    boolean isValid();
    String getTraceId();
    String getSpanId();
    TraceFlags getTraceFlags();
    TraceState getTraceState();
}
"#,
    ),
    (
        "io/opentelemetry/api/trace/TraceFlags.java",
        "package io.opentelemetry.api.trace;\n\npublic interface TraceFlags {\n    String asHex();\n}\n",
    ),
    (
        "io/opentelemetry/api/trace/TraceState.java",
        "package io.opentelemetry.api.trace;\n\npublic interface TraceState {\n    void forEach(java.util.function.BiConsumer<String, String> consumer);\n}\n",
    ),
];

/// An OTLP collector on a local port that keeps the body of every request.
type CollectedBodies = std::sync::Arc<std::sync::Mutex<Vec<Vec<u8>>>>;

fn start_collector() -> (u16, CollectedBodies) {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let bodies = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = std::sync::Arc::clone(&bodies);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let sink = std::sync::Arc::clone(&sink);
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    let mut length = 0;
                    loop {
                        let mut header = String::new();
                        reader.read_line(&mut header).unwrap();
                        let header = header.trim_end();
                        if header.is_empty() {
                            break;
                        }
                        if let Some((name, value)) = header.split_once(':')
                            && name.eq_ignore_ascii_case("content-length")
                        {
                            length = value.trim().parse().unwrap();
                        }
                    }
                    let mut body = vec![0; length];
                    reader.read_exact(&mut body).unwrap();
                    sink.lock().unwrap().push(body);
                    stream
                        .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n")
                        .unwrap();
                }
            });
        }
    });
    (port, bodies)
}

fn hex_bytes(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

/// [`generated_python_query_events`] through `onQuery` of the async Java
/// client, whose executor carries the caller's span to the request: an async
/// call and a sync one each continue their own trace.
#[test]
fn generated_java_query_events() {
    const ASYNC_TRACE: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
    const SYNC_TRACE: &str = "5bf92f3577b34da6a3ce929d0e0e4737";
    let (port, bodies) = start_collector();
    let env = [
        (
            "OTEL_EXPORTER_OTLP_ENDPOINT",
            format!("http://127.0.0.1:{port}"),
        ),
        ("OTEL_SDK_DISABLED", "false".to_string()),
        ("OTEL_TRACES_EXPORTER", "otlp".to_string()),
        ("OTEL_EXPORTER_OTLP_PROTOCOL", "http/protobuf".to_string()),
        ("ASYNC_TRACE_ID", ASYNC_TRACE.to_string()),
        ("SYNC_TRACE_ID", SYNC_TRACE.to_string()),
    ];
    let Some(values) = run_generated_java_with(
        None,
        QUERY_EVENT_MODELS,
        (
            "QueryEventsE2e",
            include_str!("fixtures/stream_runtime_e2e/QueryEventsE2e.java.tpl"),
        ),
        "java query events e2e",
        &JavaRun {
            interface: "async",
            sources: FAKE_OPENTELEMETRY_API,
            env: &env,
        },
    ) else {
        return;
    };
    assert_eq!(values.get("query_events").map(String::as_str), Some("ok"));

    let bodies = bodies.lock().unwrap();
    let parent = hex_bytes("00f067aa0ba902b7");
    let contains = |body: &[u8], part: &[u8]| body.windows(part.len()).any(|window| window == part);
    for trace in [ASYNC_TRACE, SYNC_TRACE] {
        assert!(
            bodies
                .iter()
                .any(|body| contains(body, &hex_bytes(trace)) && contains(body, &parent)),
            "no exported span continues trace {trace}"
        );
    }
    assert!(bodies.iter().any(|body| contains(body, b"vendor=1")));
}

/// The `@OnQuery` methods [`generated_java_on_query`] scans: a static one, an
/// instance one and one that throws a checked exception.
const ON_QUERY_LISTENERS: &[(&str, &str)] = &[
    (
        "com/acme/db/e2e/listeners/QueryLog.java",
        r#"package com.acme.db.e2e.listeners;

import com.acme.db.client.QueryEvent;
import com.acme.db.events.OnQuery;
import java.util.List;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.atomic.AtomicInteger;

public final class QueryLog {
    public static final List<String> STATIC = new CopyOnWriteArrayList<>();
    public static final List<String> INSTANCE = new CopyOnWriteArrayList<>();
    public static final AtomicInteger FAILED = new AtomicInteger();

    @OnQuery
    static void record(QueryEvent event) {
        STATIC.add(event.operation());
    }

    @OnQuery
    public void recordToo(QueryEvent event) {
        INSTANCE.add(event.operation());
    }

    @OnQuery
    public static void fail(QueryEvent event) throws Exception {
        if (FAILED.getAndIncrement() == 0) {
            throw new Exception("a listener that fails");
        }
    }
}
"#,
    ),
    (
        "com/acme/db/e2e/wrong/WrongListener.java",
        r#"package com.acme.db.e2e.wrong;

import com.acme.db.events.OnQuery;

public final class WrongListener {
    @OnQuery
    public static void log(String sql) {
    }
}
"#,
    ),
];

/// `@OnQuery` methods of a package in `eventPackages`: they turn the events on
/// from the connection, stay registered when the client's own listeners are
/// removed, and only for the clients that scan them; a method with another
/// argument fails the client's construction.
#[test]
fn generated_java_on_query() {
    let Some(values) = run_generated_java_with(
        None,
        QUERY_EVENT_MODELS,
        (
            "OnQueryE2e",
            include_str!("fixtures/stream_runtime_e2e/OnQueryE2e.java.tpl"),
        ),
        "java @OnQuery e2e",
        &JavaRun {
            interface: "sync",
            sources: ON_QUERY_LISTENERS,
            env: &[],
        },
    ) else {
        return;
    };
    assert_eq!(values.get("on_query").map(String::as_str), Some("ok"));
}
