//! `roles` and `@@grant`: the PostgreSQL privileges of a model's table.

use nautilus_schema::analysis::{references, rename};
use nautilus_schema::ir::{GrantIr, Privilege};
use nautilus_schema::{
    Severity, analyze, completion, format_schema, hover, validate_schema_source,
};

use Privilege::*;

const POSTGRES: &str = r#"datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
  roles    = [anon, authenticated, "ops-team"]
}
"#;

const POST: &str = r#"
model Post {{
  id       Int    @id @default(autoincrement())
  title    String
  body     String @map("content")
  authorId Int    @map("author_id")
  author   User   @relation(fields: [authorId], references: [id])
  {attributes}
}}

model User {{
  id    Int    @id
  posts Post[]
}}
"#;

fn with_model(attributes: &str) -> String {
    format!(
        "{POSTGRES}{}",
        POST.replace("{{", "{")
            .replace("}}", "}")
            .replace("{attributes}", attributes)
    )
}

fn grants_of(attributes: &str) -> Vec<GrantIr> {
    let source = with_model(attributes);
    let ir = validate_schema_source(&source)
        .unwrap_or_else(|e| panic!("{attributes}: {e}"))
        .ir;
    ir.get_model("Post").unwrap().grants.clone()
}

fn error_of(source: &str) -> String {
    validate_schema_source(source).unwrap_err().to_string()
}

fn errors_of(source: &str) -> Vec<String> {
    analyze(source)
        .diagnostics
        .into_iter()
        .filter(|d| d.severity == Severity::Error)
        .map(|d| d.message)
        .collect()
}

fn warnings_of(source: &str) -> Vec<String> {
    analyze(source)
        .diagnostics
        .into_iter()
        .filter(|d| d.severity == Severity::Warning)
        .map(|d| d.message)
        .collect()
}

fn grant(privileges: &[Privilege], roles: &[&str], columns: &[&str]) -> GrantIr {
    GrantIr {
        privileges: privileges.to_vec(),
        roles: roles.iter().map(|r| r.to_string()).collect(),
        columns: columns.iter().map(|c| c.to_string()).collect(),
    }
}

#[test]
fn the_ir_holds_the_roles_and_canonical_grants() {
    let source = with_model("");
    let ir = validate_schema_source(&source).unwrap().ir;
    assert_eq!(
        ir.datasource.unwrap().roles,
        ["anon", "authenticated", "ops-team"]
    );

    assert_eq!(
        grants_of(
            r#"@@grant([Delete, Select, Insert], to: [authenticated, anon])
  @@grant([Update, Select], to: ["ops-team"], fields: [body, title, authorId])
  @@grant([Select, All], to: [anon])"#
        ),
        [
            grant(&[Select, Insert, Delete], &["anon", "authenticated"], &[]),
            grant(
                &[Select, Update],
                &["ops-team"],
                &["author_id", "content", "title"]
            ),
            grant(&[All], &["anon"], &[]),
        ]
    );
}

#[test]
fn without_roles_there_is_nothing_to_grant() {
    let source = with_model("").replace("  roles    = [anon, authenticated, \"ops-team\"]\n", "");
    let ir = validate_schema_source(&source).unwrap().ir;
    assert!(ir.datasource.unwrap().roles.is_empty());

    let source = with_model("@@grant([Select], to: [anon])")
        .replace("  roles    = [anon, authenticated, \"ops-team\"]\n", "");
    let error = error_of(&source);
    assert!(
        error.contains(
            "@@grant needs the datasource to list the roles whose privileges Nautilus manages"
        ),
        "{error}"
    );
}

