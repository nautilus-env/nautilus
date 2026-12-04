//! Integration tests for `writer.rs` — verifies that generated file trees are
//! created correctly on disk using a temporary directory.

use nautilus_codegen::{
    composite_type_gen::generate_all_composite_types,
    enum_gen::generate_all_enums,
    generator::generate_all_models,
    java::generate_java_client,
    python::{
        generate_all_python_models, generate_python_client, generate_python_enums,
        python_runtime_files,
    },
    writer::{write_java_code, write_python_code, write_rust_code},
};
use nautilus_schema::validate_schema_source;

mod common;

fn validate(source: &str) -> nautilus_schema::ir::SchemaIr {
    validate_schema_source(source)
        .expect("validation failed")
        .ir
}

#[test]
fn client_generation_rejects_ambiguous_field_names() {
    let schema = validate(&format!(
        r#"{JAVA_SCHEMA}
        model Doc {{ id Int @id  _id Int @unique  title String }}"#,
    ));
    for (language, error) in [
        ("Rust", generate_all_models(&schema, true).unwrap_err()),
        (
            "Python",
            generate_all_python_models(&schema, true, 3).unwrap_err(),
        ),
        (
            "Java",
            generate_java_client(&schema, "schema.nautilus", false).unwrap_err(),
        ),
    ] {
        let message = error.to_string();
        assert!(
            message.contains(language) && message.contains("Doc.id") && message.contains("Doc._id"),
            "{message}"
        );
    }
    assert!(nautilus_codegen::js::generate_all_js_models(&schema).is_ok());
}

const USER_POST_SCHEMA: &str = include_str!("fixtures/schemas/user_post.nautilus");
const USER_SCHEMA: &str = include_str!("fixtures/schemas/user.nautilus");

const ENUM_SCHEMA: &str = r#"
enum Status {
  ACTIVE
  INACTIVE
}

model User {
  id     Int    @id @default(autoincrement())
  status Status
}
"#;

const RELATION_SCHEMA: &str = r#"
model User {
  id    Int    @id @default(autoincrement())
  email String @unique @map("user_email")
  posts Post[]
}

model Post {
  id     Int    @id @default(autoincrement())
  title  String
  userId Int    @map("user_id")
  user   User   @relation(fields: [userId], references: [id])
}
"#;

const COMPOSITE_ENUM_SCHEMA: &str = r#"
type Address {
  street String
  city   String
}

enum Status {
  ACTIVE
  INACTIVE
}

model User {
  id      Int     @id @default(autoincrement())
  address Address?
  status  Status
}
"#;

const JAVA_SCHEMA: &str = r#"
generator client {
  provider    = "nautilus-client-java"
  output      = "./generated-java"
  package     = "com.acme.db"
  group_id    = "com.acme"
  artifact_id = "db-client"
}

enum Role {
  ADMIN
  MEMBER
}

model User {
  id   Int    @id @default(autoincrement())
  name String
  role Role
}
"#;

/// The default mode writes the crate's sources and a manifest meant for a
/// member of the workspace around it.
#[test]
fn test_write_rust_code_creates_model_and_lib_files() {
    let ir = validate(USER_SCHEMA);
    let models = generate_all_models(&ir, false).expect("models should generate");
    let tmp = tempfile::TempDir::new().expect("failed to create temp dir");
    let path = tmp.path().to_str().unwrap();

    write_rust_code(path, &models, None, None, &[], USER_SCHEMA, false)
        .expect("write_rust_code failed");

    assert!(
        tmp.path().join("src").join("lib.rs").exists(),
        "src/lib.rs not created"
    );
    assert!(
        tmp.path().join("src").join("user.rs").exists(),
        "src/user.rs not created"
    );
    assert!(
        tmp.path().join("src").join("runtime.rs").exists(),
        "src/runtime.rs not created"
    );
    assert!(
        tmp.path().join("src").join("events.rs").exists(),
        "src/events.rs not created"
    );
    let manifest =
        std::fs::read_to_string(tmp.path().join("Cargo.toml")).expect("Cargo.toml not created");
    assert!(
        !manifest.contains("[workspace]"),
        "a crate meant to join a workspace cannot be a workspace root:\n{manifest}"
    );
}

