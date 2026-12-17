//! `@@trigger`: PostgreSQL triggers on a model's table.

use nautilus_schema::analysis::{Symbol, references, rename};
use nautilus_schema::ir::{
    TriggerEvent, TriggerFunctionIr, TriggerIr, TriggerLevel, TriggerTiming,
};
use nautilus_schema::{
    Severity, analyze, completion, format_schema, goto_definition, hover, validate_schema_source,
};

const POSTGRES: &str = r#"datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
}
"#;

const TOUCH: &str = r#"
#[language(plpgsql)]
function touch_updated_at() Trigger {
  """
  BEGIN
    NEW.updated_at := now();
    RETURN NEW;
  END;
  """
}
"#;

fn with_model(attributes: &str) -> String {
    format!(
        r#"{POSTGRES}
model Post {{
  id        Int      @id
  status    String
  updatedAt DateTime @map("updated_at")
  author    User     @relation(fields: [authorId], references: [id])
  authorId  Int
  {attributes}
}}

model User {{
  id    Int    @id
  posts Post[]
}}
{TOUCH}"#
    )
}

fn triggers_of(attributes: &str) -> Vec<TriggerIr> {
    let source = with_model(attributes);
    let ir = validate_schema_source(&source)
        .unwrap_or_else(|e| panic!("{attributes}: {e}"))
        .ir;
    ir.get_model("Post").unwrap().triggers.clone()
}

fn error_of(source: &str) -> String {
    validate_schema_source(source).unwrap_err().to_string()
}

fn warnings_of(source: &str) -> Vec<String> {
    analyze(source)
        .diagnostics
        .into_iter()
        .filter(|d| d.severity == Severity::Warning)
        .map(|d| d.message)
        .collect()
}

#[test]
fn the_ir_fills_in_the_defaults() {
    let triggers =
        triggers_of(r#"@@trigger("touch", before: [Update], execute: touch_updated_at)"#);
    assert_eq!(
        triggers,
        [TriggerIr {
            name: "touch".to_string(),
            timing: TriggerTiming::Before,
            events: vec![TriggerEvent::Update],
            columns: Vec::new(),
            level: TriggerLevel::Row,
            condition: None,
            function: TriggerFunctionIr {
                schema: None,
                name: "touch_updated_at".to_string(),
            },
            args: Vec::new(),
            enabled: true,
        }]
    );
}

#[test]
fn every_argument_reaches_the_ir() {
    let triggers = triggers_of(
        r#"@@trigger(
    "audit",
    after: [Delete, Update, Insert],
    of: [updatedAt, status, status],
    each: Row,
    when: "OLD.status IS DISTINCT FROM NEW.status",
    execute: "extensions.moddatetime",
    args: ["updated_at", "x"],
    enabled: false,
  )"#,
    );
    assert_eq!(
        triggers,
        [TriggerIr {
            name: "audit".to_string(),
            timing: TriggerTiming::After,
            events: vec![
                TriggerEvent::Insert,
                TriggerEvent::Update,
                TriggerEvent::Delete
            ],
            columns: vec!["updated_at".to_string(), "status".to_string()],
            level: TriggerLevel::Row,
            condition: Some("OLD.status IS DISTINCT FROM NEW.status".to_string()),
            function: TriggerFunctionIr {
                schema: Some("extensions".to_string()),
                name: "moddatetime".to_string(),
            },
            args: vec!["updated_at".to_string(), "x".to_string()],
            enabled: false,
        }]
    );

    let triggers =
        triggers_of(r#"@@trigger("wipe", after: [Truncate], each: Statement, execute: "log_it")"#);
    assert_eq!(triggers[0].level, TriggerLevel::Statement);
    assert_eq!(
        triggers[0].function,
        TriggerFunctionIr {
            schema: None,
            name: "log_it".to_string()
        }
    );
}

#[test]
fn a_declared_function_brings_its_schema() {
    let source = r#"datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
  schemas  = ["app"]
}

model Post {
  id Int @id
  @@schema("app")
  @@trigger("touch", before: [Update], execute: touch)
}

#[language(plpgsql)]
#[schema("app")]
function touch() Trigger {
  "BEGIN RETURN NEW; END;"
}
"#;
    let ir = validate_schema_source(source).unwrap().ir;
    assert_eq!(
        ir.get_model("Post").unwrap().triggers[0].function,
        TriggerFunctionIr {
            schema: Some("app".to_string()),
            name: "touch".to_string()
        }
    );
}