#[test]
fn the_datasource_roles_are_checked() {
    for (roles, expected) in [
        ("[]", "Datasource 'roles' must list at least one role"),
        (
            "\"anon\"",
            "Datasource 'roles' must be an array of role names",
        ),
        (
            "[anon, 1]",
            "Datasource 'roles' entries must be identifiers",
        ),
        (
            "[anon, \"\"]",
            "Datasource 'roles' entries must not be empty",
        ),
        (
            "[anon, anon]",
            "Duplicate role 'anon' in datasource 'roles'",
        ),
        (
            &format!("[\"{}\"]", "r".repeat(64)),
            "exceeds the 63-byte identifier limit",
        ),
    ] {
        let source = format!(
            r#"datasource db {{
  provider = "postgresql"
  url      = env("DATABASE_URL")
  roles    = {roles}
}}
"#
        );
        let error = error_of(&source);
        assert!(error.contains(expected), "{roles}: {error}");
    }

    for provider in ["mysql", "sqlite"] {
        let source = format!(
            r#"datasource db {{
  provider = "{provider}"
  url      = env("DATABASE_URL")
  roles    = [anon]
}}

model Post {{
  id Int @id
  @@grant([Select], to: [anon])
}}
"#
        );
        let errors = errors_of(&source);
        for expected in [
            "Datasource field 'roles' is only supported for the 'postgresql' provider".to_string(),
            format!("@@grant is not supported by provider '{provider}' (supported by: PostgreSQL)"),
        ] {
            assert!(
                errors.iter().any(|e| e.contains(&expected)),
                "{expected}: {errors:?}"
            );
        }
    }
}

#[test]
fn malformed_arguments_are_parse_errors() {
    for (attribute, expected) in [
        (
            "@@grant(to: [anon])",
            "@@grant starts with the list of privileges",
        ),
        (
            "@@grant([], to: [anon])",
            "@@grant needs at least one privilege",
        ),
        (
            "@@grant([Select, Upsert], to: [anon])",
            "Unknown privilege 'Upsert'. Valid options: Select, Insert, Update, Delete, Truncate, \
             References, Trigger, Maintain, All",
        ),
        (
            "@@grant([Select])",
            "@@grant needs the roles that receive the privileges",
        ),
        (
            "@@grant([Select], to: [])",
            "@@grant `to:` needs at least one role",
        ),
        (
            "@@grant([Select], to: [anon], fields: [])",
            "@@grant `fields:` needs at least one field",
        ),
        (
            "@@grant([Select], to: [anon], using: \"true\")",
            "Unknown @@grant argument: 'using'. Valid arguments: to, fields",
        ),
        (
            "@@grant([Select], to: [anon], to: [authenticated])",
            "Duplicate @@grant argument 'to'",
        ),
    ] {
        let error = error_of(&with_model(attribute));
        assert!(error.contains(expected), "{attribute}: {error}");
    }
}

#[test]
fn roles_and_fields_must_exist() {
    for (attribute, expected) in [
        (
            "@@grant([Select], to: [service_role])",
            "@@grant on model 'Post' names role 'service_role', which the datasource's `roles` \
             does not list",
        ),
        (
            "@@grant([Select], to: [public])",
            "names role 'public', which the datasource's `roles` does not list",
        ),
        (
            "@@grant([Select], to: [\"\"])",
            "A role name cannot be empty",
        ),
        (
            "@@grant([Select], to: [anon], fields: [subtitle])",
            "@@grant references non-existent field 'subtitle' in model 'Post'",
        ),
        (
            "@@grant([Select], to: [anon], fields: [author])",
            "@@grant cannot name relation 'Post.author'; name its foreign-key fields instead",
        ),
        (
            "@@grant([Delete], to: [anon], fields: [title])",
            "Delete cannot be granted on columns: with `fields:` @@grant takes Select, Insert, \
             Update, References or All",
        ),
        (
            "@@grant([Maintain], to: [anon], fields: [title])",
            "Maintain cannot be granted on columns",
        ),
    ] {
        let error = error_of(&with_model(attribute));
        assert!(error.contains(expected), "{attribute}: {error}");
    }

    let source = with_model("@@grant([Select], to: [public])")
        .replace("[anon, authenticated, \"ops-team\"]", "[anon, public]");
    assert_eq!(
        validate_schema_source(&source)
            .unwrap()
            .ir
            .get_model("Post")
            .unwrap()
            .grants,
        [grant(&[Select], &["public"], &[])]
    );
}