/// The manifest asks crates.io for every Nautilus crate at the generator's
/// version, so the client builds outside this repository; a standalone crate
/// is also a workspace root of its own.
#[test]
fn test_write_rust_code_manifest_depends_on_published_crates() {
    let ir = validate(USER_SCHEMA);
    let models = generate_all_models(&ir, false).expect("models should generate");
    let tmp = tempfile::TempDir::new().expect("failed to create temp dir");
    let path = tmp.path().to_str().unwrap();

    write_rust_code(path, &models, None, None, &[], USER_SCHEMA, true)
        .expect("write_rust_code (standalone) failed");

    let manifest: toml_edit::DocumentMut = std::fs::read_to_string(tmp.path().join("Cargo.toml"))
        .expect("Cargo.toml not created")
        .parse()
        .expect("the generated Cargo.toml is not valid TOML");
    assert_eq!(
        manifest["package"]["rust-version"].as_str(),
        Some(env!("CARGO_PKG_RUST_VERSION"))
    );
    assert_eq!(manifest["package"]["edition"].as_str(), Some("2024"));
    assert!(manifest["workspace"].is_table(), "{manifest}");

    let dependencies = manifest["dependencies"].as_table().unwrap();
    for (name, package) in [
        ("nautilus-core", "nautilus-orm-core"),
        ("nautilus-connector", "nautilus-orm-connector"),
        ("nautilus-dialect", "nautilus-orm-dialect"),
        ("nautilus-engine", "nautilus-orm-engine"),
        ("nautilus-protocol", "nautilus-orm-protocol"),
        ("nautilus-schema", "nautilus-orm-schema"),
    ] {
        let dependency = &dependencies[name];
        assert_eq!(dependency["package"].as_str(), Some(package), "{name}");
        assert_eq!(
            dependency["version"].as_str(),
            Some(env!("CARGO_PKG_VERSION")),
            "{name}"
        );
    }
    assert_eq!(
        dependencies["nautilus-events-macros"].as_str(),
        Some(env!("CARGO_PKG_VERSION"))
    );
    assert!(
        dependencies
            .iter()
            .all(|(_, dependency)| dependency.get("path").is_none()),
        "no dependency may point into the Nautilus repository:\n{manifest}"
    );
}

/// When enums are present an enums.rs file is written to src/.
#[test]
fn test_write_rust_code_writes_enums_file() {
    let ir = validate(ENUM_SCHEMA);
    let models = generate_all_models(&ir, false).expect("models should generate");
    let enums_code = Some(generate_all_enums(&ir.enums).expect("enums should generate"));
    let tmp = tempfile::TempDir::new().expect("failed to create temp dir");
    let path = tmp.path().to_str().unwrap();

    write_rust_code(path, &models, enums_code, None, &[], ENUM_SCHEMA, false)
        .expect("write_rust_code failed");

    assert!(
        tmp.path().join("src").join("enums.rs").exists(),
        "src/enums.rs not created"
    );
}