#[test]
fn malformed_arguments_are_parse_errors() {
    for (attribute, expected) in [
        (
            "@@trigger(touch, before: [Update], execute: f)",
            "starts with the trigger name",
        ),
        (
            "@@trigger(\"t\", execute: f)",
            "needs the events it fires on",
        ),
        (
            "@@trigger(\"t\", before: [Update])",
            "needs the function it runs",
        ),
        (
            "@@trigger(\"t\", before: [Update], after: [Insert], execute: f)",
            "either `before:` or `after:`",
        ),
        (
            "@@trigger(\"t\", before: [], execute: f)",
            "needs at least one event",
        ),
        (
            "@@trigger(\"t\", before: [Upsert], execute: f)",
            "Unknown trigger event 'Upsert'",
        ),
        (
            "@@trigger(\"t\", before: [Update], each: Rows, execute: f)",
            "Unknown trigger level",
        ),
        (
            "@@trigger(\"t\", before: [Update], of: [], execute: f)",
            "`of:` needs at least one field",
        ),
        (
            "@@trigger(\"t\", before: [Update], when: OLD, execute: f)",
            "SQL condition as a string",
        ),
        (
            "@@trigger(\"t\", before: [Update], execute: [f])",
            "`execute:` names a function",
        ),
        (
            "@@trigger(\"t\", before: [Update], execute: f, args: [x])",
            "`args:` takes strings",
        ),
        (
            "@@trigger(\"t\", before: [Update], execute: f, enabled: no)",
            "true or false",
        ),
        (
            "@@trigger(\"t\", before: [Update], execute: f, execute: g)",
            "Duplicate @@trigger argument 'execute'",
        ),
        (
            "@@trigger(\"t\", before: [Update], execute: f, on: [x])",
            "Unknown @@trigger argument: 'on'",
        ),
    ] {
        let message = error_of(&with_model(attribute));
        assert!(message.contains(expected), "{attribute}: {message}");
    }
}

#[test]
fn triggers_are_postgres_only_and_need_a_managed_table() {
    let mysql = r#"datasource db {
  provider = "mysql"
  url      = env("DATABASE_URL")
}

model Post {
  id Int @id
  @@trigger("t", before: [Update], execute: "f")
}
"#;
    assert!(
        error_of(mysql).contains("@@trigger is not supported by provider 'mysql'"),
        "{}",
        error_of(mysql)
    );

    for (block, reason) in [
        (
            "view Post {\n  id Int @id\n",
            "Nautilus never manages a view",
        ),
        ("model Post {\n  id Int @id\n  @@ignore\n", "it is @@ignore"),
    ] {
        let source = format!(
            "{POSTGRES}\n{block}  @@trigger(\"t\", before: [Update], execute: \"f\")\n}}\n"
        );
        let message = error_of(&source);
        assert!(message.contains("cannot declare @@trigger"), "{message}");
        assert!(message.contains(reason), "{message}");
    }

    let composite = format!(
        "{POSTGRES}\ntype Address {{\n  street String\n  @@trigger(\"t\", before: [Update], execute: \"f\")\n}}\n"
    );
    assert!(error_of(&composite).contains("@@trigger is not allowed on a composite type"));

    let flag = r#"datasource db {
  provider        = "sqlite"
  url             = env("DATABASE_URL")
  manage_triggers = true
}
"#;
    assert!(
        error_of(flag)
            .contains("'manage_triggers' is only supported for the 'postgresql' provider")
    );
}

#[test]
fn the_rules_of_create_trigger_are_checked() {
    let long = "t".repeat(64);
    for (attribute, expected) in [
        (
            "@@trigger(\"\", before: [Update], execute: \"f\")".to_string(),
            "A trigger name cannot be empty",
        ),
        (
            format!("@@trigger(\"{long}\", before: [Update], execute: \"f\")"),
            "exceeds the 63-byte identifier limit",
        ),
        (
            "@@trigger(\"t\", before: [Update], execute: \"f\")\n  @@trigger(\"t\", after: [Insert], execute: \"f\")".to_string(),
            "declares the trigger \"t\" more than once",
        ),
        (
            "@@trigger(\"t\", after: [Truncate], execute: \"f\")".to_string(),
            "Truncate fires once per statement",
        ),
        (
            "@@trigger(\"t\", after: [Insert], of: [status], execute: \"f\")".to_string(),
            "needs Update among the events",
        ),
        (
            "@@trigger(\"t\", after: [Update], of: [missing], execute: \"f\")".to_string(),
            "non-existent field 'missing'",
        ),
        (
            "@@trigger(\"t\", after: [Update], of: [author], execute: \"f\")".to_string(),
            "cannot name relation 'Post.author'",
        ),
        (
            "@@trigger(\"t\", after: [Update], when: \"  \", execute: \"f\")".to_string(),
            "`when:` is empty",
        ),
        (
            "@@trigger(\"t\", after: [Update], execute: \"a.b.c\")".to_string(),
            "\"name\" or \"schema.name\"",
        ),
        (
            "@@trigger(\"t\", after: [Update], execute: missing)".to_string(),
            "runs 'missing', which the schema does not declare",
        ),
    ] {
        let message = error_of(&with_model(&attribute));
        assert!(message.contains(expected), "{attribute}: {message}");
    }

    let warnings = warnings_of(&with_model(
        r#"@@trigger("t", after: [Update, Update], of: [status, status], execute: touch_updated_at)"#,
    ));
    assert!(
        warnings
            .iter()
            .any(|w| w.ends_with("@@trigger lists Update twice")),
        "{warnings:?}"
    );
    assert!(
        warnings
            .iter()
            .any(|w| w.ends_with("@@trigger lists field 'status' twice")),
        "{warnings:?}"
    );
}