#[test]
fn grants_need_a_managed_table() {
    let view = format!(
        r#"{POSTGRES}
view Report {{
  id Int @unique
  @@grant([Select], to: [anon])
}}
"#
    );
    let error = error_of(&view);
    assert!(
        error.contains("View 'Report' cannot declare @@grant: Nautilus never manages a view"),
        "{error}"
    );

    for attribute in ["@@external", "@@ignore"] {
        let error = error_of(&format!(
            "{POSTGRES}\nmodel Post {{\n  id Int @id\n  {attribute}\n  @@grant([Select], to: [anon])\n}}\n"
        ));
        assert!(
            error.contains(&format!(
                "Model 'Post' cannot declare @@grant: it is {attribute}"
            )),
            "{error}"
        );
    }

    let composite = format!(
        r#"{POSTGRES}
type Address {{
  street String
  @@grant([Select], to: [anon])
}}
"#
    );
    let error = error_of(&composite);
    assert!(
        error.contains("@@grant is not allowed on a composite type"),
        "{error}"
    );
}

#[test]
fn redundant_grants_are_warnings() {
    for (attribute, expected) in [
        (
            "@@grant([Select, Select], to: [anon])",
            "@@grant lists Select twice",
        ),
        (
            "@@grant([All, Select], to: [anon])",
            "@@grant lists All, which already includes the other privileges of the list",
        ),
        (
            "@@grant([Update], to: [anon], fields: [title, title])",
            "@@grant lists field 'title' twice",
        ),
        (
            "@@grant([Update], to: [anon])\n  @@grant([Update, Select], to: [anon, authenticated], fields: [title])",
            "Role 'anon' already has Update on the whole table of model 'Post': the column grant \
             changes nothing",
        ),
        (
            "@@grant([All], to: [anon])\n  @@grant([Select], to: [anon], fields: [title])",
            "Role 'anon' already has Select on the whole table",
        ),
    ] {
        let source = with_model(attribute);
        assert!(
            validate_schema_source(&source).is_ok(),
            "{attribute} is valid"
        );
        let warnings = warnings_of(&source);
        assert!(
            warnings.iter().any(|w| w.contains(expected)),
            "{attribute}: {warnings:?}"
        );
    }

    let warnings = warnings_of(&with_model(
        "@@grant([Update], to: [anon])\n  @@grant([Update], to: [authenticated], fields: [title])",
    ));
    assert!(
        !warnings.iter().any(|w| w.contains("changes nothing")),
        "{warnings:?}"
    );
}

#[test]
fn join_tables_get_the_privileges_both_sides_share() {
    let source = format!(
        r#"{POSTGRES}
model Tag {{
  id    Int    @id
  posts Post[]
  @@grant([Select, Insert, Delete], to: [authenticated])
  @@grant([Select], to: [anon, "ops-team"])
}}

model Post {{
  id   Int   @id
  tags Tag[]
  @@grant([All], to: [authenticated])
  @@grant([Select], to: [anon])
  @@grant([Update], to: [anon], fields: [id])
}}
"#
    );
    let ir = validate_schema_source(&source).unwrap().ir;
    let join = ir
        .models
        .values()
        .find(|model| model.is_join_table)
        .expect("join table");
    assert_eq!(
        join.grants,
        [
            grant(&[Select], &["anon"], &[]),
            grant(&[Select, Insert, Delete], &["authenticated"], &[]),
        ]
    );
}

#[test]
fn the_formatter_keeps_what_is_written() {
    for (written, formatted) in [
        (
            "@@grant( [ Select ,Insert ] , to : [ anon ] )",
            "@@grant([Select, Insert], to: [anon])",
        ),
        (
            "@@grant([Update], fields: [title, body], to: [\"ops-team\", anon])",
            "@@grant([Update], to: [\"ops-team\", anon], fields: [title, body])",
        ),
        (
            "@@grant(\n    [Select],\n    to: [authenticated],\n  )",
            "@@grant([Select], to: [authenticated])",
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
            again.ir.get_model("Post").unwrap().grants,
            outcome.ir.get_model("Post").unwrap().grants
        );
    }
}