#[test]
fn test_write_rust_code_lib_rs_contains_template_exports() {
    let ir = validate(COMPOSITE_ENUM_SCHEMA);
    let models = generate_all_models(&ir, false).expect("models should generate");
    let enums_code = Some(generate_all_enums(&ir.enums).expect("enums should generate"));
    let composite_types_code =
        generate_all_composite_types(&ir).expect("composite types should generate");
    let tmp = tempfile::TempDir::new().expect("failed to create temp dir");
    let path = tmp.path().to_str().unwrap();

    write_rust_code(
        path,
        &models,
        enums_code,
        composite_types_code,
        &[],
        COMPOSITE_ENUM_SCHEMA,
        false,
    )
    .expect("write_rust_code failed");

    let lib_content =
        std::fs::read_to_string(tmp.path().join("src").join("lib.rs")).expect("missing lib.rs");

    assert!(
        lib_content.contains("pub(crate) const SCHEMA_SOURCE: &str = "),
        "lib.rs should contain the embedded schema source:\n{lib_content}"
    );
    assert!(
        lib_content.contains("pub mod types;"),
        "lib.rs should declare the composite types module:\n{lib_content}"
    );
    assert!(
        lib_content.contains("pub mod enums;"),
        "lib.rs should declare the enums module:\n{lib_content}"
    );
    assert!(
        lib_content.contains("pub mod user;"),
        "lib.rs should declare model modules:\n{lib_content}"
    );
    assert!(
        lib_content.contains("pub mod events;"),
        "lib.rs should declare the event runtime module:\n{lib_content}"
    );
    assert!(
        lib_content.contains("pub use types::*;"),
        "lib.rs should re-export composite types:\n{lib_content}"
    );
    assert!(
        lib_content.contains("pub use enums::*;"),
        "lib.rs should re-export enums:\n{lib_content}"
    );
    assert!(
        lib_content.contains("pub use nautilus_connector::ConnectorPoolOptions;"),
        "lib.rs should re-export ConnectorPoolOptions for runtime tuning:\n{lib_content}"
    );
    assert!(
        lib_content.contains("pub use runtime::{Client, EngineMode, ListUpdate, NumericUpdate};"),
        "lib.rs should re-export EngineMode, ListUpdate and NumericUpdate alongside Client:\n{lib_content}"
    );
    assert!(
        lib_content
            .contains("pub use runtime::nested::{ConnectOrCreate, NestedInput, NestedUpdate};"),
        "lib.rs should re-export the nested-write input types:\n{lib_content}"
    );
    assert!(
        lib_content
            .contains("pub use nautilus_connector::{execute_all, execute_one, execute_optional};"),
        "lib.rs should re-export execute helpers for generated fast paths:\n{lib_content}"
    );
    assert!(
        lib_content.contains("pub use user::*;"),
        "lib.rs should re-export models:\n{lib_content}"
    );
    assert!(
        lib_content.contains("pub use events::{")
            && lib_content.contains("CrudEventContext")
            && lib_content.contains("EventControl")
            && lib_content.contains("EventRegistry"),
        "lib.rs should re-export generated event runtime types:\n{lib_content}"
    );

    let types_idx = lib_content
        .find("pub mod types;")
        .expect("missing types module declaration");
    let enums_idx = lib_content
        .find("pub mod enums;")
        .expect("missing enums module declaration");
    let user_idx = lib_content
        .find("pub mod user;")
        .expect("missing user module declaration");
    assert!(
        types_idx < enums_idx && enums_idx < user_idx,
        "lib.rs module declarations should be ordered types -> enums -> models:\n{lib_content}"
    );
}

#[test]
fn test_write_rust_code_writes_event_runtime_and_client_hooks() {
    let ir = validate(USER_SCHEMA);
    let models = generate_all_models(&ir, false).expect("models should generate");
    let tmp = tempfile::TempDir::new().expect("failed to create temp dir");
    let path = tmp.path().to_str().unwrap();

    write_rust_code(path, &models, None, None, &[], USER_SCHEMA, false)
        .expect("write_rust_code failed");

    let events_content = std::fs::read_to_string(tmp.path().join("src").join("events.rs"))
        .expect("missing events.rs");
    let runtime_content = std::fs::read_to_string(tmp.path().join("src").join("runtime.rs"))
        .expect("missing runtime.rs");
    let user_content =
        std::fs::read_to_string(tmp.path().join("src").join("user.rs")).expect("missing user.rs");

    assert!(
        events_content.contains("pub enum EventPhase")
            && events_content.contains("pub enum EventControl<T>")
            && events_content.contains("pub struct CrudEventContext<TArgs, TResult>")
            && events_content.contains("pub struct EventRegistry")
            && events_content.contains("pub fn on_update_with_priority")
            && events_content.contains("pub fn on_update_many_with_priority")
            && events_content
                .contains("handlers.sort_by(|left, right| right.priority.cmp(&left.priority))")
            && events_content.contains("pub async fn run<C, T>")
            && events_content.contains("pub async fn run_with_crud_events<TArgs, TResult, F, Fut>")
            && events_content.contains("EventPhase::Before")
            && events_content.contains("EventPhase::After")
            && events_content.contains("EventPhase::Error"),
        "events.rs should expose the generated Rust event runtime:\n{events_content}"
    );
    assert!(
        runtime_content.contains("events: crate::EventRegistry")
            && runtime_content.contains("pub fn events(&self) -> &crate::EventRegistry")
            && runtime_content.contains("events: crate::EventRegistry::default()"),
        "runtime.rs should own and expose the generated event registry:\n{runtime_content}"
    );
    assert!(
        user_content.contains("pub type UserCreateEventContext")
            && user_content.contains("pub type UserUpdateEventContext")
            && user_content.contains("pub type UserUpdateManyEventContext")
            && user_content.contains("crate::events::run_with_crud_events(")
            && user_content.contains("crate::CrudOperation::Create,")
            && user_content.contains("crate::CrudOperation::Update,")
            && user_content.contains("crate::CrudOperation::UpdateMany,"),
        "generated Rust delegates should type and run CRUD event hooks:\n{user_content}"
    );
}