#[test]
fn execute_needs_one_trigger_function() {
    let source = |functions: &str| {
        format!(
            "{POSTGRES}\nmodel Post {{\n  id Int @id\n  @@trigger(\"t\", before: [Update], execute: f)\n}}\n{functions}"
        )
    };
    for (functions, expected) in [
        (
            "#[language(plpgsql)]\nprocedure f() {\n  \"BEGIN END;\"\n}\n",
            "cannot run 'f': it is a procedure",
        ),
        (
            "#[language(sql)]\nfunction f() Int {\n  \"SELECT 1\"\n}\n",
            "cannot run 'f': it does not return Trigger",
        ),
    ] {
        let message = error_of(&source(functions));
        assert!(message.contains(expected), "{message}");
    }

    let multi = r#"datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
  schemas  = ["a", "b"]
}

model Post {
  id Int @id
  @@schema("a")
  @@trigger("t", before: [Update], execute: f)
}

#[language(plpgsql)]
#[schema("a")]
function f() Trigger {
  "BEGIN RETURN NEW; END;"
}

#[language(plpgsql)]
#[schema("b")]
function f() Trigger {
  "BEGIN RETURN NEW; END;"
}
"#;
    assert!(error_of(multi).contains("which more than one schema declares"));
}

#[test]
fn an_external_model_declares_triggers() {
    let source = format!(
        "{POSTGRES}\nmodel AuthUser {{\n  id Uuid @unique\n  @@trigger(\"on_signup\", after: [Insert], execute: create_account_row)\n  @@external\n  @@schema(\"auth\")\n  @@map(\"users\")\n}}\n\n#[language(plpgsql)]\nfunction create_account_row() Trigger {{\n  \"\"\"\n  BEGIN\n    RETURN NEW;\n  END;\n  \"\"\"\n}}\n"
    );
    let ir = validate_schema_source(&source)
        .unwrap_or_else(|e| panic!("{e}"))
        .ir;
    let triggers = &ir.get_model("AuthUser").unwrap().triggers;
    assert_eq!(triggers.len(), 1);
    assert_eq!(triggers[0].name, "on_signup");
    assert_eq!(triggers[0].function.name, "create_account_row");
}

#[test]
fn join_tables_of_implicit_many_to_many_take_no_triggers() {
    let source = format!(
        "{POSTGRES}\nmodel Post {{\n  id   Int   @id\n  tags Tag[]\n}}\n\nmodel Tag {{\n  id    Int    @id\n  posts Post[]\n  @@trigger(\"t\", before: [Update], execute: \"f\")\n}}\n"
    );
    let ir = validate_schema_source(&source).unwrap().ir;
    let join = ir
        .models
        .values()
        .find(|model| model.is_join_table)
        .unwrap();
    assert!(join.triggers.is_empty());
}

#[test]
fn the_formatter_keeps_what_is_written_in_a_fixed_order() {
    for (written, formatted) in [
        (
            r#"@@trigger( "t" , before : [ Update ] , execute : touch_updated_at )"#,
            r#"@@trigger("t", before: [Update], execute: touch_updated_at)"#,
        ),
        (
            r#"@@trigger("t", enabled: false, args: ["a", "b\"c"], execute: "x.y", when: "NEW.status <> 'x'", each: Row, of: [status], after: [Update, Insert])"#,
            r#"@@trigger("t", after: [Update, Insert], of: [status], each: Row, when: "NEW.status <> 'x'", execute: "x.y", args: ["a", "b\"c"], enabled: false)"#,
        ),
    ] {
        let source = with_model(written);
        let outcome = validate_schema_source(&source).unwrap_or_else(|e| panic!("{written}: {e}"));
        let output = format_schema(&outcome.ast, &source);
        assert!(
            output.contains(&format!("  {formatted}\n")),
            "{written}:\n{output}"
        );
        let again = validate_schema_source(&output).unwrap();
        assert_eq!(format_schema(&again.ast, &output), output);
        assert_eq!(
            again.ir.get_model("Post").unwrap().triggers,
            outcome.ir.get_model("Post").unwrap().triggers
        );
    }
}

