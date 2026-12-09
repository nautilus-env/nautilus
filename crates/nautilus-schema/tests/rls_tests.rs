//! `@@rls`: PostgreSQL row-level security of a model's table.

use nautilus_schema::ir::RowLevelSecurity;
use nautilus_schema::{completion, format_schema, hover, validate_schema_source};

const POSTGRES: &str = r#"datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
}
"#;

fn with_model(attribute: &str) -> String {
    format!(
        r#"{POSTGRES}
model Post {{
  id Int @id
  {attribute}
}}
"#
    )
}

fn rls_of(attribute: &str) -> Option<RowLevelSecurity> {
    let source = with_model(attribute);
    let ir = validate_schema_source(&source)
        .unwrap_or_else(|e| panic!("{attribute}: {e}"))
        .ir;
    ir.get_model("Post").unwrap().rls
}

fn error_of(source: &str) -> String {
    validate_schema_source(source).unwrap_err().to_string()
}

fn on(force: bool) -> Option<RowLevelSecurity> {
    Some(RowLevelSecurity {
        enabled: true,
        force,
    })
}

#[test]
fn the_attribute_sets_both_flags() {
    assert_eq!(rls_of(""), None);
    assert_eq!(rls_of("@@rls"), on(false));
    assert_eq!(rls_of("@@rls(true)"), on(false));
    assert_eq!(rls_of("@@rls(force: false)"), on(false));
    assert_eq!(rls_of("@@rls(force: true)"), on(true));
    assert_eq!(rls_of("@@rls(true, force: true)"), on(true));
    assert_eq!(rls_of("@@rls(\n    force: true,\n  )"), on(true));
    assert_eq!(rls_of("@@rls(false)"), Some(RowLevelSecurity::default()));
    assert_eq!(
        rls_of("@@rls(false, force: false)"),
        Some(RowLevelSecurity::default())
    );
}

#[test]
fn malformed_arguments_are_parse_errors() {
    for (attribute, expected) in [
        ("@@rls()", "@@rls() needs an argument"),
        ("@@rls(force: true, false)", "written before `force:`"),
        ("@@rls(true, false)", "written before `force:`"),
        ("@@rls(owner: true)", "Unknown @@rls argument: 'owner'"),
        (
            "@@rls(force: true, force: false)",
            "Duplicate @@rls argument 'force'",
        ),
        ("@@rls(force: Yes)", "`force:` must be true or false"),
    ] {
        let error = error_of(&with_model(attribute));
        assert!(error.contains(expected), "{attribute}: {error}");
    }
}

#[test]
fn rls_is_postgres_only() {
    for provider in ["mysql", "sqlite"] {
        let source = format!(
            r#"datasource db {{
  provider = "{provider}"
  url      = env("DATABASE_URL")
}}

model Post {{
  id Int @id
  @@rls
}}
"#
        );
        let error = error_of(&source);
        assert!(
            error.contains(&format!(
                "@@rls is not supported by provider '{provider}' (supported by: PostgreSQL)"
            )),
            "{error}"
        );
    }
}

#[test]
fn rls_needs_a_table_nautilus_manages() {
    let view = format!(
        r#"{POSTGRES}
view Report {{
  id Int @unique
  @@rls
}}
"#
    );
    assert!(
        error_of(&view)
            .contains("View 'Report' cannot declare @@rls: Nautilus never manages a view"),
        "{}",
        error_of(&view)
    );

    for attribute in ["@@external", "@@ignore"] {
        let source = with_model(&format!("{attribute}\n  @@rls"));
        let error = error_of(&source);
        assert!(
            error.contains(&format!(
                "Model 'Post' cannot declare @@rls: it is {attribute}"
            )),
            "{error}"
        );
    }

    let composite = format!(
        r#"{POSTGRES}
type Address {{
  street String
  @@rls
}}
"#
    );
    assert!(
        error_of(&composite).contains("@@rls is not allowed on a composite type"),
        "{}",
        error_of(&composite)
    );
}

#[test]
fn contradictory_or_repeated_rls_is_rejected() {
    let error = error_of(&with_model("@@rls(false, force: true)"));
    assert!(
        error.contains("@@rls(false, force: true) on model 'Post'"),
        "{error}"
    );

    let error = error_of(&with_model("@@rls\n  @@rls(false)"));
    assert!(
        error.contains("Model 'Post' declares @@rls more than once"),
        "{error}"
    );
}

#[test]
fn join_tables_of_implicit_many_to_many_take_no_rls() {
    let source = format!(
        r#"{POSTGRES}
model Tag {{
  id    Int    @id
  posts Post[]
  @@rls
}}

model Post {{
  id   Int   @id
  tags Tag[]
  @@rls(force: true)
}}
"#
    );
    let ir = validate_schema_source(&source).unwrap().ir;
    let join = ir
        .models
        .values()
        .find(|model| model.is_join_table)
        .expect("join table");
    assert_eq!(join.rls, None);
}

#[test]
fn the_formatter_writes_the_shortest_form() {
    for (written, formatted) in [
        ("@@rls", "@@rls"),
        ("@@rls(true)", "@@rls"),
        ("@@rls(force: false)", "@@rls"),
        ("@@rls(true, force: true)", "@@rls(force: true)"),
        ("@@rls( force : true )", "@@rls(force: true)"),
        ("@@rls(false)", "@@rls(false)"),
        ("@@rls(false, force: false)", "@@rls(false)"),
    ] {
        let source = with_model(written);
        let outcome = validate_schema_source(&source).unwrap();
        let output = format_schema(&outcome.ast, &source);
        assert!(
            output.contains(&format!("  {formatted}\n")),
            "{written}:\n{output}"
        );
        let again = validate_schema_source(&output).unwrap();
        assert_eq!(format_schema(&again.ast, &output), output);
    }
}

#[test]
fn completion_and_hover_know_rls() {
    let src = "model User {\n  id Int @id\n  @@\n}";
    let offset = src.find("@@").unwrap() + 2;
    let labels: Vec<String> = completion(src, offset)
        .into_iter()
        .map(|item| item.label)
        .collect();
    assert!(labels.iter().any(|label| label == "rls"), "{labels:?}");

    let src = "model User {\n  id Int @id\n  @@rls()\n}";
    let offset = src.find("@@rls(").unwrap() + "@@rls(".len();
    let labels: Vec<String> = completion(src, offset)
        .into_iter()
        .map(|item| item.label)
        .collect();
    assert!(labels.iter().any(|label| label == "false"), "{labels:?}");
    assert!(
        labels.iter().any(|label| label == "force: true"),
        "{labels:?}"
    );

    let src = "model User {\n  id Int @id\n  @@rls(false, )\n}";
    let offset = src.find(", )").unwrap() + 2;
    let labels: Vec<String> = completion(src, offset)
        .into_iter()
        .map(|item| item.label)
        .collect();
    assert_eq!(labels, ["force: true"]);

    let source = with_model("@@rls(force: true)");
    let offset = source.find("@@rls").unwrap() + 3;
    let info = hover(&source, offset).expect("hover on @@rls");
    assert!(info.content.contains("**@@rls**"), "{}", info.content);
    assert!(
        info.content.contains("FORCE ROW LEVEL SECURITY"),
        "{}",
        info.content
    );
}

#[test]
fn hover_on_the_model_shows_its_rls() {
    let source = with_model("@@rls(force: true)");
    let offset = source.find("Post").unwrap() + 1;
    let info = hover(&source, offset).expect("hover on the model");
    assert!(
        info.content.contains("_@@rls(force: true)_"),
        "{}",
        info.content
    );
}