#[test]
fn test_write_rust_code_runtime_exposes_pool_options_for_embedded_and_direct_paths() {
    let ir = validate(USER_SCHEMA);
    let models = generate_all_models(&ir, false).expect("models should generate");
    let tmp = tempfile::TempDir::new().expect("failed to create temp dir");
    let path = tmp.path().to_str().unwrap();

    write_rust_code(path, &models, None, None, &[], USER_SCHEMA, false)
        .expect("write_rust_code failed");

    let runtime_content = std::fs::read_to_string(tmp.path().join("src").join("runtime.rs"))
        .expect("missing runtime.rs");

    assert!(
        runtime_content.contains("pub async fn postgres_with_options("),
        "runtime.rs should expose a Postgres constructor with pool options:\n{runtime_content}"
    );
    assert!(
        runtime_content.contains("pub async fn mysql_with_options("),
        "runtime.rs should expose a MySQL constructor with pool options:\n{runtime_content}"
    );
    assert!(
        runtime_content.contains("pub async fn sqlite_with_options("),
        "runtime.rs should expose a SQLite constructor with pool options:\n{runtime_content}"
    );
    assert!(
        runtime_content.contains("EngineState::new_with_pool_options("),
        "runtime.rs should propagate pool options into the embedded engine path:\n{runtime_content}"
    );
    assert!(
        runtime_content.contains("pool_options: ConnectorPoolOptions"),
        "runtime.rs should store pool options on the generated client:\n{runtime_content}"
    );
    assert!(
        runtime_content.contains("ConnectorPoolOptions::default()"),
        "runtime.rs should keep using ConnectorPoolOptions so statement-cache tuning stays available on generated clients:\n{runtime_content}"
    );
    assert!(
        runtime_content.contains("pub enum EngineMode"),
        "runtime.rs should expose EngineMode so callers can pick Auto/Always/Never:\n{runtime_content}"
    );
    assert!(
        runtime_content.contains("pub fn with_engine_mode"),
        "runtime.rs should let callers override EngineMode on generated clients:\n{runtime_content}"
    );
    assert!(
        runtime_content.contains("EngineMode::Auto"),
        "runtime.rs should default connector-backed generated clients to EngineMode::Auto:\n{runtime_content}"
    );
    assert!(
        runtime_content.contains("Operation::Read { needs_engine } => match self.engine_mode {")
            && runtime_content.contains("EngineMode::Auto => needs_engine,"),
        "runtime.rs should keep simple findMany/findFirst/findUnique queries on the direct path in EngineMode::Auto:\n{runtime_content}"
    );
    assert!(
        runtime_content.contains("fn uses_engine_for_simple_crud(self) -> bool")
            && runtime_content.contains("matches!(self, Self::Always)"),
        "runtime.rs should reserve embedded-engine mutations for EngineMode::Always so Auto stays on the direct CRUD path:\n{runtime_content}"
    );
    assert!(
        runtime_content.contains("Operation::NestedWrite | Operation::EngineOnly(_) => {")
            && runtime_content.contains("self.engine_mode.allows_engine()"),
        "runtime.rs should keep aggregate queries on the embedded-engine path whenever engine usage is allowed:\n{runtime_content}"
    );
    assert!(
        runtime_content.contains("fn prefers_engine(&self, operation: Operation) -> bool")
            && runtime_content.contains("async fn engine_route(")
            && !runtime_content.contains("should_try_engine_for"),
        "runtime.rs should decide the direct/engine route in one policy instead of a gate per call site:\n{runtime_content}"
    );
    assert!(
        runtime_content.contains(
            "count queries require the embedded engine path in the generated Rust client"
        ) && runtime_content
            .contains("deleteMany requires the embedded engine path in the generated Rust client"),
        "runtime.rs should own the requirement each engine-only operation reports:\n{runtime_content}"
    );
    assert!(
        runtime_content.contains("handlers::handle_find_many_typed")
            && runtime_content.contains("handlers::handle_find_unique_typed")
            && runtime_content.contains("handlers::handle_create_typed")
            && runtime_content.contains("handlers::handle_count_typed"),
        "runtime.rs should call typed embedded engine handlers directly for Rust in-process paths:\n{runtime_content}"
    );
    assert!(
        runtime_content
            .contains("static GENERATED_SCHEMA_IR: OnceLock<Arc<nautilus_schema::ir::SchemaIr>>")
            && runtime_content.contains("fn generated_schema_ir()")
            && runtime_content.contains("generated_schema_ir()?"),
        "runtime.rs should cache the validated embedded schema so repeated client construction avoids re-running schema validation:\n{runtime_content}"
    );
    assert!(
        !runtime_content.contains("row_from_wire_json"),
        "runtime.rs should no longer round-trip engine rows through JSON objects:\n{runtime_content}"
    );
    assert!(
        !runtime_content.contains("nautilus_protocol::RpcRequest"),
        "runtime.rs should no longer build JSON-RPC envelopes for typed embedded engine calls:\n{runtime_content}"
    );
}

