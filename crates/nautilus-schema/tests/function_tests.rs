//! `function` and `procedure` blocks, their `#[...]` attributes and `"""`
//! strings.

use nautilus_schema::analysis::{DocumentSymbolKind, document_symbols, references, rename};
use nautilus_schema::ir::{
    FunctionArgIr, FunctionIr, FunctionTypeIr, RoutineKind, ScalarType, Security, Volatility,
};
use nautilus_schema::{
    CompletionKind, Lexer, SchemaError, SemanticKind, Severity, TokenKind, analyze, completion,
    format_schema, hover, multiline_string_literal, schema_string_literal, semantic_tokens,
    validate_schema_source,
};

const DATASOURCE: &str = r#"datasource db {
  provider   = "postgresql"
  url        = env("DATABASE_URL")
  roles      = [anon, authenticated]
  extensions = [plv8]
}

enum Status {
  Draft
  Published
}

type Address {
  street String
}

model Post {
  id       BigInt @id
  authorId BigInt @map("author_id")
  status   Status
  @@map("posts")
}
"#;

const ROUTINES: &str = r#"
#[language(sql)]
#[volatility(Stable)]
#[execute(to: [authenticated, anon])]
function recent_posts(author_id BigInt, lim Int = 20) Post[] {
  """
  SELECT * FROM posts
  WHERE author_id = recent_posts.author_id
  LIMIT lim
  """
}

#[language(plpgsql)]
#[security(Definer)]
#[search_path("")]
function touch() Trigger {
  """
  BEGIN
    NEW.updated_at := now();
    RETURN NEW;
  END;
  """
}

#[language(plpgsql)]
procedure archive(status Status, note "text" = "it's done", at Address[] = dbgenerated("'{}'")) {
  """
  BEGIN
    RAISE NOTICE '%', note;
  END;
  """
}

#[language(sql)]
#[strict]
function ping() {
  "SELECT 1"
}
"#;

fn schema(routines: &str) -> String {
    format!("{DATASOURCE}{routines}")
}

