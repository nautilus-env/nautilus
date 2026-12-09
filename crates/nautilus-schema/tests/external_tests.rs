//! `@@external`: a table another system owns, which managed models point
//! foreign keys at.

use nautilus_schema::ir::ResolvedFieldType;
use nautilus_schema::{completion, format_schema, hover, validate_schema_source};

const POSTGRES: &str = r#"datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
}
"#;

const SUPABASE: &str = r#"datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
}

model AuthUser {
  id Uuid @id

  @@map("users")
  @@schema("auth")
  @@external
}

model Profile {
  id   Uuid     @id
  name String
  user AuthUser @relation(fields: [id], references: [id], onDelete: Cascade)
}
"#;

fn error_of(source: &str) -> String {
    validate_schema_source(source).unwrap_err().to_string()
}

#[test]
fn an_external_model_may_name_a_schema_without_a_schemas_list() {
    let ir = validate_schema_source(SUPABASE).unwrap().ir;
    let user = ir.get_model("AuthUser").unwrap();
    assert!(user.is_external);
    assert!(!user.is_ignored);
    assert_eq!(user.schema.as_deref(), Some("auth"));
    assert_eq!(user.db_name, "users");

    let profile = ir.get_model("Profile").unwrap();
    assert!(!profile.is_external);
    let relation = profile.find_field("user").unwrap();
    let ResolvedFieldType::Relation(relation) = &relation.field_type else {
        panic!("user should be a relation");
    };
    assert_eq!(relation.target_model, "AuthUser");
    assert_eq!(relation.fields, ["id"]);
}

#[test]
fn an_external_model_may_name_a_schema_outside_the_schemas_list() {
    let source = r#"datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
  schemas  = ["public"]
}

model AuthUser {
  id Uuid @id
  @@map("users")
  @@schema("auth")
  @@external
}

model Profile {
  id   Uuid     @id
  user AuthUser @relation(fields: [id], references: [id])
  @@schema("public")
}
"#;
    let ir = validate_schema_source(source).unwrap().ir;
    assert_eq!(
        ir.get_model("AuthUser").unwrap().schema.as_deref(),
        Some("auth")
    );

    let managed = source.replace(
        "  @@schema(\"auth\")\n  @@external\n",
        "  @@schema(\"auth\")\n",
    );
    let error = error_of(&managed);
    assert!(
        error.contains("Schema 'auth' on model 'AuthUser' is not declared"),
        "{error}"
    );
}

#[test]
fn an_external_model_still_needs_its_schema_when_the_datasource_lists_several() {
    let source = r#"datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
  schemas  = ["public", "app"]
}

model Legacy {
  id Int @id
  @@external
}
"#;
    let error = error_of(source);
    assert!(error.contains("must declare @@schema"), "{error}");
}

#[test]
fn schema_on_an_external_model_is_postgres_only() {
    for provider in ["mysql", "sqlite"] {
        let source = format!(
            r#"datasource db {{
  provider = "{provider}"
  url      = env("DATABASE_URL")
}}

model Legacy {{
  id Int @id
  @@schema("auth")
  @@external
}}
"#
        );
        let error = error_of(&source);
        assert!(
            error.contains("@@schema on @@external model 'Legacy' is only supported for the 'postgresql' provider"),
            "{provider}: {error}"
        );

        let without_schema = source.replace("  @@schema(\"auth\")\n", "");
        let ir = validate_schema_source(&without_schema).unwrap().ir;
        assert!(ir.get_model("Legacy").unwrap().is_external, "{provider}");
    }
}

#[test]
fn clients_see_neither_the_external_model_nor_the_relations_into_it() {
    let ir = validate_schema_source(SUPABASE).unwrap().ir;
    let pruned = ir.without_ignored();
    assert!(pruned.get_model("AuthUser").is_none());
    let profile = pruned.get_model("Profile").unwrap();
    assert!(profile.find_field("user").is_none());
    assert!(profile.find_field("id").is_some());
    assert!(profile.find_field("name").is_some());
}

#[test]
fn the_opposite_field_on_an_external_model_is_optional_but_still_pairs() {
    let source = SUPABASE.replace(
        "  id Uuid @id\n\n  @@map(\"users\")",
        "  id      Uuid     @id\n  profile Profile?\n\n  @@map(\"users\")",
    );
    let ir = validate_schema_source(&source).unwrap().ir;
    assert!(
        ir.get_model("AuthUser")
            .unwrap()
            .find_field("profile")
            .is_some()
    );

    let named = SUPABASE.replace(
        "@relation(fields: [id]",
        "@relation(name: \"owner\", fields: [id]",
    );
    let named = named.replace(
        "  id Uuid @id\n\n  @@map(\"users\")",
        "  id      Uuid     @id\n  profile Profile? @relation(name: \"other\")\n\n  @@map(\"users\")",
    );
    let error = error_of(&named);
    assert!(
        error.contains("expects an opposite relation field on model 'AuthUser'"),
        "{error}"
    );
}