#[test]
fn test_write_rust_code_auto_engine_mode_keeps_direct_and_engine_paths_separate() {
    let ir = validate(RELATION_SCHEMA);
    let models = generate_all_models(&ir, false).expect("models should generate");
    let tmp = tempfile::TempDir::new().expect("failed to create temp dir");
    let path = tmp.path().to_str().unwrap();

    write_rust_code(path, &models, None, None, &[], RELATION_SCHEMA, false)
        .expect("write_rust_code failed");

    let user_content =
        std::fs::read_to_string(tmp.path().join("src").join("user.rs")).expect("missing user.rs");

    assert!(
        user_content.contains("crate::runtime::EngineOnly::Include"),
        "generated delegates should keep include-heavy reads on the embedded engine path:\n{user_content}"
    );
    assert!(
        user_content.contains("crate::runtime::try_find_unique_via_engine::<_, User>("),
        "generated find_unique delegates should use the dedicated embedded engine fast path:\n{user_content}"
    );
    assert!(
        user_content.contains("crate::runtime::count_via_engine("),
        "generated delegates should keep count() on the embedded engine path:\n{user_content}"
    );
    assert!(
        user_content.contains("crate::runtime::group_by_rows_via_engine("),
        "generated delegates should keep group_by() on the embedded engine path:\n{user_content}"
    );
}

#[test]
fn test_write_rust_code_uses_execute_fast_paths_in_generated_queries() {
    let ir = validate(USER_SCHEMA);
    let models = generate_all_models(&ir, false).expect("models should generate");
    let tmp = tempfile::TempDir::new().expect("failed to create temp dir");
    let path = tmp.path().to_str().unwrap();

    write_rust_code(path, &models, None, None, &[], USER_SCHEMA, false)
        .expect("write_rust_code failed");

    let user_content =
        std::fs::read_to_string(tmp.path().join("src").join("user.rs")).expect("missing user.rs");

    assert!(
        user_content.contains("crate::execute_all("),
        "generated query builders should use execute_all fast paths when collecting rows:\n{user_content}"
    );
    assert!(
        user_content.contains("crate::execute_one("),
        "generated create builders should use execute_one for single-row mutations:\n{user_content}"
    );
    assert!(
        user_content.contains("crate::execute_optional("),
        "generated single-row read builders should use execute_optional when decoding optional rows:\n{user_content}"
    );
    assert!(
        user_content.contains("row.into_columns_iter().enumerate()"),
        "generated model decoders should consume projected rows positionally on the hot path:\n{user_content}"
    );
}

/// Multiple models each get their own snake_case .rs file.
#[test]
fn test_write_rust_code_multiple_models() {
    let ir = validate(USER_POST_SCHEMA);
    let models = generate_all_models(&ir, false).expect("models should generate");
    let tmp = tempfile::TempDir::new().expect("failed to create temp dir");
    let path = tmp.path().to_str().unwrap();

    write_rust_code(path, &models, None, None, &[], USER_POST_SCHEMA, false)
        .expect("write_rust_code failed");

    assert!(
        tmp.path().join("src").join("user.rs").exists(),
        "src/user.rs not created"
    );
    assert!(
        tmp.path().join("src").join("post.rs").exists(),
        "src/post.rs not created"
    );
}

