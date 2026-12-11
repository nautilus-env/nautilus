//! What the generated clients make of `function` and `procedure` blocks: the
//! `#[client_name(...)]` attribute, the method name each language gives a
//! routine, and the overloads each language can hold.

use nautilus_schema::ir::{ClientProvider, FunctionIr, FunctionTypeIr, ScalarType};
use nautilus_schema::{
    Severity, analyze, completion, format_schema, hover, validate_schema_source,
};

const DATASOURCE: &str = r#"datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
}

enum Mood {
  Happy
  Sad
}

model Post {
  id   BigInt @id
  mood Mood
  @@map("posts")
}
"#;

fn schema(generator: Option<&str>, routines: &str) -> String {
    let generator = generator
        .map(|provider| {
            let java = if provider == "nautilus-client-java" {
                "  output      = \"./gen\"\n  package     = \"com.acme.db\"\n  group_id    = \"com.acme\"\n  artifact_id = \"db\"\n"
            } else {
                ""
            };
            format!("generator client {{\n  provider = \"{provider}\"\n{java}}}\n")
        })
        .unwrap_or_default();
    format!("{DATASOURCE}{generator}{routines}")
}

fn routine(header: &str) -> String {
    format!("\n#[language(sql)]\n{header} {{\n  \"SELECT 1\"\n}}\n")
}

fn routines(headers: &[&str]) -> String {
    headers.iter().map(|header| routine(header)).collect()
}

fn diagnostics(source: &str, severity: Severity) -> Vec<String> {
    analyze(source)
        .diagnostics
        .into_iter()
        .filter(|d| d.severity == severity)
        .map(|d| d.message)
        .collect()
}

fn errors(source: &str) -> Vec<String> {
    diagnostics(source, Severity::Error)
}

fn assert_clean(source: &str) {
    let errors = errors(source);
    assert!(errors.is_empty(), "expected no errors, got {errors:#?}");
}

fn assert_error(source: &str, expected: &str) {
    let errors = errors(source);
    assert!(
        errors.iter().any(|e| e.contains(expected)),
        "expected an error containing {expected:?}, got {errors:#?}"
    );
}

fn functions_of(source: &str) -> Vec<FunctionIr> {
    validate_schema_source(source)
        .unwrap_or_else(|e| panic!("{e}"))
        .ir
        .functions
}

#[test]
fn client_name_reaches_the_ir_and_format_writes_it_last() {
    let source = schema(
        None,
        r#"
#[client_name(search_limited)]
#[language(sql)]
#[volatility(Stable)]
function search(q String, lim Int = 10) Post[] {
  "SELECT * FROM posts LIMIT lim"
}
"#,
    );
    let functions = functions_of(&source);
    assert_eq!(functions[0].client_name.as_deref(), Some("search_limited"));

    let outcome = nautilus_schema::parse_schema_source_with_recovery(&source).unwrap();
    let output = format_schema(&outcome.ast, &source);
    assert!(
        output.contains(
            "#[language(sql)]\n#[volatility(Stable)]\n#[client_name(search_limited)]\nfunction search("
        ),
        "{output}"
    );
    let again = nautilus_schema::parse_schema_source_with_recovery(&output).unwrap();
    assert_eq!(format_schema(&again.ast, &output), output);
}

#[test]
fn each_language_spells_the_method_name_its_own_way() {
    let mut functions = functions_of(&schema(
        None,
        &routines(&[
            "function posts_by_mood(wanted Mood) Post[]",
            "function getUserByID(id Int) Int",
            "function v2_lookup() Int",
        ]),
    ));
    let name = |function: &FunctionIr, provider| function.client_method_name(provider);
    assert_eq!(name(&functions[0], ClientProvider::Python), "posts_by_mood");
    assert_eq!(name(&functions[0], ClientProvider::Rust), "posts_by_mood");
    assert_eq!(
        name(&functions[0], ClientProvider::JavaScript),
        "postsByMood"
    );
    assert_eq!(name(&functions[0], ClientProvider::Java), "postsByMood");
    assert_eq!(
        name(&functions[1], ClientProvider::Python),
        "get_user_by_id"
    );
    assert_eq!(name(&functions[1], ClientProvider::Java), "getUserById");
    assert_eq!(name(&functions[2], ClientProvider::JavaScript), "v2Lookup");

    functions[0].client_name = Some("happy_posts".to_string());
    assert_eq!(name(&functions[0], ClientProvider::Python), "happy_posts");
    assert_eq!(
        name(&functions[0], ClientProvider::JavaScript),
        "happyPosts"
    );
}

#[test]
fn client_name_is_snake_case_and_has_no_effect_on_a_trigger_function() {
    assert_error(
        &schema(
            None,
            "\n#[language(sql)]\n#[client_name(searchLimited)]\nfunction search() Int {\n  \"SELECT 1\"\n}\n",
        ),
        "#[client_name] is written in snake_case",
    );
    assert_error(
        &schema(
            None,
            "\n#[language(sql)]\n#[client_name(a)]\n#[client_name(b)]\nfunction search() Int {\n  \"SELECT 1\"\n}\n",
        ),
        "#[client_name] is written twice",
    );
    let source = schema(
        None,
        "\n#[language(plpgsql)]\n#[client_name(touch_row)]\nfunction touch() Trigger {\n  \"BEGIN RETURN NEW; END;\"\n}\n",
    );
    assert_clean(&source);
    let warnings = diagnostics(&source, Severity::Warning);
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("A trigger function has no method in the generated clients")),
        "{warnings:#?}"
    );
}