fn functions_of(source: &str) -> Vec<FunctionIr> {
    validate_schema_source(source)
        .unwrap_or_else(|e| panic!("{e}"))
        .ir
        .functions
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

fn assert_error(source: &str, expected: &str) {
    let errors = errors_of(source);
    assert!(
        errors.iter().any(|e| e.contains(expected)),
        "expected an error containing {expected:?}, got {errors:#?}"
    );
}

fn string_value(source: &str) -> Result<String, SchemaError> {
    let mut lexer = Lexer::new(source);
    match lexer.next_token()?.kind {
        TokenKind::String(value) => Ok(value),
        other => panic!("expected a string, got {other:?}"),
    }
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
fn the_ir_holds_every_option() {
    let functions = functions_of(&schema(ROUTINES));
    assert_eq!(functions.len(), 4);

    let recent = &functions[0];
    assert_eq!(recent.kind, RoutineKind::Function);
    assert_eq!(recent.name, "recent_posts");
    assert_eq!(recent.schema, None);
    assert_eq!(
        recent.args,
        [
            FunctionArgIr {
                name: "author_id".to_string(),
                ty: FunctionTypeIr::Scalar {
                    scalar: ScalarType::BigInt,
                    array: false
                },
                default: None,
            },
            FunctionArgIr {
                name: "lim".to_string(),
                ty: FunctionTypeIr::Scalar {
                    scalar: ScalarType::Int,
                    array: false
                },
                default: Some("20".to_string()),
            },
        ]
    );
    assert_eq!(
        recent.returns,
        Some(FunctionTypeIr::Rows {
            model: "Post".to_string(),
            table: "posts".to_string(),
            schema: None,
            array: true,
        })
    );
    assert_eq!(recent.language, "sql");
    assert_eq!(recent.volatility, Volatility::Stable);
    assert_eq!(recent.security, Security::Invoker);
    assert!(!recent.strict);
    assert_eq!(recent.search_path, None);
    assert_eq!(
        recent.body,
        "SELECT * FROM posts\nWHERE author_id = recent_posts.author_id\nLIMIT lim"
    );
    assert_eq!(recent.execute, ["anon", "authenticated"]);

    let touch = &functions[1];
    assert_eq!(touch.returns, Some(FunctionTypeIr::Trigger));
    assert_eq!(touch.security, Security::Definer);
    assert_eq!(touch.search_path, Some(Vec::new()));
    assert_eq!(
        touch.body,
        "BEGIN\n  NEW.updated_at := now();\n  RETURN NEW;\nEND;"
    );
    assert!(touch.execute.is_empty());

    let archive = &functions[2];
    assert_eq!(archive.kind, RoutineKind::Procedure);
    assert_eq!(archive.returns, None);
    assert_eq!(
        archive.args.iter().map(|a| &a.ty).collect::<Vec<_>>(),
        [
            &FunctionTypeIr::Enum {
                db_name: "status".to_string(),
                array: false
            },
            &FunctionTypeIr::Sql("text".to_string()),
            &FunctionTypeIr::Composite {
                db_name: "address".to_string(),
                array: true
            },
        ]
    );
    assert_eq!(archive.args[1].default.as_deref(), Some("'it''s done'"));
    assert_eq!(archive.args[2].default.as_deref(), Some("'{}'"));

    let ping = &functions[3];
    assert_eq!(ping.returns, Some(FunctionTypeIr::Void));
    assert!(ping.strict);
    assert_eq!(ping.body, "SELECT 1");
}

#[test]
fn a_triple_quoted_string_drops_its_quote_lines_and_shared_indentation() {
    let value =
        string_value("\"\"\"\n    SELECT 1\n      FROM t  \n\n    WHERE a = '\\n'\n  \"\"\"")
            .unwrap();
    assert_eq!(value, "SELECT 1\n  FROM t\n\nWHERE a = '\\n'");

    let value = string_value("\"\"\"   \r\n  a\r\n    b\"\"\"").unwrap();
    assert_eq!(value, "a\n  b");

    assert_eq!(string_value("\"\"\"\n\"\"\"").unwrap(), "");
    assert_eq!(string_value("\"\"").unwrap(), "");
}

#[test]
fn a_triple_quoted_string_starts_on_the_next_line_and_must_end() {
    match string_value("\"\"\"SELECT 1\n\"\"\"") {
        Err(SchemaError::Lexer(message, span)) => {
            assert!(message.contains("starts on the line after its opening quotes"));
            assert_eq!((span.start, span.end), (0, 3));
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        string_value("\"\"\"\n  SELECT 1\n"),
        Err(SchemaError::UnterminatedString(_))
    ));
}

#[test]
fn a_triple_quoted_string_goes_wherever_a_string_does() {
    let source = format!(
        "{DATASOURCE}\nmodel Note {{\n  id Int @id\n  @@rls\n  @@policy(\"own\", using: \"\"\"\n    id > 0\n      AND true\n    \"\"\")\n}}\n"
    );
    let ir = validate_schema_source(&source).unwrap().ir;
    let note = ir.get_model("Note").unwrap();
    assert_eq!(
        note.policies[0].using.as_deref(),
        Some("id > 0\n  AND true")
    );
}

#[test]
fn string_literals_round_trip_through_the_lexer() {
    for value in ["BEGIN\n  RETURN 1;\nEND;", "a\n\nb", "x \\n 'y'"] {
        let literal = schema_string_literal(value, "  ");
        assert_eq!(string_value(&literal).unwrap(), value, "{literal}");
    }
    assert_eq!(schema_string_literal("one line", "  "), "\"one line\"");
    assert_eq!(multiline_string_literal("a \nb", ""), None);
    assert_eq!(multiline_string_literal("a\n\"\"\"", ""), None);
    assert_eq!(multiline_string_literal("a\r\nb", ""), None);
    let literal = schema_string_literal("a \nb", "  ");
    assert!(literal.starts_with('"') && !literal.starts_with("\"\"\""));
    assert_eq!(string_value(&literal).unwrap(), "a \nb");
}

#[test]
fn the_grammar_rejects_what_a_routine_cannot_be() {
    let cases = [
        (
            "#[language(plpgsql)]\nprocedure p() Int {\n  \"x\"\n}\n",
            "A procedure returns nothing",
        ),
        (
            "#[language(sql)]\nmodel X {\n  id Int @id\n}\n",
            "#[...] attributes belong to a function, procedure or job",
        ),
        (
            "#[language(sql)]\nfunction f() Int {\n  SELECT 1\n}\n",
            "The body of a function is a string",
        ),
        (
            "#[language(sql)]\nfunction f() Int {\n  \"a\" \"b\"\n}\n",
            "A function holds one string, its body",
        ),
        (
            "#[language(sql)]\nfunction f(a Int?) Int {\n  \"x\"\n}\n",
            "A signature type takes no `?` or `!`",
        ),
        (
            "#[strict(true)]\n#[language(sql)]\nfunction f() Int {\n  \"x\"\n}\n",
            "#[strict] takes no arguments",
        ),
        (
            "#[volatility(Sometimes)]\nfunction f() Int {\n  \"x\"\n}\n",
            "Unknown volatility 'Sometimes'. Valid options: Volatile, Stable, Immutable",
        ),
        (
            "#[cost(10)]\nfunction f() Int {\n  \"x\"\n}\n",
            "Unknown function attribute 'cost'",
        ),
        (
            "#[execute(roles: [anon])]\nfunction f() Int {\n  \"x\"\n}\n",
            "Unknown argument 'roles' of #[execute]",
        ),
        (
            "#[language]\nfunction f() Int {\n  \"x\"\n}\n",
            "#[language] needs a value: #[language(plpgsql)]",
        ),
    ];
    for (routine, expected) in cases {
        assert_error(&schema(routine), expected);
    }
}

#[test]
fn a_parse_error_in_a_routine_leaves_the_next_declaration_parsed() {
    let source = schema(
        "#[language(sql)]\nfunction broken( Int {\n  \"x\"\n}\n\n#[language(sql)]\nfunction ok() Int {\n  \"SELECT 1\"\n}\n",
    );
    let ast = analyze(&source).ast.expect("ast");
    assert!(ast.functions().any(|f| f.name.value == "ok"));
}

#[test]
fn the_validator_applies_postgres_rules() {
    let cases = [
        (
            "function f() Int {\n  \"x\"\n}\n",
            "Function 'f' needs #[language(...)] above it",
        ),
        (
            "#[language(sql)]\n#[language(plpgsql)]\nfunction f() Int {\n  \"x\"\n}\n",
            "#[language] is written twice on function 'f'",
        ),
        (
            "#[language(plpgsql)]\n#[volatility(Stable)]\nprocedure p() {\n  \"x\"\n}\n",
            "#[volatility] applies to functions only",
        ),
        (
            "#[language(plpgsql)]\n#[strict]\nprocedure p() {\n  \"x\"\n}\n",
            "#[strict] applies to functions only",
        ),
        (
            "#[language(sql)]\n#[execute(to: [admin])]\nfunction f() Int {\n  \"x\"\n}\n",
            "names role 'admin', which the datasource's `roles` does not list",
        ),
        (
            "#[language(sql)]\n#[schema(\"app\")]\nfunction f() Int {\n  \"x\"\n}\n",
            "declares #[schema] but the datasource has no 'schemas' list",
        ),
        (
            "#[language(sql)]\nfunction f(a Int, a Int) Int {\n  \"x\"\n}\n",
            "Argument 'a' of function 'f' is declared twice",
        ),
        (
            "#[language(sql)]\nfunction f(a Trigger) Int {\n  \"x\"\n}\n",
            "Trigger is a return type, not an argument type",
        ),
        (
            "#[language(sql)]\nfunction f(a Missing) Int {\n  \"x\"\n}\n",
            "Unknown type 'Missing'",
        ),
        (
            "#[language(sql)]\nfunction f(a Int = 1, b Int) Int {\n  \"x\"\n}\n",
            "Argument 'b' of function 'f' needs a default",
        ),
        (
            "#[language(sql)]\nfunction f(a Int = now()) Int {\n  \"x\"\n}\n",
            "An argument default is a literal or dbgenerated(\"sql\")",
        ),
        (
            "#[language(plpgsql)]\nfunction f(a Int) Trigger {\n  \"x\"\n}\n",
            "A trigger function takes no arguments",
        ),
        (
            "#[language(sql)]\nfunction f() Trigger {\n  \"x\"\n}\n",
            "A SQL function cannot return Trigger",
        ),
        (
            "#[language(sql)]\nfunction f(a Int) Int {\n  \"x\"\n}\n#[language(plpgsql)]\nprocedure f(b Int) {\n  \"y\"\n}\n",
            "Procedure f(Int) is declared twice",
        ),
        (
            "#[language(sql)]\n#[search_path(\"\", public)]\nfunction f() Int {\n  \"x\"\n}\n",
            "is the empty path, and cannot be listed with schemas",
        ),
        (
            "#[language(sql)]\n#[search_path()]\nfunction f() Int {\n  \"x\"\n}\n",
            "#[search_path] needs a value",
        ),
        (
            &format!(
                "#[language(sql)]\nfunction {}() Int {{\n  \"x\"\n}}\n",
                "f".repeat(64)
            ),
            "exceeds the 63-byte identifier limit",
        ),
    ];
    for (routine, expected) in cases {
        assert_error(&schema(routine), expected);
    }
}

#[test]
fn overloads_with_different_argument_types_are_allowed() {
    let source = schema(
        "#[language(sql)]\nfunction f(a Int) Int {\n  \"SELECT a\"\n}\n\n#[language(sql)]\nfunction f(a BigInt) BigInt {\n  \"SELECT a\"\n}\n",
    );
    assert_eq!(functions_of(&source).len(), 2);
}

#[test]
fn execute_needs_the_datasource_roles() {
    let source =
        schema("#[language(sql)]\n#[execute(to: [anon])]\nfunction f() Int {\n  \"x\"\n}\n")
            .replace("  roles      = [anon, authenticated]\n", "");
    assert_error(&source, "#[execute] needs the datasource to list the roles");
}

#[test]
fn routines_follow_the_datasource_schemas() {
    let source = schema("#[language(sql)]\nfunction f() Int {\n  \"x\"\n}\n").replace(
        "  extensions = [plv8]\n",
        "  extensions = [plv8]\n  schemas    = [\"public\", \"app\"]\n",
    );
    let source = source.replace(
        "  @@map(\"posts\")\n",
        "  @@map(\"posts\")\n  @@schema(\"app\")\n",
    );
    assert_error(&source, "Function 'f' must declare #[schema(\"...\")]");

    let with_schema = source.replace("function f()", "#[schema(\"apps\")]\nfunction f()");
    assert_error(
        &with_schema,
        "Schema 'apps' on function 'f' is not declared",
    );

    let fine = source.replace("function f()", "#[schema(\"app\")]\nfunction f()");
    let functions = functions_of(&fine);
    assert_eq!(functions[0].schema.as_deref(), Some("app"));

    let rows = fine.replace(") Int {", ") Post {");
    assert_eq!(
        functions_of(&rows)[0].returns,
        Some(FunctionTypeIr::Rows {
            model: "Post".to_string(),
            table: "posts".to_string(),
            schema: Some("app".to_string()),
            array: false,
        })
    );
}

#[test]
fn other_providers_reject_routines() {
    for provider in ["mysql", "sqlite"] {
        let source = format!(
            "datasource db {{\n  provider = \"{provider}\"\n  url = \"x\"\n}}\n\n#[language(sql)]\nfunction f() Int {{\n  \"SELECT 1\"\n}}\n"
        );
        assert_error(
            &source,
            &format!("Function 'f' is not supported by provider '{provider}'"),
        );
    }
}

#[test]
fn manage_functions_is_a_postgres_boolean() {
    let source = DATASOURCE.replace(
        "  extensions = [plv8]\n",
        "  extensions = [plv8]\n  manage_functions = true\n",
    );
    let ir = validate_schema_source(&source).unwrap().ir;
    assert!(ir.datasource.unwrap().manage_functions);
    assert!(
        !validate_schema_source(DATASOURCE)
            .unwrap()
            .ir
            .datasource
            .unwrap()
            .manage_functions
    );

    assert_error(
        &source.replace("manage_functions = true", "manage_functions = \"yes\""),
        "manage_functions",
    );
    let sqlite =
        "datasource db {\n  provider = \"sqlite\"\n  url = \"x\"\n  manage_functions = true\n}\n";
    assert_error(sqlite, "manage_functions");
}

#[test]
fn a_type_modifier_in_a_signature_is_ignored_and_said_so() {
    let source =
        schema("#[language(sql)]\nfunction f(a Decimal(10, 2)) VarChar(20) {\n  \"x\"\n}\n");
    let warnings = warnings_of(&source);
    assert_eq!(
        warnings
            .iter()
            .filter(|w| w.contains("PostgreSQL ignores the"))
            .count(),
        2,
        "{warnings:#?}"
    );
}

#[test]
fn format_orders_attributes_and_keeps_comments_and_bodies() {
    let source = schema(
        r#"
// Recent posts.
#[execute(to: [anon])] // who calls it
#[language(sql)]
// The language goes first.
function   recent( a   Int,b Int=2 )   Post[]   {
      """
      SELECT *
        FROM posts
      """
}
"#,
    );
    let outcome = nautilus_schema::parse_schema_source_with_recovery(&source).unwrap();
    let output = format_schema(&outcome.ast, &source);
    assert!(
        output.contains(
            "// Recent posts.\n#[language(sql)]\n#[execute(to: [anon])]  // who calls it\n// The language goes first.\nfunction recent(a Int, b Int = 2) Post[] {\n  \"\"\"\n  SELECT *\n    FROM posts\n  \"\"\"\n}\n"
        ),
        "{output}"
    );
    let again = nautilus_schema::parse_schema_source_with_recovery(&output).unwrap();
    assert_eq!(format_schema(&again.ast, &output), output);
}

#[test]
fn format_wraps_a_long_header_one_argument_per_line() {
    let source = schema(
        "#[language(sql)]\nfunction a_function_with_a_long_name(first_argument BigInt, second_argument BigInt, third_argument String = \"x\") Int {\n  \"SELECT 1\"\n}\n",
    );
    let outcome = nautilus_schema::parse_schema_source_with_recovery(&source).unwrap();
    let output = format_schema(&outcome.ast, &source);
    assert!(
        output.contains(
            "function a_function_with_a_long_name(\n  first_argument BigInt,\n  second_argument BigInt,\n  third_argument String = \"x\",\n) Int {\n  \"SELECT 1\"\n}"
        ),
        "{output}"
    );
    let again = nautilus_schema::parse_schema_source_with_recovery(&output).unwrap();
    assert_eq!(format_schema(&again.ast, &output), output);
    assert_eq!(functions_of(&output).len(), 1);
}

#[test]
fn completion_offers_attribute_names_not_yet_written() {
    let source = schema("#[language(sql)]\n#[|]\n#[strict]\nfunction f() Int {\n  \"x\"\n}\n");
    let labels = labels_at(&source, "#[|");
    assert!(labels.contains(&"volatility()".to_string()), "{labels:?}");
    assert!(
        labels.contains(&"execute(to: [])".to_string()),
        "{labels:?}"
    );
    assert!(
        !labels.iter().any(|l| l.starts_with("language")),
        "{labels:?}"
    );
    assert!(
        !labels.iter().any(|l| l.starts_with("strict")),
        "{labels:?}"
    );
    assert!(!labels.iter().any(|l| l.starts_with('@')), "{labels:?}");

    let procedure = schema("#[|]\nprocedure p() {\n  \"x\"\n}\n");
    let labels = labels_at(&procedure, "#[|");
    assert!(labels.contains(&"language()".to_string()), "{labels:?}");
    assert!(
        !labels.iter().any(|l| l.starts_with("volatility")),
        "{labels:?}"
    );
    assert!(!labels.iter().any(|l| l == "strict"), "{labels:?}");

    let items = completion(&schema("#[la"), schema("#[la").len());
    let language = items.iter().find(|i| i.label == "language()").unwrap();
    assert_eq!(language.kind, CompletionKind::FunctionAttribute);
    assert_eq!(
        language.insert_text.as_deref(),
        Some("language(${1|plpgsql,sql|})")
    );

    let items = completion(&schema("#"), schema("#").len());
    let strict = items.iter().find(|i| i.label == "strict").unwrap();
    assert_eq!(strict.insert_text.as_deref(), Some("[strict]"));
}

#[test]
fn completion_offers_the_values_of_the_attribute_under_the_cursor() {
    let cases: [(&str, &str, &[&str], &[&str]); 8] = [
        (
            "#[volatility(|)]",
            "(|",
            &["Stable", "Immutable", "Volatile"],
            &["Definer"],
        ),
        ("#[security(|)]", "(|", &["Definer", "Invoker"], &["Stable"]),
        (
            "#[language(|)]",
            "(|",
            &["plpgsql", "sql", "plv8"],
            &["Stable"],
        ),
        (
            "#[language(sql|)]",
            "(sql|",
            &["plpgsql", "sql", "plv8"],
            &[],
        ),
        ("#[execute(|)]", "(|", &["to: []"], &["anon"]),
        (
            "#[execute(to: [|])]",
            "[|",
            &["anon", "authenticated"],
            &["to: []"],
        ),
        (
            "#[execute(to: [anon, |])]",
            ", |",
            &["authenticated"],
            &["anon"],
        ),
        ("#[search_path(|)]", "(|", &["\"\"", "public"], &["anon"]),
    ];
    for (attribute, marker, wanted, unwanted) in cases {
        let source = schema(&format!("{attribute}\nfunction f() Int {{\n  \"x\"\n}}\n"));
        let labels = labels_at(&source, marker);
        for label in wanted {
            assert!(
                labels.contains(&label.to_string()),
                "{attribute}: {labels:?}"
            );
        }
        for label in unwanted {
            assert!(
                !labels.contains(&label.to_string()),
                "{attribute}: {labels:?}"
            );
        }
    }

    let source = schema("#[search_path(public, |)]\nfunction f() Int {\n  \"x\"\n}\n");
    let labels = labels_at(&source, ", |");
    assert!(!labels.contains(&"\"\"".to_string()), "{labels:?}");
    assert!(!labels.contains(&"public".to_string()), "{labels:?}");
}

#[test]
fn completion_offers_types_by_position_in_the_signature() {
    let source = schema("#[language(sql)]\nfunction f(a |) Int {\n  \"x\"\n}\n");
    let args = labels_at(&source, "a |");
    for label in ["Int", "Uuid", "Status", "Address", "Post", "\"numeric\""] {
        assert!(args.contains(&label.to_string()), "{label}: {args:?}");
    }
    for label in ["Trigger", "Void", "Post[]", "Decimal", "VarChar(n)", "@id"] {
        assert!(!args.contains(&label.to_string()), "{label}: {args:?}");
    }

    let source = schema("#[language(sql)]\nfunction f(a Int) |{\n  \"x\"\n}\n");
    let returns = labels_at(&source, ") |");
    for label in ["Int", "Status", "Post", "Post[]", "Trigger", "Void"] {
        assert!(returns.contains(&label.to_string()), "{label}: {returns:?}");
    }

    let source = schema("#[language(plpgsql)]\nprocedure p(a Int) |{\n  \"x\"\n}\n");
    assert!(labels_at(&source, ") |").is_empty());

    let source = schema("#[language(sql)]\nfunction f(|) Int {\n  \"x\"\n}\n");
    assert!(labels_at(&source, "f(|").is_empty());

    let source = schema("#[language(sql)]\nfunction f(a Int = |) Int {\n  \"x\"\n}\n");
    assert_eq!(
        labels_at(&source, "= |"),
        ["dbgenerated(\"\")", "true", "false"]
    );
}

#[test]
fn completion_is_quiet_in_the_body_and_offers_the_body_after_the_brace() {
    let source =
        schema("#[language(sql)]\nfunction f() Int {\n  \"\"\"\n  SELECT |\n  \"\"\"\n}\n");
    assert!(labels_at(&source, "SELECT |").is_empty());

    let source = schema("#[language(sql)]\nfunction f() Int {\n  |\n}\n");
    assert_eq!(labels_at(&source, "  |"), ["\"\"\""]);

    let source = schema("#[language(sql)]\n|");
    let labels = labels_at(&source, "\n|");
    assert_eq!(labels, ["function", "procedure"]);

    let source = schema("#[language(sql)]\n#[strict]\n|");
    assert_eq!(labels_at(&source, "\n|"), ["function"]);

    let top = labels_at(&schema("\n|"), "\n|");
    assert!(top.contains(&"function".to_string()), "{top:?}");
    assert!(top.contains(&"procedure".to_string()), "{top:?}");

    let sqlite = "datasource db {\n  provider = \"sqlite\"\n  url = \"x\"\n}\n\n|";
    let top = labels_at(sqlite, "\n|");
    assert!(!top.contains(&"function".to_string()), "{top:?}");
}

#[test]
fn completion_still_works_in_models() {
    let source = schema("\nmodel Other {\n  id Int @|\n}\n");
    let labels = labels_at(&source, "@|");
    assert!(labels.contains(&"id".to_string()), "{labels:?}");
}

#[test]
fn hover_explains_attributes_values_types_and_the_routine() {
    let source = schema(ROUTINES);
    let at = |needle: &str, shift: usize| {
        hover(&source, source.find(needle).unwrap() + shift)
            .map(|h| h.content)
            .unwrap_or_default()
    };
    assert!(at("#[volatility(Stable)]", 3).contains("**#[volatility"));
    assert!(at("Stable)]", 1).starts_with("**Stable**"));
    assert!(at("Definer)]", 1).starts_with("**Definer**"));
    assert!(at("language(sql)", 10).starts_with("**sql**"));
    assert!(at("[authenticated, anon]", 3).contains("A role of the datasource's `roles`"));
    assert!(at("function recent_posts", 2).starts_with("**function**"));
    assert!(at("procedure archive", 2).starts_with("**procedure**"));

    let summary = at("recent_posts(", 2);
    assert!(
        summary.starts_with("**function** `recent_posts(author_id BigInt, lim Int = 20) Post[]`"),
        "{summary}"
    );
    assert!(
        summary.contains("**Language:** `sql` · `Stable`"),
        "{summary}"
    );
    assert!(
        summary.contains("**EXECUTE:** `authenticated`, `anon`"),
        "{summary}"
    );
    assert!(
        summary.contains("Returns a set of rows of `posts` (`SETOF posts`)."),
        "{summary}"
    );

    assert!(at(") Post[]", 3).contains("SETOF posts"));
    assert!(at("Trigger {", 1).starts_with("**Trigger**"));
    assert!(at("lim Int", 5).starts_with("**Int**"));
    assert!(at("lim Int", 1).starts_with("**lim**: `Int`"));
    assert!(at("status Status,", 9).starts_with("**enum** `Status`"));
    assert!(at("\"text\"", 2).starts_with("**SQL type** `text`"));
    assert_eq!(hover(&source, source.find("RAISE").unwrap()), None);
}

#[test]
fn outline_lists_routines_with_their_signature() {
    let source = schema(ROUTINES);
    let ast = analyze(&source).ast.unwrap();
    let symbols = document_symbols(&ast);
    let routines: Vec<_> = symbols
        .iter()
        .filter(|s| {
            matches!(
                s.kind,
                DocumentSymbolKind::Function | DocumentSymbolKind::Procedure
            )
        })
        .map(|s| (s.name.as_str(), s.kind, s.detail.as_deref().unwrap_or("")))
        .collect();
    assert_eq!(
        routines,
        [
            (
                "recent_posts",
                DocumentSymbolKind::Function,
                "(BigInt, Int) Post[]"
            ),
            ("touch", DocumentSymbolKind::Function, "() Trigger"),
            (
                "archive",
                DocumentSymbolKind::Procedure,
                "(Status, \"text\", Address[])"
            ),
            ("ping", DocumentSymbolKind::Function, "()"),
        ]
    );
    let args: Vec<_> = symbols
        .iter()
        .find(|s| s.name == "recent_posts")
        .unwrap()
        .children
        .iter()
        .map(|c| (c.name.as_str(), c.kind))
        .collect();
    assert_eq!(
        args,
        [
            ("author_id", DocumentSymbolKind::Argument),
            ("lim", DocumentSymbolKind::Argument)
        ]
    );
}

#[test]
fn types_in_a_signature_are_references_and_follow_a_rename() {
    let source = schema(ROUTINES);
    let found = references(&source, source.find("model Post").unwrap() + 7).unwrap();
    let in_signature = source.find(") Post[]").unwrap() + 2;
    assert!(
        found
            .references
            .iter()
            .any(|span| span.start == in_signature),
        "{found:?}"
    );

    let edits = rename(&source, source.find("enum Status").unwrap() + 6, "State").unwrap();
    let mut renamed = source.clone();
    for edit in edits.iter().rev() {
        renamed.replace_range(edit.span.start..edit.span.end, &edit.new_text);
    }
    assert!(
        renamed.contains("procedure archive(status State,"),
        "{renamed}"
    );
    let functions = functions_of(&renamed);
    assert_eq!(
        functions[2].args[0].ty,
        FunctionTypeIr::Enum {
            db_name: "status".to_string(),
            array: false
        }
    );

    let ast = analyze(&source).ast.unwrap();
    let tokens = analyze(&source).tokens;
    let marked: Vec<_> = semantic_tokens(&ast, &tokens)
        .into_iter()
        .filter(|t| t.span.start > source.find("#[language(sql)]").unwrap())
        .map(|t| (&source[t.span.start..t.span.end], t.kind))
        .collect();
    assert_eq!(
        marked,
        [
            ("Post", SemanticKind::ModelRef),
            ("Status", SemanticKind::EnumRef),
            ("Address", SemanticKind::CompositeTypeRef),
        ]
    );
}