/// Seed `crate_dir` with the workspace `Cargo.lock` before compiling it.
///
/// The generated client declares its own `[workspace]`, so cargo resolves it
/// from scratch. A fresh resolution fails whenever a version pinned in the
/// workspace lock has since been yanked from crates.io — a transitive
/// dependency the generated code never mentions is enough to break the test.
/// Starting from the workspace lock keeps these compile checks pinned to the
/// same dependency versions the rest of the workspace builds against.
fn seed_workspace_lockfile(crate_dir: &std::path::Path, workspace_root: &std::path::Path) {
    std::fs::copy(
        workspace_root.join("Cargo.lock"),
        crate_dir.join("Cargo.lock"),
    )
    .expect("failed to seed the generated crate with the workspace lockfile");
}

fn append_local_nautilus_patch(manifest_path: &std::path::Path, workspace_root: &std::path::Path) {
    let mut manifest = std::fs::read_to_string(manifest_path).expect("failed to read Cargo.toml");
    manifest.push_str(&common::local_nautilus_patch(workspace_root));
    std::fs::write(manifest_path, manifest).expect("failed to write Cargo.toml");
}

fn cargo_manifest_path(path: &std::path::Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// A standalone Rust client with relations and user-defined array elements builds as a crate.
#[test]
fn test_write_rust_code_standalone_generated_client_compiles() {
    let schema = format!(
        r#"
datasource db {{ provider = "postgresql" url = env("DATABASE_URL") }}
enum Role {{ Admin Member }}
type Address {{
  postalCity String @map("postal_city")
  role Role
}}
model Profile {{
  id Int @id
  roles Role[]
  addresses Address[]
}}
{RELATION_SCHEMA}
"#,
    );
    let ir = validate(&schema);
    let models = generate_all_models(&ir, false).expect("models should generate");
    let crate_dir = std::env::current_dir().expect("failed to get current directory");
    let workspace_root = crate_dir
        .parent()
        .and_then(|path| path.parent())
        .expect("codegen crate should live under workspace/crates")
        .to_path_buf();
    let tmp = tempfile::tempdir_in(&crate_dir).expect("failed to create temp dir");
    let path = tmp.path().to_str().unwrap();

    write_rust_code(
        path,
        &models,
        Some(generate_all_enums(&ir.enums).unwrap()),
        generate_all_composite_types(&ir).unwrap(),
        &[],
        &schema,
        true,
    )
    .expect("write_rust_code failed");
    let composite = std::fs::read_to_string(tmp.path().join("src/types.rs")).unwrap();
    assert!(composite.contains("serde(rename = \"postalCity\", alias = \"postal_city\")"));
    assert!(composite.contains("fn into_postgres_array(items: Vec<Self>)"));
    assert!(composite.contains("normalize_composite_value("));
    append_local_nautilus_patch(&tmp.path().join("Cargo.toml"), &workspace_root);
    seed_workspace_lockfile(tmp.path(), &workspace_root);

    let status = std::process::Command::new("cargo")
        .args(["check", "--quiet", "--offline", "--manifest-path"])
        .arg(tmp.path().join("Cargo.toml"))
        .env(
            "CARGO_TARGET_DIR",
            workspace_root.join("target/path-equivalence"),
        )
        .status()
        .expect("failed to run cargo check on generated client");

    assert!(
        status.success(),
        "cargo check failed for generated Rust client"
    );
}

#[test]
fn test_write_rust_code_standalone_event_macro_consumer_compiles() {
    let ir = validate(USER_SCHEMA);
    let models = generate_all_models(&ir, false).expect("models should generate");
    let crate_dir = std::env::current_dir().expect("failed to get current directory");
    let workspace_root = crate_dir
        .parent()
        .and_then(|path| path.parent())
        .expect("codegen crate should live under workspace/crates")
        .to_path_buf();
    let tmp = tempfile::tempdir_in(&workspace_root).expect("failed to create temp dir");
    let generated_dir = tmp.path().join("client");
    let consumer_dir = tmp.path().join("consumer");

    write_rust_code(
        generated_dir
            .to_str()
            .expect("generated path should be utf-8"),
        &models,
        None,
        None,
        &[],
        USER_SCHEMA,
        true,
    )
    .expect("write_rust_code failed");

    std::fs::create_dir_all(consumer_dir.join("src")).expect("failed to create consumer src");
    std::fs::write(
        consumer_dir.join("Cargo.toml"),
        format!(
            r#"[package]
name = "event-macro-consumer"
version = "0.1.0"
edition = "2021"

[workspace]

[dependencies]
db = {{ package = "nautilus-client", path = "{}" }}
nautilus-events-macros = "{}"
{}"#,
            cargo_manifest_path(&generated_dir),
            env!("CARGO_PKG_VERSION"),
            common::local_nautilus_patch(&workspace_root)
        ),
    )
    .expect("failed to write consumer Cargo.toml");
    std::fs::write(
        consumer_dir.join("src").join("main.rs"),
        r#"
use db::{
    Client, EventControl, User, UserCreateEventContext, UserUpdateEventContext,
    UserUpdateManyEventContext,
};
use nautilus_events_macros::events;

#[events(client_crate = db)]
mod app_events {
    use super::*;

    #[nautilus_events_macros::on_create(User)]
    async fn before_create(ctx: &mut UserCreateEventContext) {
        let _ = &ctx.args;
    }

    #[nautilus_events_macros::on_update(User, priority = 1)]
    async fn lower_priority_update(_ctx: &mut UserUpdateEventContext) {}

    #[nautilus_events_macros::on_update(User, priority = 2)]
    async fn stop_update(_ctx: &mut UserUpdateEventContext) -> EventControl<Vec<User>> {
        EventControl::StopPropagation(vec![])
    }

    #[nautilus_events_macros::on_update_many(User, phase = db::EventPhase::After)]
    async fn after_update_many(ctx: &mut UserUpdateManyEventContext) {
        let _ = ctx.result;
    }

    #[nautilus_events_macros::on_update_many(User)]
    async fn stop_update_many(_ctx: &mut UserUpdateManyEventContext) -> EventControl<u64> {
        EventControl::StopPropagation(0)
    }
}

pub fn install<E>(client: &Client<E>)
where
    E: db::Executor + 'static,
{
    app_events::register(client);
}

fn main() {}
"#,
    )
    .expect("failed to write consumer main.rs");
    seed_workspace_lockfile(&consumer_dir, &workspace_root);

    let status = std::process::Command::new("cargo")
        .args(["check", "--quiet", "--offline", "--manifest-path"])
        .arg(consumer_dir.join("Cargo.toml"))
        .status()
        .expect("failed to run cargo check on generated event macro consumer");

    assert!(
        status.success(),
        "cargo check failed for generated Rust event macro consumer"
    );
}

/// Verifies the expected Python package directory structure is created.
#[test]
fn test_write_python_code_creates_package_structure() {
    let ir = validate(USER_SCHEMA);
    let models = generate_all_python_models(&ir, false, 0).expect("models should generate");
    let enums_code = None;
    let client_code = Some(
        generate_python_client(&ir.models, "schema.nautilus", false)
            .expect("client should generate"),
    );
    let runtime_files = python_runtime_files();
    let tmp = tempfile::TempDir::new().expect("failed to create temp dir");
    let path = tmp.path().to_str().unwrap();

    write_python_code(
        path,
        &models,
        enums_code,
        None,
        &[],
        client_code,
        &runtime_files,
    )
    .expect("write_python_code failed");

    let root = tmp.path();
    assert!(root.join("__init__.py").exists(), "__init__.py missing");
    assert!(root.join("client.py").exists(), "client.py missing");
    assert!(root.join("py.typed").exists(), "py.typed missing");
    assert!(
        root.join("transaction.py").exists(),
        "transaction.py missing"
    );
    assert!(
        root.join("models").join("__init__.py").exists(),
        "models/__init__.py missing"
    );
    assert!(
        root.join("models").join("user.py").exists(),
        "models/user.py missing"
    );
    assert!(
        root.join("enums").join("__init__.py").exists(),
        "enums/__init__.py missing"
    );
    assert!(
        root.join("errors").join("__init__.py").exists(),
        "errors/__init__.py missing"
    );
    assert!(
        root.join("_internal").join("__init__.py").exists(),
        "_internal/__init__.py missing"
    );
}

/// When enums are present an enums.py file is written under enums/.
#[test]
fn test_write_python_code_with_enums() {
    let ir = validate(ENUM_SCHEMA);
    let models = generate_all_python_models(&ir, false, 0).expect("models should generate");
    let enums_code = Some(generate_python_enums(&ir.enums).expect("enums should generate"));
    let runtime_files = python_runtime_files();
    let tmp = tempfile::TempDir::new().expect("failed to create temp dir");
    let path = tmp.path().to_str().unwrap();

    write_python_code(path, &models, enums_code, None, &[], None, &runtime_files)
        .expect("write_python_code failed");

    assert!(
        tmp.path().join("enums").join("enums.py").exists(),
        "enums/enums.py missing"
    );
}

/// client.py is only created when a client_code is supplied (Some).
#[test]
fn test_write_python_code_without_client_no_client_py() {
    let ir = validate(USER_SCHEMA);
    let models = generate_all_python_models(&ir, false, 0).expect("models should generate");
    let runtime_files = python_runtime_files();
    let tmp = tempfile::TempDir::new().expect("failed to create temp dir");
    let path = tmp.path().to_str().unwrap();

    write_python_code(path, &models, None, None, &[], None, &runtime_files)
        .expect("write_python_code failed");

    assert!(
        !tmp.path().join("client.py").exists(),
        "client.py should not be created when client_code is None"
    );
}

#[test]
fn test_write_java_code_creates_maven_module_structure() {
    let ir = validate(JAVA_SCHEMA);
    let files =
        generate_java_client(&ir, "schema.nautilus", false).expect("generate_java_client failed");
    let tmp = tempfile::TempDir::new().expect("failed to create temp dir");
    let path = tmp.path().to_str().unwrap();

    write_java_code(path, &files).expect("write_java_code failed");

    let root = tmp.path();
    let package_root = root.join("src/main/java/com/acme/db");

    assert!(root.join("pom.xml").exists(), "pom.xml missing");
    assert!(
        package_root.join("client").join("Nautilus.java").exists(),
        "client/Nautilus.java missing"
    );
    assert!(
        package_root
            .join("client")
            .join("UserDelegate.java")
            .exists(),
        "client/UserDelegate.java missing"
    );
    assert!(
        package_root.join("model").join("User.java").exists(),
        "model/User.java missing"
    );
    assert!(
        package_root.join("enums").join("Role.java").exists(),
        "enums/Role.java missing"
    );
    assert!(
        package_root.join("dsl").join("UserDsl.java").exists(),
        "dsl/UserDsl.java missing"
    );
    assert!(
        package_root
            .join("internal")
            .join("GlobalNautilusRegistry.java")
            .exists(),
        "internal/GlobalNautilusRegistry.java missing"
    );

    let pom = std::fs::read_to_string(root.join("pom.xml")).expect("failed to read pom.xml");
    assert!(
        pom.contains("<maven.compiler.release>21</maven.compiler.release>"),
        "pom.xml should target Java 21:\n{pom}"
    );
    assert!(
        pom.contains("jackson-databind"),
        "pom.xml should include Jackson databind:\n{pom}"
    );
}

#[test]
fn a_failed_write_keeps_the_previously_generated_client() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let out = tmp.path().join("client");
    let path = out.to_string_lossy().to_string();

    write_java_code(
        &path,
        &[("src/Ok.java".to_string(), "class Ok {}".to_string())],
    )
    .expect("first generation");

    // `src/Ok.java` cannot be both a file and the parent directory of another,
    // so the second file fails after the first has been staged.
    let err = write_java_code(
        &path,
        &[
            ("src/Ok.java".to_string(), "class Broken {}".to_string()),
            (
                "src/Ok.java/Nested.java".to_string(),
                "class Nested {}".to_string(),
            ),
        ],
    )
    .expect_err("the conflicting layout must fail");
    assert!(format!("{err:#}").contains("src"), "{err:#}");

    assert_eq!(
        std::fs::read_to_string(out.join("src").join("Ok.java")).expect("previous client"),
        "class Ok {}",
        "a write that fails part-way must leave the published client alone"
    );
    assert!(!out.join("src").join("Ok.java").is_dir());
}

#[test]
fn generating_twice_removes_files_the_new_run_does_not_produce() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let out = tmp.path().join("client");
    let path = out.to_string_lossy().to_string();

    write_java_code(
        &path,
        &[("src/Gone.java".to_string(), "class Gone {}".to_string())],
    )
    .expect("first generation");

    write_java_code(
        &path,
        &[("src/Kept.java".to_string(), "class Kept {}".to_string())],
    )
    .expect("second generation");

    assert!(out.join("src").join("Kept.java").exists());
    assert!(
        !out.join("src").join("Gone.java").exists(),
        "the output directory belongs to the generator"
    );
}