#[test]
fn the_rust_client_takes_no_overloads() {
    let overloads = routines(&[
        "function search(q String) Post[]",
        "function search(q String, lim Int) Post[]",
    ]);
    assert_error(
        &schema(Some("nautilus-client-rs"), &overloads),
        "Function 'search(String, Int)' and function 'search(String)' are both `search` in the \
         Rust client, and the Rust client has no overloads",
    );
    assert_clean(&schema(
        Some("nautilus-client-rs"),
        &format!(
            "{}\n#[language(sql)]\n#[client_name(search_limited)]\nfunction search(q String, lim Int) Post[] {{\n  \"SELECT 1\"\n}}\n",
            routine("function search(q String) Post[]")
        ),
    ));
    // Two SQL names one client name.
    assert_error(
        &schema(
            Some("nautilus-client-rs"),
            &routines(&["function getUser() Int", "function get_user(a Int) Int"]),
        ),
        "are both `get_user` in the Rust client",
    );
}

#[test]
fn java_overloads_need_different_required_types() {
    let java = |headers: &[&str]| schema(Some("nautilus-client-java"), &routines(headers));
    assert_clean(&java(&[
        "function find(a Int) Int",
        "function find(a BigInt) Int",
    ]));
    assert_clean(&java(&[
        "function find(a Int) Int",
        "function find(a Int, b Int) Int",
    ]));
    assert_clean(&java(&[
        "function find(a String) Int",
        "function find(a \"tsvector\") Int",
    ]));
    assert_error(
        &java(&["function find(a Int) Int", "function find(b Int) Int"]),
        "their required arguments are the same Java types, so both would be the method \
         `find(Integer)`",
    );
    assert_error(
        &java(&[
            "function find(a Int) Int",
            "function find(a Int, b Int = 1) Int",
        ]),
        "the method `find(Integer)`",
    );
    assert_error(
        &java(&[
            "function find(a Int[]) Int",
            "function find(a String[]) Int",
        ]),
        "the method `find(List)`",
    );
    assert_error(
        &java(&[
            "function find(a String) Int",
            "function find(a VarChar(20)) Int",
        ]),
        "the method `find(String)`",
    );
}

#[test]
fn python_and_javascript_overloads_need_different_argument_names() {
    for provider in ["nautilus-client-py", "nautilus-client-js"] {
        let source = |headers: &[&str]| schema(Some(provider), &routines(headers));
        assert_clean(&source(&[
            "function search(q String) Post[]",
            "function search(q String, lim Int) Post[]",
        ]));
        assert_clean(&source(&[
            "function search(q String) Post[]",
            "function search(tag String, lim Int = 5) Post[]",
        ]));
        assert_error(
            &source(&["function find(x Int) Int", "function find(x String) Int"]),
            "picks an overload by the names of the arguments passed, and a call with x could \
             run either",
        );
        assert_error(
            &source(&[
                "function find(a Int) Int",
                "function find(a Int, b Int = 1) Int",
            ]),
            "a call with a could run either",
        );
        assert_error(
            &source(&[
                "function now_utc() Int",
                "function now_utc(tz String = \"UTC\") Int",
            ]),
            "a call with no arguments could run either",
        );
    }
    assert_error(
        &schema(
            Some("nautilus-client-js"),
            &routines(&["function find(x Int) Int", "function find(x String) Int"]),
        ),
        "are both `find` in the JavaScript client",
    );
}

#[test]
fn functions_and_procedures_and_trigger_functions_do_not_share_names() {
    let source = schema(
        Some("nautilus-client-rs"),
        &format!(
            "{}{}\n#[language(plpgsql)]\nfunction sync() Trigger {{\n  \"BEGIN RETURN NEW; END;\"\n}}\n",
            routine("function sync(a Int) Int"),
            "\n#[language(plpgsql)]\nprocedure sync(a Int, b Int) {\n  \"BEGIN END;\"\n}\n"
        ),
    );
    assert_clean(&source);
}

#[test]
fn without_a_generator_overloads_are_not_checked() {
    assert_clean(&schema(
        None,
        &routines(&["function find(a Int) Int", "function find(a String) Int"]),
    ));
}

#[test]
fn completion_and_hover_know_client_name() {
    let source = schema(
        None,
        "\n#[language(sql)]\n#[]\nfunction search() Int {\n  \"SELECT 1\"\n}\n",
    );
    let offset = source.find("#[]").unwrap() + 2;
    let labels: Vec<String> = completion(&source, offset)
        .into_iter()
        .map(|item| item.label)
        .collect();
    assert!(labels.iter().any(|l| l == "client_name()"), "{labels:?}");

    let source = schema(
        None,
        "\n#[language(sql)]\n#[client_name(find_one)]\nfunction search() Int {\n  \"SELECT 1\"\n}\n",
    );
    let at = |needle: &str, shift: usize| {
        hover(&source, source.find(needle).unwrap() + shift)
            .map(|h| h.content)
            .unwrap_or_default()
    };
    assert!(at("client_name(", 2).starts_with("**#[client_name(name)]**"));
    assert!(at("search()", 2).contains("**Client name:** `find_one`"));
}

#[test]
fn postgres_type_spells_a_signature_type() {
    let ty = |ty: FunctionTypeIr| ty.postgres_type();
    assert_eq!(
        ty(FunctionTypeIr::Scalar {
            scalar: ScalarType::DateTime,
            array: true
        }),
        "timestamp without time zone[]"
    );
    assert_eq!(
        ty(FunctionTypeIr::Enum {
            db_name: "mood".to_string(),
            array: false
        }),
        "\"mood\""
    );
    assert_eq!(
        ty(FunctionTypeIr::Rows {
            model: "Post".to_string(),
            table: "posts".to_string(),
            schema: Some("app".to_string()),
            array: true
        }),
        "\"app\".\"posts\"[]"
    );
    assert_eq!(ty(FunctionTypeIr::Sql("tsvector".to_string())), "tsvector");
}
