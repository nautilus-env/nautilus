//! `@@policy`: PostgreSQL row-level security policies of a model's table.

use nautilus_schema::ir::{PolicyCommand, PolicyIr, PolicyKind};
use nautilus_schema::{
    Severity, analyze, completion, format_schema, hover, validate_schema_source,
};

const POSTGRES: &str = r#"datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
}
"#;

fn with_model(attributes: &str) -> String {
    format!(
        r#"{POSTGRES}
model Post {{
  id     Int    @id
  userId String @map("user_id")
  {attributes}
}}
"#
    )
}

fn policies_of(attributes: &str) -> Vec<PolicyIr> {
    let source = with_model(attributes);
    let ir = validate_schema_source(&source)
        .unwrap_or_else(|e| panic!("{attributes}: {e}"))
        .ir;
    ir.get_model("Post").unwrap().policies.clone()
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
fn the_ir_fills_in_postgres_defaults() {
    let policies = policies_of(
        r#"@@rls
  @@policy("everyone", using: "true")"#,
    );
    assert_eq!(
        policies,
        [PolicyIr {
            name: "everyone".to_string(),
            kind: PolicyKind::Permissive,
            command: PolicyCommand::All,
            roles: vec!["public".to_string()],
            using: Some("true".to_string()),
            check: None,
        }]
    );
}

#[test]
fn every_argument_reaches_the_ir() {
    let policies = policies_of(
        r#"@@rls(force: true)
  @@policy(
    "owner writes",
    as: Restrictive,
    for: Update,
    to: [authenticated, "ops-team", anon, authenticated],
    using: "auth.uid() = user_id",
    check: "user_id is not null",
  )"#,
    );
    assert_eq!(
        policies,
        [PolicyIr {
            name: "owner writes".to_string(),
            kind: PolicyKind::Restrictive,
            command: PolicyCommand::Update,
            roles: vec![
                "anon".to_string(),
                "authenticated".to_string(),
                "ops-team".to_string()
            ],
            using: Some("auth.uid() = user_id".to_string()),
            check: Some("user_id is not null".to_string()),
        }]
    );
}

#[test]
fn public_among_other_roles_stands_alone_with_a_warning() {
    let attributes = r#"@@rls
  @@policy("all", to: [authenticated, public], using: "true")"#;
    assert_eq!(policies_of(attributes)[0].roles, ["public"]);
    let warnings = warnings_of(&with_model(attributes));
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("PostgreSQL ignores the other roles")),
        "{warnings:?}"
    );
}

#[test]
fn malformed_arguments_are_parse_errors() {
    for (attribute, expected) in [
        ("@@policy()", "starts with the policy name as a string"),
        ("@@policy(owner)", "starts with the policy name as a string"),
        (
            r#"@@policy("p", for: Upsert)"#,
            "Unknown policy command 'Upsert'. Valid options: All, Select, Insert, Update, Delete",
        ),
        (
            r#"@@policy("p", as: Strict)"#,
            "Unknown policy kind 'Strict'. Valid options: Permissive, Restrictive",
        ),
        (
            r#"@@policy("p", with: "x")"#,
            "Unknown @@policy argument: 'with'. Valid arguments: as, for, to, using, check",
        ),
        (
            r#"@@policy("p", for: Select, for: Update)"#,
            "Duplicate @@policy argument 'for'",
        ),
        (r#"@@policy("p", to: [])"#, "`to:` needs at least one role"),
        (
            r#"@@policy("p", using: auth.uid())"#,
            "`using:` takes the SQL expression as a string",
        ),
    ] {
        let error = error_of(&with_model(&format!("@@rls\n  {attribute}")));
        assert!(error.contains(expected), "{attribute}: {error}");
    }
}

#[test]
fn policies_need_rls_on_the_model() {
    let error = error_of(&with_model(r#"@@policy("p", using: "true")"#));
    assert!(
        error.contains("Model 'Post' declares @@policy without @@rls"),
        "{error}"
    );

    let source = with_model(
        r#"@@rls(false)
  @@policy("p", using: "true")"#,
    );
    assert!(validate_schema_source(&source).is_ok());
    let warnings = warnings_of(&source);
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("Model 'Post' has @@rls(false): its policies have no effect")),
        "{warnings:?}"
    );
}

#[test]
fn policies_are_postgres_only_and_need_a_managed_table() {
    for provider in ["mysql", "sqlite"] {
        let source = format!(
            r#"datasource db {{
  provider = "{provider}"
  url      = env("DATABASE_URL")
}}

model Post {{
  id Int @id
  @@policy("p", using: "true")
}}
"#
        );
        let error = error_of(&source);
        assert!(
            error.contains(&format!(
                "@@policy is not supported by provider '{provider}' (supported by: PostgreSQL)"
            )),
            "{error}"
        );
    }

    let view = format!(
        r#"{POSTGRES}
view Report {{
  id Int @unique
  @@policy("p", using: "true")
}}
"#
    );
    let error = error_of(&view);
    assert!(
        error.contains("View 'Report' cannot declare @@policy: Nautilus never manages a view"),
        "{error}"
    );

    for attribute in ["@@external", "@@ignore"] {
        let error = error_of(&with_model(&format!(
            "{attribute}\n  @@policy(\"p\", using: \"true\")"
        )));
        assert!(
            error.contains(&format!(
                "Model 'Post' cannot declare @@policy: it is {attribute}"
            )),
            "{error}"
        );
    }

    let composite = format!(
        r#"{POSTGRES}
type Address {{
  street String
  @@policy("p", using: "true")
}}
"#
    );
    let error = error_of(&composite);
    assert!(
        error.contains("@@policy is not allowed on a composite type"),
        "{error}"
    );
}