#[test]
fn rename_and_references_see_the_fields_of_a_grant() {
    let source = with_model("@@grant([Update], to: [anon], fields: [title, body])");
    let declaration = source.find("title    String").unwrap();
    let found = references(&source, declaration).expect("references of title");
    let mention = source.find("title, body]").unwrap();
    assert!(
        found.references.iter().any(|span| span.start == mention),
        "{:?}",
        found.references
    );

    let mut edits = rename(&source, declaration, "headline").unwrap();
    edits.sort_by_key(|edit| std::cmp::Reverse(edit.span.start));
    let mut renamed = source.clone();
    for edit in edits {
        renamed.replace_range(edit.span.start..edit.span.end, &edit.new_text);
    }
    assert!(renamed.contains("fields: [headline, body])"), "{renamed}");
    validate_schema_source(&renamed).unwrap();
}

#[test]
fn completion_and_hover_know_grants() {
    let src = "model User {\n  id Int @id\n  @@\n}";
    let offset = src.find("@@").unwrap() + 2;
    let labels: Vec<String> = completion(src, offset)
        .into_iter()
        .map(|item| item.label)
        .collect();
    assert!(
        labels.iter().any(|label| label == "grant([], to: [])"),
        "{labels:?}"
    );

    let src = "model User {\n  id Int @id\n  @@grant([])\n}";
    let offset = src.find("[]").unwrap() + 1;
    let labels: Vec<String> = completion(src, offset)
        .into_iter()
        .map(|item| item.label)
        .collect();
    for expected in [
        "Select",
        "Insert",
        "Update",
        "Delete",
        "Truncate",
        "References",
        "Trigger",
        "Maintain",
        "All",
    ] {
        assert!(
            labels.iter().any(|label| label == expected),
            "{expected}: {labels:?}"
        );
    }

    let src = "model User {\n  id Int @id\n  @@grant([Select], )\n}";
    let offset = src.find(", )").unwrap() + 2;
    let labels: Vec<String> = completion(src, offset)
        .into_iter()
        .map(|item| item.label)
        .collect();
    for expected in ["to: []", "fields: []"] {
        assert!(
            labels.iter().any(|label| label == expected),
            "{expected}: {labels:?}"
        );
    }

    let src = format!("{POSTGRES}\nmodel User {{\n  id Int @id\n}}\n");
    let offset = src.find("roles").unwrap() + 2;
    let info = hover(&src, offset).expect("hover on roles");
    assert!(info.content.contains("**roles**"), "{}", info.content);

    let source = with_model("@@grant([Select], to: [anon])");
    let offset = source.find("@@grant").unwrap() + 4;
    let info = hover(&source, offset).expect("hover on @@grant");
    assert!(info.content.contains("**@@grant"), "{}", info.content);

    let offset = source.find("model Post").unwrap() + "model P".len();
    let info = hover(&source, offset).expect("hover on the model");
    assert!(
        info.content.contains("_@@grant([Select], to: [anon])_"),
        "{}",
        info.content
    );
}

#[test]
fn manage_default_privileges_is_a_postgres_boolean_that_needs_roles() {
    let with_roles = POSTGRES.replace(
        "  roles    = [anon, authenticated, \"ops-team\"]\n",
        "  roles    = [anon, authenticated, \"ops-team\"]\n  manage_default_privileges = true\n",
    );
    let ir = validate_schema_source(&with_roles).unwrap().ir;
    assert!(ir.datasource.unwrap().manage_default_privileges);

    let without_roles =
        with_roles.replace("  roles    = [anon, authenticated, \"ops-team\"]\n", "");
    assert!(
        error_of(&without_roles).contains("'manage_default_privileges' needs 'roles'"),
        "{}",
        error_of(&without_roles)
    );

    let mysql = "datasource db {\n  provider = \"mysql\"\n  url      = env(\"DATABASE_URL\")\n  manage_default_privileges = true\n}\n";
    assert!(
        error_of(mysql).contains("only supported for the 'postgresql' provider"),
        "{}",
        error_of(mysql)
    );
}
