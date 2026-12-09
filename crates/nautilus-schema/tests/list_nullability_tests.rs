//! Lists written `[]`, `[]?` and `[]!`: only `[]!` makes the column NOT NULL.

use nautilus_schema::analysis::document_symbols;
use nautilus_schema::ast::{Declaration, FieldModifier};
use nautilus_schema::{format_schema, hover, ir::ResolvedFieldType, validate_schema_source};

const SCHEMA: &str = r#"datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
}

enum Kind {
  A
  B
}

type Address {
  street String
  lines  String[]!
  notes  String[]?
}

model Item {
  id     Int       @id
  tags   String[]
  maybe  String[]?
  labels String[]! @default([])
  kinds  Kind[]!
  homes  Address[]!
}
"#;

#[test]
fn list_modifiers_parse_into_their_own_variants() {
    let outcome = validate_schema_source(SCHEMA).unwrap();
    let model = outcome
        .ast
        .declarations
        .iter()
        .find_map(|decl| match decl {
            Declaration::Model(model) => Some(model),
            _ => None,
        })
        .unwrap();
    let modifiers: Vec<_> = model.fields.iter().map(|f| f.modifier).collect();
    assert_eq!(
        modifiers,
        [
            FieldModifier::None,
            FieldModifier::Array,
            FieldModifier::OptionalArray,
            FieldModifier::NotNullArray,
            FieldModifier::NotNullArray,
            FieldModifier::NotNullArray,
        ]
    );
    for field in &model.fields[1..] {
        assert!(field.is_array(), "{}", field.name.value);
        assert!(!field.is_optional() && !field.is_not_null());
    }
}

#[test]
fn only_not_null_lists_are_required() {
    let ir = validate_schema_source(SCHEMA).unwrap().ir;
    let item = &ir.models["Item"];
    let required: Vec<_> = item
        .fields
        .iter()
        .map(|f| (f.logical_name.as_str(), f.is_array, f.is_required))
        .collect();
    assert_eq!(
        required,
        [
            ("id", false, true),
            ("tags", true, false),
            ("maybe", true, false),
            ("labels", true, true),
            ("kinds", true, true),
            ("homes", true, true),
        ]
    );
    assert!(matches!(
        item.fields[4].field_type,
        ResolvedFieldType::Enum { .. }
    ));

    let address = &ir.composite_types["Address"];
    let required: Vec<_> = address
        .fields
        .iter()
        .map(|f| (f.logical_name.as_str(), f.is_array, f.is_required))
        .collect();
    assert_eq!(
        required,
        [
            ("street", false, true),
            ("lines", true, true),
            ("notes", true, false)
        ]
    );
}

#[test]
fn formatter_keeps_each_list_spelling() {
    let outcome = validate_schema_source(SCHEMA).unwrap();
    let formatted = format_schema(&outcome.ast, SCHEMA);
    for line in [
        "tags   String[]\n",
        "maybe  String[]?\n",
        "labels String[]!  @default([])\n",
        "kinds  Kind[]!\n",
        "homes  Address[]!\n",
        "lines  String[]!\n",
        "notes  String[]?\n",
    ] {
        assert!(formatted.contains(line), "missing {line:?} in\n{formatted}");
    }
    let again = validate_schema_source(&formatted).unwrap();
    assert_eq!(format_schema(&again.ast, &formatted), formatted);
    let shape = |ir: &nautilus_schema::ir::SchemaIr| -> Vec<(String, bool, bool)> {
        ir.models["Item"]
            .fields
            .iter()
            .map(|f| (f.logical_name.clone(), f.is_array, f.is_required))
            .collect()
    };
    assert_eq!(shape(&again.ir), shape(&outcome.ir));
}

#[test]
fn relation_lists_take_neither_list_modifier() {
    for modifier in ["[]?", "[]!"] {
        let source = format!(
            r#"
model User {{
  id    Int    @id
  posts Post{modifier}
}}

model Post {{
  id       Int  @id
  authorId Int
  author   User @relation(fields: [authorId], references: [id])
}}
"#
        );
        let error = validate_schema_source(&source).unwrap_err().to_string();
        assert!(
            error.contains(&format!(
                "The `{modifier}` modifier cannot be used on relation fields"
            )),
            "{error}"
        );
    }
}

#[test]
fn an_ignored_not_null_list_without_default_needs_an_ignored_model() {
    let source = r#"
datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
}

model Item {
  id     Int      @id
  labels String[]! @ignore
}
"#;
    let error = validate_schema_source(source).unwrap_err().to_string();
    assert!(
        error.contains("Field 'labels' in model 'Item' is @ignore'd but required"),
        "{error}"
    );

    for allowed in [
        "labels String[]! @ignore @default([])",
        "labels String[]  @ignore",
        "labels String[]? @ignore",
    ] {
        let source = source.replace("labels String[]! @ignore", allowed);
        validate_schema_source(&source).unwrap_or_else(|e| panic!("{allowed}: {e}"));
    }
}

#[test]
fn hover_and_outline_show_the_list_modifier() {
    let offset = SCHEMA.find("labels String").unwrap() + 1;
    let info = hover(SCHEMA, offset).expect("hover on labels");
    assert!(info.content.contains("`String[]!`"), "{}", info.content);
    assert!(info.content.contains("_not null_"), "{}", info.content);

    let offset = SCHEMA.find("maybe  String").unwrap() + 1;
    let info = hover(SCHEMA, offset).expect("hover on maybe");
    assert!(info.content.contains("`String[]?`"), "{}", info.content);
    assert!(info.content.contains("_nullable_"), "{}", info.content);

    let outcome = validate_schema_source(SCHEMA).unwrap();
    let symbols = document_symbols(&outcome.ast);
    let item = symbols.iter().find(|s| s.name == "Item").unwrap();
    let details: Vec<_> = item
        .children
        .iter()
        .map(|s| s.detail.as_deref().unwrap_or_default())
        .collect();
    assert_eq!(
        details,
        [
            "Int",
            "String[]",
            "String[]?",
            "String[]!",
            "Kind[]!",
            "Address[]!"
        ]
    );
}