#[test]
fn the_rules_of_create_policy_are_checked() {
    for (attribute, expected) in [
        (
            r#"@@policy("p", for: Insert, using: "true")"#,
            "a policy for Insert takes only `check:`",
        ),
        (
            r#"@@policy("p", for: Select, check: "true")"#,
            "a policy for Select takes only `using:` (PostgreSQL has no WITH CHECK expression for SELECT)",
        ),
        (
            r#"@@policy("p", for: Delete, check: "true")"#,
            "a policy for Delete takes only `using:`",
        ),
        (r#"@@policy("p", using: "  ")"#, "`using:` is empty"),
        (
            r#"@@policy("", using: "true")"#,
            "A policy name cannot be empty",
        ),
        (
            r#"@@policy("p", to: [""], using: "true")"#,
            "A role name cannot be empty",
        ),
        (
            &format!(r#"@@policy("{}", using: "true")"#, "p".repeat(64)),
            "exceeds the 63-byte identifier limit",
        ),
        (
            r#"@@policy("p", using: "true")
  @@policy("p", for: Select, using: "false")"#,
            "Model 'Post' declares the policy \"p\" more than once",
        ),
    ] {
        let error = error_of(&with_model(&format!("@@rls\n  {attribute}")));
        assert!(error.contains(expected), "{attribute}: {error}");
    }

    for attribute in [
        r#"@@policy("p", for: Insert, check: "true")"#,
        r#"@@policy("p", for: Update, using: "true", check: "true")"#,
        r#"@@policy("p", for: All, using: "true", check: "true")"#,
        r#"@@policy("p", for: Select)"#,
    ] {
        assert_eq!(policies_of(&format!("@@rls\n  {attribute}")).len(), 1);
    }
}

#[test]
fn join_tables_of_implicit_many_to_many_take_no_policies() {
    let source = format!(
        r#"{POSTGRES}
model Tag {{
  id    Int    @id
  posts Post[]
  @@rls
  @@policy("p", using: "true")
}}

model Post {{
  id   Int   @id
  tags Tag[]
}}
"#
    );
    let ir = validate_schema_source(&source).unwrap().ir;
    let join = ir
        .models
        .values()
        .find(|model| model.is_join_table)
        .expect("join table");
    assert!(join.policies.is_empty());
}

#[test]
fn the_formatter_keeps_what_is_written_in_a_fixed_order() {
    for (written, formatted) in [
        (
            r#"@@policy( "p" , using : "true" )"#,
            r#"@@policy("p", using: "true")"#,
        ),
        (
            r#"@@policy("p", check: "b", using: "a", to: ["ops-team", anon], for: All, as: Permissive)"#,
            r#"@@policy("p", as: Permissive, for: All, to: ["ops-team", anon], using: "a", check: "b")"#,
        ),
        (
            "@@policy(\"p\",\n    for: Select,\n    using: \"status = 'a' and title <> \\\"x\\\"\",\n  )",
            r#"@@policy("p", for: Select, using: "status = 'a' and title <> \"x\"")"#,
        ),
    ] {
        let source = with_model(&format!("@@rls\n  {written}"));
        let outcome = validate_schema_source(&source).unwrap_or_else(|e| panic!("{written}: {e}"));
        let output = format_schema(&outcome.ast, &source);
        assert!(
            output.contains(&format!("  {formatted}\n")),
            "{written}:\n{output}"
        );
        let again = validate_schema_source(&output).unwrap();
        assert_eq!(format_schema(&again.ast, &output), output);
        assert_eq!(
            again.ir.get_model("Post").unwrap().policies,
            outcome.ir.get_model("Post").unwrap().policies
        );
    }
}

#[test]
fn completion_and_hover_know_policies() {
    let src = "model User {\n  id Int @id\n  @@\n}";
    let offset = src.find("@@").unwrap() + 2;
    let labels: Vec<String> = completion(src, offset)
        .into_iter()
        .map(|item| item.label)
        .collect();
    assert!(
        labels.iter().any(|label| label == "policy(\"\")"),
        "{labels:?}"
    );

    let src = "model User {\n  id Int @id\n  @@policy(\"p\", )\n}";
    let offset = src.find(", )").unwrap() + 2;
    let labels: Vec<String> = completion(src, offset)
        .into_iter()
        .map(|item| item.label)
        .collect();
    for expected in [
        "for: All",
        "for: Select",
        "for: Insert",
        "for: Update",
        "for: Delete",
        "as: Restrictive",
        "to: []",
        "using: \"\"",
        "check: \"\"",
    ] {
        assert!(
            labels.iter().any(|label| label == expected),
            "{expected}: {labels:?}"
        );
    }

    let src = "model User {\n  id Int @id\n  @@policy()\n}";
    let offset = src.find("@@policy(").unwrap() + "@@policy(".len();
    assert!(completion(src, offset).is_empty());

    let source = with_model(
        r#"@@rls
  @@policy("p", for: Select, using: "true")"#,
    );
    let offset = source.find("@@policy").unwrap() + 4;
    let info = hover(&source, offset).expect("hover on @@policy");
    assert!(info.content.contains("**@@policy"), "{}", info.content);
    assert!(info.content.contains("CREATE POLICY"), "{}", info.content);

    let offset = source.find("Post").unwrap() + 1;
    let info = hover(&source, offset).expect("hover on the model");
    assert!(
        info.content
            .contains(r#"_@@policy("p", for: Select, using: "true")_"#),
        "{}",
        info.content
    );
}