#[test]
fn an_external_model_needs_no_primary_key() {
    let source = format!(
        r#"{POSTGRES}
model Account {{
  code String @unique
  @@external
}}

model Order {{
  id          Int     @id
  accountCode String
  account     Account @relation(fields: [accountCode], references: [code])
}}
"#
    );
    validate_schema_source(&source).unwrap();
}

#[test]
fn ddl_only_attributes_are_rejected_on_an_external_model() {
    let cases = [
        ("name String @default(\"x\")", "@default"),
        ("seen DateTime @updatedAt", "@updatedAt"),
        ("total Int @computed(id * 2, Stored)", "@computed"),
        ("age Int @check(age > 0)", "@check"),
        ("tags String[] @store(json)", "@store"),
        ("secret String @omit", "@omit"),
    ];
    for (field, label) in cases {
        let source = format!(
            r#"{POSTGRES}
model Legacy {{
  id Int @id
  {field}
  @@external
}}
"#
        );
        let error = error_of(&source);
        assert!(
            error.contains(&format!("cannot declare {label}: the model is @@external")),
            "{label}: {error}"
        );
    }

    for (attribute, label) in [("@@index([id])", "@@index"), ("@@check(id > 0)", "@@check")] {
        let source = format!(
            r#"{POSTGRES}
model Legacy {{
  id Int @id
  {attribute}
  @@external
}}
"#
        );
        let error = error_of(&source);
        assert!(
            error.contains(&format!(
                "Model 'Legacy' cannot declare {label}: it is @@external"
            )),
            "{label}: {error}"
        );
    }
}

#[test]
fn an_external_model_cannot_own_a_foreign_key() {
    let source = format!(
        r#"{POSTGRES}
model Team {{
  id      Int      @id
  members Member[]
}}

model Member {{
  id     Int  @id
  teamId Int
  team   Team @relation(fields: [teamId], references: [id])
  @@external
}}
"#
    );
    let error = error_of(&source);
    assert!(
        error.contains("Relation field 'team' in model 'Member' cannot declare 'fields' or 'references': the model is @@external"),
        "{error}"
    );
}

#[test]
fn external_cannot_combine_with_view_ignore_or_a_composite_type() {
    let view = format!(
        r#"{POSTGRES}
view Report {{
  id Int
  @@external
}}
"#
    );
    assert!(
        error_of(&view).contains("View 'Report' cannot declare @@external"),
        "{}",
        error_of(&view)
    );

    let ignored = format!(
        r#"{POSTGRES}
model Legacy {{
  id Int @id
  @@ignore
  @@external
}}
"#
    );
    assert!(
        error_of(&ignored).contains("Model 'Legacy' cannot be both @@external and @@ignore"),
        "{}",
        error_of(&ignored)
    );

    let composite = format!(
        r#"{POSTGRES}
type Address {{
  street String
  @@external
}}
"#
    );
    assert!(
        error_of(&composite).contains("@@external is not allowed on a composite type"),
        "{}",
        error_of(&composite)
    );
}

#[test]
fn an_implicit_many_to_many_with_an_external_model_is_rejected() {
    let source = format!(
        r#"{POSTGRES}
model Tag {{
  id    Int    @id
  users User[]
}}

model User {{
  id   Int   @id
  tags Tag[]
  @@external
}}
"#
    );
    let error = error_of(&source);
    assert!(
        error.contains("is a many-to-many with @@external model 'User'"),
        "{error}"
    );
}

#[test]
fn formatter_completion_and_hover_know_external() {
    let outcome = validate_schema_source(SUPABASE).unwrap();
    let formatted = format_schema(&outcome.ast, SUPABASE);
    assert!(formatted.contains("  @@external\n"), "{formatted}");
    let again = validate_schema_source(&formatted).unwrap();
    assert_eq!(format_schema(&again.ast, &formatted), formatted);

    let src = "model User {\n  id Int @id\n  @@\n}";
    let offset = src.find("@@").unwrap() + 2;
    let labels: Vec<String> = completion(src, offset)
        .into_iter()
        .map(|item| item.label)
        .collect();
    assert!(labels.iter().any(|label| label == "external"), "{labels:?}");

    let offset = SUPABASE.find("@@external").unwrap() + 4;
    let info = hover(SUPABASE, offset).expect("hover on @@external");
    assert!(info.content.contains("**@@external**"), "{}", info.content);
}