#[test]
fn completion_and_hover_know_triggers() {
    let src = "model User {\n  id Int @id\n  @@\n}";
    let offset = src.find("@@").unwrap() + 2;
    let labels: Vec<String> = completion(src, offset)
        .into_iter()
        .map(|item| item.label)
        .collect();
    assert!(
        labels.iter().any(|label| label == "trigger(\"\")"),
        "{labels:?}"
    );

    let labels_at = |source: &str, needle: &str| -> Vec<String> {
        let offset = source.find(needle).unwrap() + needle.len();
        completion(source, offset)
            .into_iter()
            .map(|item| item.label)
            .collect()
    };

    let source = with_model(r#"@@trigger("t", )"#);
    let labels = labels_at(&source, r#"@@trigger("t", "#);
    for expected in [
        "before: []",
        "after: []",
        "of: []",
        "each: Statement",
        "when: \"\"",
        "execute: ",
        "args: []",
        "enabled: false",
    ] {
        assert!(
            labels.contains(&expected.to_string()),
            "{expected}: {labels:?}"
        );
    }

    let source = with_model(r#"@@trigger("t", after: [Update], execute: f, )"#);
    let labels = labels_at(&source, "execute: f, ");
    assert!(!labels.contains(&"before: []".to_string()), "{labels:?}");
    assert!(!labels.contains(&"execute: ".to_string()), "{labels:?}");
    assert!(labels.contains(&"of: []".to_string()), "{labels:?}");

    let source = with_model(r#"@@trigger("t", before: [Update, ])"#);
    assert_eq!(
        labels_at(&source, "[Update, "),
        ["Insert", "Delete", "Truncate"]
    );

    let source = with_model(r#"@@trigger("t", before: [Update], of: [status, "#);
    assert_eq!(
        labels_at(&source, "of: [status, "),
        ["id", "updatedAt", "authorId"]
    );

    let source = with_model(r#"@@trigger("t", before: [Update], execute: )"#);
    let labels = labels_at(&source, "execute: ");
    assert_eq!(labels[0], "touch_updated_at");
    assert!(
        labels.contains(&"\"schema.name\"".to_string()),
        "{labels:?}"
    );

    let source = with_model(r#"@@trigger("t", before: [Update], each: )"#);
    assert_eq!(labels_at(&source, "each: "), ["Row", "Statement"]);

    let source = with_model(r#"@@trigger("t", before: [Update], when: "NEW.")"#);
    assert!(labels_at(&source, "when: \"NEW.").is_empty());

    let source = with_model(r#"@@trigger("touch", before: [Update], execute: touch_updated_at)"#);
    let offset = source.find("@@trigger").unwrap() + 4;
    let info = hover(&source, offset).expect("hover on @@trigger");
    assert!(info.content.contains("**@@trigger"), "{}", info.content);
    assert!(info.content.contains("CREATE TRIGGER"), "{}", info.content);

    let offset = source.find("Post").unwrap() + 1;
    let info = hover(&source, offset).expect("hover on the model");
    assert!(
        info.content
            .contains(r#"_@@trigger("touch", before: [Update], execute: touch_updated_at)_"#),
        "{}",
        info.content
    );

    let src = "datasource db {\n  provider = \"postgresql\"\n  \n}";
    let offset = src.find("\n  \n").unwrap() + 3;
    let labels: Vec<String> = completion(src, offset)
        .into_iter()
        .map(|item| item.label)
        .collect();
    assert!(
        labels.iter().any(|label| label == "manage_triggers"),
        "{labels:?}"
    );
}

#[test]
fn execute_and_of_are_references() {
    let source = with_model(
        r#"@@trigger("touch", before: [Update], of: [updatedAt], execute: touch_updated_at)"#,
    );
    let at = |needle: &str| source.find(needle).unwrap() + 1;

    let found = references(&source, at("touch_updated_at)")).expect("references of the function");
    assert_eq!(
        found.symbol,
        Symbol::Function("touch_updated_at".to_string())
    );
    assert_eq!(
        found.declaration.start,
        source.find("touch_updated_at()").unwrap()
    );
    assert_eq!(found.references.len(), 1);

    let definition = goto_definition(&source, at("touch_updated_at)")).unwrap();
    assert_eq!(
        definition.start,
        source.find("#[language(plpgsql)]").unwrap()
    );

    let edits = rename(&source, at("touch_updated_at)"), "touch").unwrap();
    assert_eq!(edits.len(), 2);
    assert!(edits.iter().all(|edit| edit.new_text == "touch"));

    let found = references(&source, at("updatedAt]")).expect("references of the field");
    assert_eq!(
        found.symbol,
        Symbol::Field {
            owner: "Post".to_string(),
            name: "updatedAt".to_string()
        }
    );
    assert_eq!(found.references.len(), 1);
}
