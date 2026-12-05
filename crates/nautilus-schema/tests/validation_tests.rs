mod common;

use common::parse_schema as parse;
use nautilus_schema::{SchemaError, validate_schema};

#[test]
fn enum_variant_labels_and_names_must_be_unique() {
    for (source, expected) in [
        (
            r#"enum Status { IDLE @map("BUSY") BUSY }"#,
            "Duplicate database label",
        ),
        (
            r#"enum Status { IDLE @map("idle") BUSY @map("idle") }"#,
            "Duplicate database label",
        ),
        (
            r#"enum Status { IDLE IDLE @map("idle") }"#,
            "Duplicate variant",
        ),
        (
            r#"enum Status { IDLE @map("idle") @map("again") }"#,
            "Only one @map",
        ),
        (
            r#"enum Status { IDLE @default(IDLE) }"#,
            "only support @map",
        ),
    ] {
        let error = nautilus_schema::validate_schema_source(source).unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
    }
}

#[test]
fn formatting_preserves_escaped_enum_labels() {
    let source = r#"enum Status {
  IDLE @map("a \"quote\" \\ path\n") // kept
}"#;
    let ast = parse(source).unwrap();
    let formatted = nautilus_schema::format_schema(&ast, source);
    assert!(
        formatted.contains(r#"IDLE @map("a \"quote\" \\ path\n")  // kept"#),
        "{formatted}"
    );
    let reparsed = parse(&formatted).unwrap();
    assert_eq!(
        reparsed.enums().next().unwrap().variants[0].mapped_name,
        ast.enums().next().unwrap().variants[0].mapped_name,
    );
}

#[test]
fn test_duplicate_model_names() {
    let source = r#"
model User {
  id Int @id
}

model User {
  id Int @id
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::DuplicateDeclaration(msg, second, first) => {
            assert!(msg.contains("Duplicate model name 'User'"));
            assert_eq!(first.slice(source), "User");
            assert!(first.start < second.start);
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn table_and_column_names_may_contain_a_double_underscore() {
    for source in [
        "model Account {\n  id Int @id\n  @@map(\"app__accounts\")\n}\n",
        "model app__Account {\n  id Int @id\n}\n",
        "view Report {\n  id Int @id\n  @@map(\"daily__report\")\n}\n",
        "model Account {\n  id Int @id\n  city String @map(\"home__city\")\n}\n",
    ] {
        validate_schema(parse(source).unwrap()).expect(source);
    }
}

#[test]
fn test_duplicate_enum_names() {
    let source = r#"
enum Role {
  USER
  ADMIN
}

enum Role {
  STAFF
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::DuplicateDeclaration(msg, second, first) => {
            assert!(msg.contains("Duplicate enum name 'Role'"));
            assert_eq!(first.slice(source), "Role");
            assert!(first.start < second.start);
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn a_field_cannot_be_named_count() {
    for field in ["_count Int", "_count Post[]"] {
        let source = format!(
            r#"
model User {{
  id Int @id
  {field}
}}

model Post {{
  id       Int  @id
  authorId Int
  author   User @relation(fields: [authorId], references: [id])
}}
"#
        );
        let ast = parse(&source).unwrap();
        match validate_schema(ast).unwrap_err() {
            SchemaError::Validation(msg, _) => {
                assert!(
                    msg.contains("Field name '_count' in model 'User' is reserved"),
                    "{msg}"
                );
            }
            other => panic!("Expected validation error, got {other:?}"),
        }
    }
}

#[test]
fn test_duplicate_field_names() {
    let source = r#"
model User {
  id Int @id
  email String
  email String
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("Duplicate field name 'email'"));
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_unknown_type() {
    let source = r#"
model Post {
  id Int @id
  author UnknownType
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("Unknown type 'UnknownType'"));
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_invalid_decimal_precision_zero() {
    let source = r#"
model Product {
  id Int @id
  price Decimal(0, 2)
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("precision must be greater than 0"));
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_invalid_decimal_scale_exceeds_precision() {
    let source = r#"
model Product {
  id Int @id
  price Decimal(5, 10)
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("scale") && msg.contains("precision"));
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_composite_pk_nonexistent_field() {
    let source = r#"
model User {
  id Int
  @@id([id, nonexistent])
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("@@id references non-existent field 'nonexistent'"));
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_composite_type_map_attribute_ok() {
    let source = r#"
type Address {
  street String
  zip    String @map("zip_code")
  @@map("address_t")
}

model User {
  id      Int     @id
  address Address @store(json)
}
"#;
    let ast = parse(source).unwrap();
    let ir = validate_schema(ast).expect("schema with @@map/@map on composite should validate");
    let address = ir.composite_types.get("Address").unwrap();
    assert_eq!(address.db_name, "address_t");
    let zip = address
        .fields
        .iter()
        .find(|f| f.logical_name == "zip")
        .unwrap();
    assert_eq!(zip.db_name, "zip_code");
}

#[test]
fn test_composite_type_rejects_id_attribute() {
    let source = r#"
type Address {
  street String
  @@id([street])
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("@@id is not allowed on a composite type"));
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_composite_type_rejects_duplicate_map() {
    let source = r#"
type Address {
  street String
  @@map("a")
  @@map("b")
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("Duplicate @@map on type 'Address'"));
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_composite_pk_array_field() {
    let source = r#"
model User {
  id Int
  tags String[]
  @@id([id, tags])
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("cannot be an array"));
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn primary_keys_must_be_unambiguous_and_required() {
    for (fields, expected) in [
        ("a Int @id b Int @id", "only one primary key"),
        ("a Int @id b Int @@id([a, b])", "only one primary key"),
        ("a Int @@id([a]) @@id([a])", "only one primary key"),
        ("a Int? @id", "cannot be optional"),
        ("a Int? b Int @@id([a, b])", "cannot be optional"),
        ("a Int @@id([a, a])", "more than once"),
    ] {
        let error = nautilus_schema::validate_schema_source(&format!("model Item {{ {fields} }}"))
            .unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
    }
}

#[test]
fn sqlite_auto_increment_must_be_the_entire_primary_key() {
    let datasource = r#"datasource db { provider = "sqlite" url = "file:test.db" }"#;
    for fields in [
        "id Int @id next Int @unique @default(autoincrement())",
        "a BigInt @default(autoincrement()) b Int @@id([a, b])",
    ] {
        let error = nautilus_schema::validate_schema_source(&format!(
            "{datasource} model Item {{ {fields} }}"
        ))
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("requires a single-column primary key"),
            "{error}"
        );
    }
    for fields in [
        "id Int @id @default(autoincrement())",
        "id BigInt @default(autoincrement()) @@id([id])",
    ] {
        nautilus_schema::validate_schema_source(&format!("{datasource} model Item {{ {fields} }}"))
            .unwrap();
    }
}

#[test]
fn integer_defaults_must_fit_the_declared_type() {
    for (kind, literal) in [
        ("Int", "1.5"),
        ("Int", "2147483648"),
        ("BigInt", "9223372036854775808"),
        ("SmallInt", "-32769"),
        ("Int[]", "[1, 2.5]"),
    ] {
        let source = format!("model Item {{ id Int @id n {kind} @default({literal}) }}");
        let error = nautilus_schema::validate_schema_source(&source).unwrap_err();
        assert!(error.to_string().contains("Type mismatch"), "{error}");
    }
    nautilus_schema::validate_schema_source(
        "model Item { id Int @id a Int @default(-2147483648) b BigInt @default(9223372036854775807) }",
    ).unwrap();
}

#[test]
fn only_mysql_rejects_set_default_referential_actions() {
    for provider in ["mysql", "sqlite", "postgresql"] {
        for action in ["onDelete", "onUpdate"] {
            let source = format!(
                r#"
                datasource db {{ provider = "{provider}" url = env("DATABASE_URL") }}
                model Parent {{ id Int @id children Child[] }}
                model Child {{
                    id Int @id
                    parentId Int @default(0)
                    parent Parent @relation(fields: [parentId], references: [id], {action}: SetDefault)
                }}
            "#
            );
            let result = nautilus_schema::validate_schema_source(&source);
            if provider == "mysql" {
                assert!(result.unwrap_err().to_string().contains("MySQL InnoDB"));
            } else {
                result.unwrap();
            }
        }
    }
}

#[test]
fn composite_storage_errors_name_an_attribute_the_parser_accepts() {
    let schema = |provider: &str, field: &str| {
        format!(
            r#"
            datasource db {{ provider = "{provider}" url = env("DATABASE_URL") }}
            type Address {{ city String }}
            model User {{ id Int @id {field} }}
        "#
        )
    };
    for kind in ["Address", "Address[]"] {
        for (provider, before, after) in [
            ("sqlite", "", "@store(json)"),
            ("mysql", "", "@store(json)"),
            ("mysql", "@store(native)", "@store(json)"),
            ("postgresql", "@store(json)", ""),
        ] {
            let error = nautilus_schema::validate_schema_source(&schema(
                provider,
                &format!("home {kind} {before}"),
            ))
            .unwrap_err()
            .to_string();
            let start = error.find("@store(").unwrap_or_else(|| panic!("{error}"));
            let named = &error[start..=start + error[start..].find(')').unwrap()];
            assert_eq!(named, "@store(json)", "{error}");
            parse(&schema(provider, &format!("home {kind} {named}"))).unwrap();
            nautilus_schema::validate_schema_source(&schema(
                provider,
                &format!("home {kind} {after}"),
            ))
            .unwrap();
        }
    }
}

#[test]
fn test_relation_field_count_mismatch() {
    let source = r#"
model User {
  id Int @id
}

model Post {
  id Int @id
  userId Int
  extraId Int
  user User @relation(fields: [userId, extraId], references: [id])
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("has 2 fields but 1 references"));
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_relation_unknown_target_model() {
    let source = r#"
model Post {
  id Int @id
  author UnknownModel @relation(fields: [authorId], references: [id])
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("Unknown type 'UnknownModel'") || msg.contains("unknown model"));
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_relation_nonexistent_fk_field() {
    let source = r#"
model User {
  id Int @id
}

model Post {
  id Int @id
  user User @relation(fields: [nonexistent], references: [id])
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("references non-existent field 'nonexistent'"));
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_relation_nonexistent_reference_field() {
    let source = r#"
model User {
  id Int @id
}

model Post {
  id Int @id
  userId Int
  user User @relation(fields: [userId], references: [nonexistent])
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("references non-existent field 'nonexistent'"));
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_relation_references_non_unique_field() {
    let source = r#"
model User {
  id Int @id
  email String
}

model Post {
  id Int @id
  userEmail String
  user User @relation(fields: [userEmail], references: [email])
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("not a primary key or unique field"));
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_relation_references_unique_field_ok() {
    let source = r#"
model User {
  id Int @id
  email String @unique

  posts Post[]
}

model Post {
  id Int @id
  userEmail String
  user User @relation(fields: [userEmail], references: [email])
}
"#;
    let ast = parse(source).unwrap();
    let ir = validate_schema(ast).unwrap();
    assert_eq!(ir.models.len(), 2);
}

#[test]
fn test_relation_references_composite_primary_key_ok() {
    let source = r#"
model User {
  firstName String
  lastName  String

  posts Post[]

  @@id([firstName, lastName])
}

model Post {
  id             Int    @id
  userFirstName  String
  userLastName   String
  user User @relation(fields: [userFirstName, userLastName], references: [firstName, lastName])
}
"#;
    let ast = parse(source).unwrap();
    let ir = validate_schema(ast).unwrap();
    assert_eq!(ir.models.len(), 2);
}

#[test]
fn test_relation_references_composite_unique_ok() {
    let source = r#"
model User {
  id       Int    @id
  email    String
  username String

  posts Post[]

  @@unique([email, username])
}

model Post {
  id           Int    @id
  userEmail    String
  userUsername String
  user User @relation(fields: [userEmail, userUsername], references: [email, username])
}
"#;
    let ast = parse(source).unwrap();
    let ir = validate_schema(ast).unwrap();
    assert_eq!(ir.models.len(), 2);
}

#[test]
fn test_relation_references_non_unique_composite_fields() {
    let source = r#"
model User {
  id       Int    @id
  email    String
  username String

  posts Post[]
}

model Post {
  id           Int    @id
  userEmail    String
  userUsername String
  user User @relation(fields: [userEmail, userUsername], references: [email, username])
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("composite primary key or unique constraint"));
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_multiple_relations_without_name() {
    let source = r#"
model User {
  id Int @id
}

model Post {
  id Int @id
  authorId Int
  reviewerId Int
  author User @relation(fields: [authorId], references: [id])
  reviewer User @relation(fields: [reviewerId], references: [id])
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("multiple relations") && msg.contains("unique 'name' parameters"));
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_multiple_relations_with_name_ok() {
    let source = r#"
model User {
  id Int @id

  authoredPosts Post[] @relation(name: "AuthoredPosts")
  reviewedPosts Post[] @relation(name: "ReviewedPosts")
}

model Post {
  id Int @id
  authorId Int
  reviewerId Int
  author User @relation(name: "AuthoredPosts", fields: [authorId], references: [id])
  reviewer User @relation(name: "ReviewedPosts", fields: [reviewerId], references: [id])
}
"#;
    let ast = parse(source).unwrap();
    let ir = validate_schema(ast).unwrap();
    assert_eq!(ir.models.len(), 2);
}

#[test]
fn test_named_relations_cannot_share_one_opposite_field() {
    let source = r#"
model User {
  id Int @id

  authoredPosts Post[] @relation(name: "AuthoredPosts")
}

model Post {
  id Int @id
  authorId Int
  reviewerId Int
  author User @relation(name: "AuthoredPosts", fields: [authorId], references: [id])
  reviewer User @relation(name: "ReviewedPosts", fields: [reviewerId], references: [id])
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(
                msg.contains("expects an opposite relation field")
                    || msg.contains("missing an opposite relation field"),
                "unexpected message: {}",
                msg
            );
            assert!(msg.contains("ReviewedPosts"), "unexpected message: {}", msg);
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_default_enum_variant_not_found() {
    let source = r#"
enum Role {
  USER
  ADMIN
}

model User {
  id Int @id
  role Role @default(INVALID)
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("variant 'INVALID'"));
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_default_enum_variant_ok() {
    let source = r#"
enum Role {
  USER
  ADMIN
}

model User {
  id Int @id
  role Role @default(USER)
}
"#;
    let ast = parse(source).unwrap();
    let ir = validate_schema(ast).unwrap();
    assert_eq!(ir.enums.len(), 1);
}

#[test]
fn test_default_type_mismatch_string() {
    let source = r#"
model User {
  id Int @id
  name String @default(123)
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("Type mismatch"));
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_default_autoincrement_on_string() {
    let source = r#"
model User {
  id String @id @default(autoincrement())
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("autoincrement()") && msg.contains("Int or BigInt"));
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_default_uuid_on_int() {
    let source = r#"
model User {
  id Int @id @default(uuid())
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("uuid()") && msg.contains("Uuid"));
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_default_uuidv7_on_uuid_postgres() {
    let source = r#"
datasource db {
  provider = "postgresql"
  url      = "postgres://localhost/test"
}

model User {
  id Uuid @id @default(uuidv7())
}
"#;
    let ast = parse(source).unwrap();
    let ir = validate_schema(ast).unwrap();
    let field = ir.models["User"].find_field("id").unwrap();

    match field.default_value.as_ref().unwrap() {
        nautilus_schema::ir::DefaultValue::Function(call) => {
            assert_eq!(call.name, "uuidv7");
        }
        other => panic!("expected uuidv7() default, got {other:?}"),
    }
}

#[test]
fn test_default_uuidv7_rejected_for_mysql() {
    let source = r#"
datasource db {
  provider = "mysql"
  url      = "mysql://localhost/test"
}

model User {
  id Uuid @id @default(uuidv7())
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(
                msg.contains("uuidv7()") && msg.contains("provider 'mysql'"),
                "got: {}",
                msg
            );
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_default_uuidv7_on_int() {
    let source = r#"
model User {
  id Int @id @default(uuidv7())
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("uuidv7()") && msg.contains("Uuid"));
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn default_arguments_are_checked() {
    for (ty, default, expected) in [
        (
            "Int",
            "autoincrement(1)",
            "autoincrement() takes no arguments",
        ),
        ("DateTime", "now(6)", "now() takes no arguments"),
        ("Uuid", "uuidv7(7)", "uuidv7() takes no arguments"),
        ("Uuid", "uuid(8)", "4 or 7"),
        ("Uuid", "uuid(4, 7)", "4 or 7"),
        ("Uuid", "uuid(\"7\")", "4 or 7"),
    ] {
        let source = format!("model Entry {{ id Int @id value {ty} @default({default}) }}");
        let error = validation_error(&source);
        assert!(error.contains(expected), "{default}: {error}");
    }
}

#[test]
fn an_explicit_uuid_version_is_checked_for_the_provider() {
    for (provider, url, supports_v7) in [
        ("postgresql", "postgres://localhost/db", true),
        ("mysql", "mysql://localhost/db", false),
        ("sqlite", "sqlite::memory:", false),
    ] {
        let source = format!(
            r#"
datasource db {{ provider = "{provider}" url = "{url}" }}
model Entry {{ id Uuid @id @default(uuid(4)) }}
"#
        );
        validate_schema(parse(&source).unwrap()).unwrap();
        let v7 = source.replace("uuid(4)", "uuid(7)");
        if supports_v7 {
            validate_schema(parse(&v7).unwrap()).unwrap();
        } else {
            let error = validation_error(&v7);
            assert!(error.contains("defaults are not supported"), "{error}");
        }
    }
}

fn validation_error(source: &str) -> String {
    match validate_schema(parse(source).unwrap()) {
        Err(SchemaError::Validation(msg, _)) => msg,
        other => panic!("expected a validation error for {source}, got {other:?}"),
    }
}

#[test]
fn generated_id_defaults_resolve_to_their_generator() {
    use nautilus_schema::ir::IdGenerator;

    let source = r#"
model Token {
  a String      @id @default(cuid())
  b String      @default(cuid(2))
  c String      @default(nanoid())
  d VarChar(10) @default(nanoid(10))
  e Char(26)    @default(ulid())
  f String?     @default(ulid())
}
"#;
    let ir = validate_schema(parse(source).unwrap()).unwrap();
    let model = &ir.models["Token"];
    let generator = |name: &str| match model.find_field(name).unwrap().default_value.as_ref() {
        Some(nautilus_schema::ir::DefaultValue::Function(call)) => {
            assert!(call.is_generated_default());
            assert!(!call.is_database_generated_default());
            call.id_generator()
        }
        other => panic!("expected a function default, got {other:?}"),
    };
    assert_eq!(generator("a"), Some(IdGenerator::Cuid));
    assert_eq!(generator("b"), Some(IdGenerator::Cuid2));
    assert_eq!(
        generator("c"),
        Some(IdGenerator::Nanoid {
            length: IdGenerator::DEFAULT_NANOID_LENGTH
        })
    );
    assert_eq!(generator("d"), Some(IdGenerator::Nanoid { length: 10 }));
    assert_eq!(generator("e"), Some(IdGenerator::Ulid));
    assert_eq!(generator("f"), Some(IdGenerator::Ulid));
}

#[test]
fn generated_id_defaults_reject_other_types_and_arguments() {
    for (field, expected) in [
        (
            "Int @default(cuid())",
            "cuid() can only be used with String, Char or VarChar",
        ),
        (
            "Uuid @default(ulid())",
            "ulid() can only be used with String, Char or VarChar",
        ),
        (
            "Citext @default(nanoid())",
            "nanoid() can only be used with String",
        ),
        ("String @default(cuid(1))", "cuid() takes no argument, or 2"),
        (
            "String @default(cuid(\"2\"))",
            "cuid() takes no argument, or 2",
        ),
        (
            "String @default(nanoid(1))",
            "nanoid() takes no argument, or a length between 2 and 255",
        ),
        ("String @default(nanoid(256))", "between 2 and 255"),
        ("String @default(nanoid(10.5))", "between 2 and 255"),
        ("String @default(nanoid(10, 2))", "between 2 and 255"),
        ("String @default(ulid(26))", "ulid() takes no arguments"),
        (
            "VarChar(24) @default(cuid())",
            "is VarChar(24) but its default generates 25 characters",
        ),
        (
            "Char(20) @default(nanoid())",
            "is Char(20) but its default generates 21 characters",
        ),
    ] {
        let source = format!("model Token {{\n  id Int @id\n  value {field}\n}}\n");
        let msg = validation_error(&source);
        assert!(msg.contains(expected), "{field}: {msg}");
        assert!(
            msg.contains("'value'") && msg.contains("'Token'"),
            "{field}: {msg}"
        );
    }
    let array =
        validation_error("model Token {\n  id Int @id\n  value String[] @default(cuid())\n}\n");
    assert!(array.contains("must be an array literal"), "{array}");
}

#[test]
fn dbgenerated_defaults_carry_their_sql_on_any_scalar_or_list() {
    let source = r#"
enum Role {
  USER
  ADMIN
}

model Item {
  id    Uuid     @id @default(dbgenerated("gen_random_uuid()"))
  seq   Int      @default(dbgenerated("nextval('item_seq'::regclass)"))
  tags  String[] @default(dbgenerated("ARRAY['a']::text[]"))
  role  Role     @default(dbgenerated("'USER'"))
  stamp String   @default(dbgenerated())
}
"#;
    let ir = validate_schema(parse(source).unwrap()).unwrap();
    let model = &ir.models["Item"];
    let call = |name: &str| match model.find_field(name).unwrap().default_value.clone() {
        Some(nautilus_schema::ir::DefaultValue::Function(call)) => call,
        other => panic!("expected a function default, got {other:?}"),
    };
    assert_eq!(call("id").db_generated_sql(), Some("gen_random_uuid()"));
    assert_eq!(
        call("seq").db_generated_sql(),
        Some("nextval('item_seq'::regclass)")
    );
    assert_eq!(call("tags").db_generated_sql(), Some("ARRAY['a']::text[]"));
    assert_eq!(call("role").db_generated_sql(), Some("'USER'"));
    assert_eq!(call("stamp").db_generated_sql(), None);
    for name in ["id", "seq", "tags", "role", "stamp"] {
        assert!(call(name).is_database_generated_default(), "{name}");
        assert_eq!(call(name).id_generator(), None, "{name}");
    }
}

#[test]
fn dbgenerated_defaults_take_one_non_empty_string() {
    for args in ["\"\"", "\"  \"", "1", "\"a\", \"b\"", "now()"] {
        let source = format!(
            "model Item {{\n  id Int @id\n  value String @default(dbgenerated({args}))\n}}\n"
        );
        let msg = validation_error(&source);
        assert!(
            msg.contains("dbgenerated() takes the SQL expression"),
            "{args}: {msg}"
        );
    }
    let relation = validation_error(
        "model User {\n  id Int @id\n  posts Post[] @default(dbgenerated(\"x\"))\n}\n\nmodel Post {\n  id Int @id\n  authorId Int\n  author User @relation(fields: [authorId], references: [id])\n}\n",
    );
    assert!(relation.contains("cannot use @default"), "{relation}");
}

#[test]
fn an_ignored_required_field_cannot_rely_on_a_generated_id() {
    let msg = validation_error(
        "model Token {\n  id Int @id\n  value String @default(cuid()) @ignore\n}\n",
    );
    assert!(
        msg.contains("is @ignore'd but required") && msg.contains("@default(cuid())"),
        "{msg}"
    );
    for field in [
        "value String? @default(cuid()) @ignore",
        "value String @default(dbgenerated(\"'x'\")) @ignore",
    ] {
        let source = format!("model Token {{\n  id Int @id\n  {field}\n}}\n");
        validate_schema(parse(&source).unwrap()).expect(field);
    }
}

#[test]
fn test_default_now_on_int() {
    let source = r#"
model User {
  id Int @id @default(now())
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("now()") && msg.contains("DateTime"));
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_physical_table_name_collision() {
    let source = r#"
model User {
  id Int @id
  @@map("people")
}

model Person {
  id Int @id
  @@map("people")
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::DuplicateDeclaration(msg, _, _) => {
            assert!(msg.contains("Physical table name 'people'"));
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn sqlite_physical_table_names_are_ascii_case_insensitive() {
    let source = r#"
datasource db {
  provider = "sqlite"
  url      = "sqlite:example.db"
}

model Current { id Int @id @@map("Inventory") }
model Archived { id Int @id @@map("inventory") }
"#;
    let error = nautilus_schema::validate_schema_source(source).unwrap_err();
    assert!(error.to_string().contains("Physical table name"));
    assert!(
        nautilus_schema::validate_schema_source(&source.replace("\"inventory\"", "\"archive\""))
            .is_ok()
    );
}

#[test]
fn postgres_rejects_physical_names_that_would_be_truncated() {
    let datasource =
        "datasource db { provider = \"postgresql\" url = \"postgres://localhost/test\" }";
    let long = "a".repeat(64);
    let multibyte = "é".repeat(32);
    for (kind, schema) in [
        (
            "table",
            format!("model Item {{ id Int @id @@map(\"{long}\") }}"),
        ),
        (
            "column",
            format!("model Item {{ id Int @id @map(\"{multibyte}\") }}"),
        ),
        ("enum", format!("enum {long} {{ One Two }}")),
        (
            "composite type",
            format!("type Item {{ id Int @@map(\"{long}\") }}"),
        ),
        (
            "composite field",
            format!("type Item {{ id Int @map(\"{multibyte}\") }}"),
        ),
    ] {
        let source = format!("{datasource}\n{schema}");
        let error = nautilus_schema::validate_schema_source(&source).unwrap_err();
        assert!(
            error
                .to_string()
                .contains(&format!("PostgreSQL {kind} name")),
            "{error}"
        );
        assert!(error.to_string().contains("63-byte"), "{error}");

        let boundary = source
            .replace(&long, &"a".repeat(63))
            .replace(&multibyte, &format!("{}a", "é".repeat(31)));
        nautilus_schema::validate_schema_source(&boundary).unwrap();
    }

    let sqlite = format!(
        "datasource db {{ provider = \"sqlite\" url = \"sqlite:example.db\" }}\nmodel Item {{ id Int @id @@map(\"{long}\") }}"
    );
    nautilus_schema::validate_schema_source(&sqlite).unwrap();
}

#[test]
fn test_physical_column_name_collision() {
    let source = r#"
model User {
  id Int @id
  userName String @map("name")
  fullName String @map("name")
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::DuplicateDeclaration(msg, _, _) => {
            assert!(msg.contains("Physical column name 'name'"));
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_datasource_missing_provider() {
    let source = r#"
datasource db {
  url = "postgres://localhost/test"
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("missing required 'provider'"), "got: {}", msg);
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_datasource_missing_url() {
    let source = r#"
datasource db {
  provider = "postgresql"
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("missing required 'url'"), "got: {}", msg);
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_datasource_unknown_field() {
    let source = r#"
datasource db {
  provider = "postgresql"
  url      = "postgres://localhost/test"
  foo      = "bar"
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("Unknown field 'foo'"), "got: {}", msg);
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_datasource_accepts_direct_url() {
    let source = r#"
datasource db {
  provider   = "postgresql"
  url        = "postgres://localhost/test"
  direct_url = env("DIRECT_DATABASE_URL")
}

model User {
  id Int @id
}
"#;
    let ast = parse(source).unwrap();
    let ir = validate_schema(ast).expect("direct_url should validate");
    assert_eq!(
        ir.datasource
            .as_ref()
            .and_then(|ds| ds.direct_url.as_deref()),
        Some("env(DIRECT_DATABASE_URL)")
    );
}

#[test]
fn test_generator_missing_provider() {
    let source = r#"
generator client {
  output = "../generated"
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("missing required 'provider'"), "got: {}", msg);
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_generator_unknown_field() {
    let source = r#"
generator client {
  provider = "nautilus-client-rs"
  output   = "../generated"
  foo      = "bar"
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("Unknown field 'foo'"), "got: {}", msg);
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_generator_output_must_be_string_literal() {
    let source = r#"
generator client {
  provider = "nautilus-client-rs"
  output   = 123
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(
                msg.contains("Generator 'output' must be a string literal"),
                "got: {}",
                msg
            );
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_generator_interface_must_be_string_literal() {
    let source = r#"
generator client {
  provider  = "nautilus-client-rs"
  interface = 123
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(
                msg.contains("Generator 'interface' must be a string literal"),
                "got: {}",
                msg
            );
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_generator_recursive_type_depth_python_only_error_on_rust() {
    let source = r#"
generator client {
  provider             = "nautilus-client-rs"
  recursive_type_depth = 3
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(
                msg.contains("recursive_type_depth") && msg.contains("nautilus-client-py"),
                "got: {}",
                msg
            );
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_generator_recursive_type_depth_python_only_error_on_js() {
    let source = r#"
generator client {
  provider             = "nautilus-client-js"
  recursive_type_depth = 3
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(
                msg.contains("recursive_type_depth") && msg.contains("nautilus-client-py"),
                "got: {}",
                msg
            );
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_generator_recursive_type_depth_valid_for_python() {
    let source = r#"
generator client {
  provider             = "nautilus-client-py"
  output               = "../generated"
  recursive_type_depth = 3
}
"#;
    let ast = parse(source).unwrap();
    let ir = validate_schema(ast).unwrap();
    let generator = ir.generator.as_ref().unwrap();
    assert_eq!(generator.recursive_type_depth, 3);
}

#[test]
fn test_generator_java_fields_validate_for_java_provider() {
    let source = r#"
generator client {
  provider    = "nautilus-client-java"
  output      = "./generated-java"
  package     = "com.acme.db"
  group_id    = "com.acme"
  artifact_id = "db-client"
  mode        = "jar"
}
"#;
    let ast = parse(source).unwrap();
    let ir = validate_schema(ast).unwrap();
    let generator = ir.generator.as_ref().unwrap();
    assert_eq!(generator.provider, "nautilus-client-java");
    assert_eq!(generator.output.as_deref(), Some("./generated-java"));
    assert_eq!(generator.java_package.as_deref(), Some("com.acme.db"));
    assert_eq!(generator.java_group_id.as_deref(), Some("com.acme"));
    assert_eq!(generator.java_artifact_id.as_deref(), Some("db-client"));
    assert_eq!(
        generator.java_mode,
        Some(nautilus_schema::ir::JavaGenerationMode::Jar)
    );
}

#[test]
fn test_generator_java_fields_rejected_for_non_java_provider() {
    let source = r#"
generator client {
  provider = "nautilus-client-py"
  output   = "./generated"
  package  = "com.acme.db"
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(
                msg.contains("package") && msg.contains("nautilus-client-java"),
                "got: {}",
                msg
            );
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_generator_java_requires_output() {
    let source = r#"
generator client {
  provider    = "nautilus-client-java"
  package     = "com.acme.db"
  group_id    = "com.acme"
  artifact_id = "db-client"
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(
                msg.contains("output") && msg.contains("nautilus-client-java"),
                "got: {}",
                msg
            );
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_generator_java_mode_defaults_to_maven() {
    let source = r#"
generator client {
  provider    = "nautilus-client-java"
  output      = "./generated-java"
  package     = "com.acme.db"
  group_id    = "com.acme"
  artifact_id = "db-client"
}
"#;
    let ast = parse(source).unwrap();
    let ir = validate_schema(ast).unwrap();
    let generator = ir.generator.as_ref().unwrap();
    assert_eq!(
        generator.java_mode,
        Some(nautilus_schema::ir::JavaGenerationMode::Maven)
    );
}

#[test]
fn test_generator_java_mode_rejected_for_non_java_provider() {
    let source = r#"
generator client {
  provider = "nautilus-client-js"
  output   = "./generated"
  mode     = "jar"
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("mode") && msg.contains("nautilus-client-java"));
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_generator_java_mode_rejects_invalid_value() {
    let source = r#"
generator client {
  provider    = "nautilus-client-java"
  output      = "./generated-java"
  package     = "com.acme.db"
  group_id    = "com.acme"
  artifact_id = "db-client"
  mode        = "uber"
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("mode") && msg.contains("\"maven\", \"jar\""));
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_missing_back_relation_error() {
    let source = r#"
model User {
  id Int @id
}

model Post {
  id       Int  @id
  authorId Int
  author   User @relation(fields: [authorId], references: [id])
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(
                msg.contains("missing an opposite relation field") && msg.contains("Post[]"),
                "unexpected message: {}",
                msg
            );
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_back_relation_present_ok() {
    let source = r#"
model User {
  id    Int    @id

  posts Post[]
}

model Post {
  id       Int  @id
  authorId Int
  author   User @relation(fields: [authorId], references: [id])
}
"#;
    let ast = parse(source).unwrap();
    let ir = validate_schema(ast).unwrap();
    assert_eq!(ir.models.len(), 2);
}

#[test]
fn test_datasource_extensions_populated_in_ir() {
    let source = r#"
datasource db {
  provider   = "postgresql"
  url        = "postgres://localhost/test"
  extensions = [pg_trgm, pgcrypto, "uuid-ossp"]
}

model User { id Int @id }
"#;
    let ast = parse(source).unwrap();
    let ir = validate_schema(ast).expect("extensions should validate");
    let ds = ir.datasource.expect("datasource IR");
    // Extensions are normalized to lower-case and sorted alphabetically;
    // '_' (0x5F) sorts before 'c' (0x63), so "pg_trgm" < "pgcrypto".
    let names: Vec<&str> = ds.extensions.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, vec!["pg_trgm", "pgcrypto", "uuid-ossp"]);
    assert!(ds.extensions.iter().all(|e| e.schema.is_none()));
    assert!(!ds.preserve_extensions);
}

#[test]
fn test_datasource_structured_extension_with_schema_is_captured_in_ir() {
    let source = r#"
datasource db {
  provider   = "postgresql"
  url        = "postgres://localhost/test"
  extensions = [pg_trgm, extension(name = "uuid-ossp", schema = "ext")]
}

model User { id Int @id }
"#;
    let ast = parse(source).unwrap();
    let ir = validate_schema(ast).expect("structured extension entry should validate");
    let ds = ir.datasource.expect("datasource IR");
    let rendered: Vec<(String, Option<String>)> = ds
        .extensions
        .iter()
        .map(|e| (e.name.clone(), e.schema.clone()))
        .collect();
    assert_eq!(
        rendered,
        vec![
            ("pg_trgm".to_string(), None),
            ("uuid-ossp".to_string(), Some("ext".to_string())),
        ]
    );
}

#[test]
fn test_datasource_structured_extension_rejects_unknown_argument() {
    let source = r#"
datasource db {
  provider   = "postgresql"
  url        = "postgres://localhost/test"
  extensions = [extension(name = "vector", cascade = true)]
}

model User { id Int @id }
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        nautilus_schema::SchemaError::Validation(msg, _) => {
            assert!(msg.contains("cascade"), "unexpected message: {msg}");
        }
        other => panic!("expected validation error, got {other:?}"),
    }
}

#[test]
fn test_datasource_preserve_extensions_populated_in_ir() {
    let source = r#"
datasource db {
  provider            = "postgresql"
  url                 = "postgres://localhost/test"
  extensions          = [pg_trgm]
  preserve_extensions = true
}

model User { id Int @id }
"#;
    let ast = parse(source).unwrap();
    let ir = validate_schema(ast).expect("preserve_extensions should validate");
    let ds = ir.datasource.expect("datasource IR");
    let names: Vec<&str> = ds.extensions.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, vec!["pg_trgm"]);
    assert!(ds.preserve_extensions);
}

#[test]
fn test_datasource_extensions_rejected_for_mysql() {
    let source = r#"
datasource db {
  provider   = "mysql"
  url        = "mysql://localhost/test"
  extensions = [pg_trgm]
}

model User { id Int @id }
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(
                msg.contains("'extensions' is only supported for the 'postgresql'"),
                "got: {}",
                msg
            );
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_datasource_preserve_extensions_rejected_for_mysql() {
    let source = r#"
datasource db {
  provider            = "mysql"
  url                 = "mysql://localhost/test"
  preserve_extensions = true
}

model User { id Int @id }
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(
                msg.contains("'preserve_extensions' is only supported for the 'postgresql'"),
                "got: {}",
                msg
            );
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_datasource_extensions_duplicate_is_error() {
    let source = r#"
datasource db {
  provider   = "postgresql"
  url        = "postgres://localhost/test"
  extensions = [pg_trgm, "pg_trgm"]
}

model User { id Int @id }
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(
                msg.contains("Duplicate extension 'pg_trgm'"),
                "got: {}",
                msg
            );
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_datasource_extensions_unknown_name_emits_warning() {
    use nautilus_schema::Severity;
    use nautilus_schema::analysis::analyze;

    let source = r#"
datasource db {
  provider   = "postgresql"
  url        = "postgres://localhost/test"
  extensions = [custom_geo_ext]
}

model User { id Int @id }
"#;
    let result = analyze(source);
    assert!(
        result.ir.is_some(),
        "unknown extension should still validate"
    );
    assert!(
        result
            .diagnostics
            .iter()
            .any(|d| d.severity == Severity::Warning && d.message.contains("custom_geo_ext")),
        "expected warning for unknown extension, got: {:?}",
        result.diagnostics
    );
}

#[test]
fn test_datasource_postgis_extension_is_known() {
    use nautilus_schema::Severity;
    use nautilus_schema::analysis::analyze;

    let source = r#"
datasource db {
  provider   = "postgresql"
  url        = "postgres://localhost/test"
  extensions = [postgis]
}

model User { id Int @id }
"#;
    let result = analyze(source);
    assert!(result.ir.is_some(), "postgis extension should validate");
    assert!(
        !result
            .diagnostics
            .iter()
            .any(|d| d.severity == Severity::Warning && d.message.contains("postgis")),
        "postgis should be a known extension, got: {:?}",
        result.diagnostics
    );
}

#[test]
fn test_datasource_extensions_must_be_array() {
    let source = r#"
datasource db {
  provider   = "postgresql"
  url        = "postgres://localhost/test"
  extensions = "pg_trgm"
}

model User { id Int @id }
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("must be an array"), "got: {}", msg);
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_datasource_preserve_extensions_must_be_boolean() {
    let source = r#"
datasource db {
  provider            = "postgresql"
  url                 = "postgres://localhost/test"
  preserve_extensions = "true"
}

model User { id Int @id }
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("must be a boolean literal"), "got: {}", msg);
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_postgres_extension_backed_types_rejected_for_mysql() {
    let source = r#"
datasource db {
  provider = "mysql"
  url      = "mysql://localhost/test"
}

model User {
  id    Int    @id
  email Citext
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(
                msg.contains("Citext") && msg.contains("provider 'mysql'"),
                "got: {}",
                msg
            );
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_vector_rejected_for_mysql() {
    let source = r#"
datasource db {
  provider = "mysql"
  url      = "mysql://localhost/test"
}

model Embedding {
  id     Int @id
  vector Vector(3)
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(
                msg.contains("Vector(3)") && msg.contains("provider 'mysql'"),
                "got: {}",
                msg
            );
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_postgis_types_rejected_for_mysql() {
    let source = r#"
datasource db {
  provider = "mysql"
  url      = "mysql://localhost/test"
}

model Place {
  id   Int      @id
  geom Geometry
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(
                msg.contains("Geometry") && msg.contains("provider 'mysql'"),
                "got: {}",
                msg
            );
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_vector_dimension_must_be_positive() {
    let source = r#"
datasource db {
  provider = "postgresql"
  url      = "postgres://localhost/test"
}

model Embedding {
  id     Int @id
  vector Vector(0)
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("Vector dimension must be greater than 0"));
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_postgis_types_emit_missing_extension_warning() {
    use nautilus_schema::Severity;
    use nautilus_schema::analysis::analyze;

    let source = r#"
datasource db {
  provider = "postgresql"
  url      = "postgres://localhost/test"
}

model Place {
  id   Int        @id
  geom Geometry
  geog Geography?
}
"#;
    let result = analyze(source);
    assert!(result.ir.is_some(), "schema should still validate");
    assert!(
        result.diagnostics.iter().any(|d| {
            d.severity == Severity::Warning
                && d.message.contains("Geometry")
                && d.message.contains("extensions = [postgis]")
        }),
        "expected missing-postgis warning for Geometry, got: {:?}",
        result.diagnostics
    );
    assert!(
        result.diagnostics.iter().any(|d| {
            d.severity == Severity::Warning
                && d.message.contains("Geography")
                && d.message.contains("extensions = [postgis]")
        }),
        "expected missing-postgis warning for Geography, got: {:?}",
        result.diagnostics
    );
}

#[test]
fn test_postgres_extension_backed_types_emit_missing_extension_warning() {
    use nautilus_schema::Severity;
    use nautilus_schema::analysis::analyze;

    let source = r#"
datasource db {
  provider = "postgresql"
  url      = "postgres://localhost/test"
}

model User {
  id    Int    @id
  email Citext
}
"#;
    let result = analyze(source);
    assert!(result.ir.is_some(), "schema should still validate");
    assert!(
        result.diagnostics.iter().any(|d| {
            d.severity == Severity::Warning
                && d.message.contains("Citext")
                && d.message.contains("extensions = [citext]")
        }),
        "expected missing-extension warning, got: {:?}",
        result.diagnostics
    );
}

#[test]
fn test_vector_emits_missing_extension_warning() {
    use nautilus_schema::Severity;
    use nautilus_schema::analysis::analyze;

    let source = r#"
datasource db {
  provider = "postgresql"
  url      = "postgres://localhost/test"
}

model Embedding {
  id     Int @id
  vector Vector(1536)
}
"#;
    let result = analyze(source);
    assert!(result.ir.is_some(), "schema should still validate");
    assert!(
        result.diagnostics.iter().any(|d| {
            d.severity == Severity::Warning
                && d.message.contains("pgvector")
                && d.message.contains("extensions = [vector]")
        }),
        "expected missing-vector-extension warning, got: {:?}",
        result.diagnostics
    );
}

#[test]
fn test_pgvector_hnsw_index_validation_ok() {
    let source = r#"
datasource db {
  provider   = "postgresql"
  url        = "postgres://localhost/test"
  extensions = [vector]
}

model Embedding {
  id        Int @id
  embedding Vector(3)

  @@index([embedding], type: Hnsw, opclass: vector_cosine_ops, m: 16, ef_construction: 64)
}
"#;
    let ast = parse(source).unwrap();
    let ir = validate_schema(ast).unwrap();
    assert_eq!(ir.models["Embedding"].indexes.len(), 1);
}

#[test]
fn test_pgvector_index_rejects_non_vector_field() {
    let source = r#"
datasource db {
  provider = "postgresql"
  url      = "postgres://localhost/test"
}

model User {
  id    Int    @id
  email String

  @@index([email], type: Hnsw, opclass: vector_l2_ops, m: 16)
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("pgvector indexes require a Vector field"));
        }
        _ => panic!("Expected validation error"),
    }
}

/// Every text-backed native type accepts a string literal default. `db pull`
/// emits one for a `varchar` column with a default, so rejecting it made the
/// pulled schema fail to validate.
#[test]
fn test_string_default_is_accepted_by_text_backed_native_types() {
    let source = r#"
datasource db {
  provider = "postgresql"
  url      = "postgres://localhost/db"
  extensions = [citext, ltree]
}

model Doc {
  id    Int          @id
  kind  VarChar(255) @default("basic")
  code  Char(4)      @default("ABCD")
  slug  Citext       @default("home")
  path  Ltree        @default("root")
  notes Xml          @default("<a/>")
}
"#;
    let ast = parse(source).unwrap();
    let ir = validate_schema(ast).expect("a string default must be valid for text-backed types");
    let doc = ir.models.get("Doc").expect("Doc model");
    assert_eq!(
        doc.fields
            .iter()
            .filter(|f| f.default_value.is_some())
            .count(),
        5
    );
}

#[test]
fn test_string_default_is_still_rejected_for_a_numeric_type() {
    let source = r#"
model Doc {
  id    Int @id
  views Int @default("many")
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => assert!(msg.contains("Type mismatch")),
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_partial_index_rejected_on_mysql() {
    let source = r#"
datasource db {
  provider = "mysql"
  url      = "mysql://localhost/test"
}

model Task {
  id      Int     @id
  done    Boolean
  ownerId Int

  @@index([ownerId], where: done = false)
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(
                msg.contains("Partial indexes") && msg.contains("mysql"),
                "unexpected message: {}",
                msg
            );
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_partial_index_predicate_rejects_unknown_field() {
    let source = r#"
datasource db {
  provider = "postgresql"
  url      = "postgresql://localhost/test"
}

model Task {
  id      Int @id
  ownerId Int

  @@index([ownerId], where: archived = true)
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("archived"), "unexpected message: {}", msg);
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_partial_index_accepted_on_postgres_and_sqlite() {
    for provider in ["postgresql", "sqlite"] {
        let source = format!(
            r#"
datasource db {{
  provider = "{}"
  url      = "file:./dev.db"
}}

model Task {{
  id      Int     @id
  done    Boolean
  ownerId Int

  @@index([ownerId], where: done = false)
}}
"#,
            provider
        );
        let ast = parse(&source).unwrap();
        validate_schema(ast)
            .unwrap_or_else(|e| panic!("{} rejected partial index: {:?}", provider, e));
    }
}

#[test]
fn test_sql_style_boolean_literals_round_trip_through_validation() {
    let source = r#"
datasource db { provider = "postgresql" url = env("DATABASE_URL") }

model Flag {
  id Int     @id
  ok Boolean

  @@check(ok = TRUE)
  @@index([ok], where: ok = FALSE)
}
"#;
    let ast = parse(source).unwrap();
    let ir = validate_schema(ast).unwrap();
    let model = ir.models.get("Flag").unwrap();

    assert_eq!(model.check_constraints, vec![r#""ok" = TRUE"#.to_string()]);
    assert_eq!(
        model.indexes[0].predicate.as_deref(),
        Some(r#""ok" = FALSE"#)
    );
}

#[test]
fn provider_specific_keys_reject_unsupported_column_types() {
    for (provider, url, field, reason) in [
        (
            "mysql",
            "mysql://localhost/app",
            "binary Bytes @id",
            "Bytes or JSON field on MySQL",
        ),
        (
            "postgresql",
            "postgresql://localhost/app",
            "id Int @id value Xml @unique",
            "directly on Xml",
        ),
    ] {
        let schema = format!(
            "datasource db {{ provider = \"{provider}\" url = \"{url}\" }}\nmodel Example {{ {field} }}"
        );
        let error = nautilus_schema::validate_schema_source(&schema).unwrap_err();
        assert!(error.to_string().contains(reason), "{error}");
    }
}

#[test]
fn test_ignored_field_cannot_be_a_key() {
    let source = r#"
model Legacy {
  id     Int    @id
  opaque String @unique @ignore
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => assert!(
            msg.contains("cannot combine @ignore"),
            "unexpected message: {}",
            msg
        ),
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_index_cannot_reference_an_ignored_field() {
    let source = r#"
model Legacy {
  id     Int     @id
  opaque String? @ignore

  @@index([opaque])
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => assert!(
            msg.contains("@@index references 'opaque'") && msg.contains("@ignore"),
            "unexpected message: {}",
            msg
        ),
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_required_ignored_field_requires_model_ignore() {
    let source = r#"
model Legacy {
  id     Int    @id
  opaque String @ignore
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => assert!(
            msg.contains("no row could ever be created"),
            "unexpected message: {}",
            msg
        ),
        _ => panic!("Expected validation error"),
    }

    let ignored_model = r#"
model Legacy {
  id     Int    @id
  opaque String @ignore

  @@ignore
}
"#;
    let ast = parse(ignored_model).unwrap();
    validate_schema(ast).expect("@@ignore should make the required ignored field acceptable");
}

#[test]
fn test_relation_into_ignored_model_is_rejected() {
    let source = r#"
model Legacy {
  id    Int    @id
  posts Post[]

  @@ignore
}

model Post {
  id       Int    @id
  legacyId Int
  legacy   Legacy @relation(fields: [legacyId], references: [id])
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => assert!(
            msg.contains("relates to 'Legacy', which is @@ignore'd"),
            "unexpected message: {}",
            msg
        ),
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn test_optional_ignored_field_is_allowed() {
    let source = r#"
model Device {
  id     Int     @id
  name   String
  uptime String? @ignore
}
"#;
    let ast = parse(source).unwrap();
    let ir = validate_schema(ast).unwrap();
    let model = ir.models.get("Device").unwrap();

    assert!(!model.is_ignored);
    assert!(model.find_field("uptime").unwrap().is_ignored);
    assert!(!model.find_field("name").unwrap().is_ignored);
}

#[test]
fn a_second_datasource_block_is_rejected() {
    let source = r#"
datasource db {
  provider = "sqlite"
  url      = "sqlite:a.db"
}

datasource other {
  provider = "sqlite"
  url      = "sqlite:b.db"
}

model User {
  id Int @id
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("Duplicate datasource 'other'"), "{}", msg);
            assert!(msg.contains("already declared as 'db'"), "{}", msg);
        }
        _ => panic!("Expected validation error"),
    }
}

#[test]
fn a_second_generator_block_is_rejected() {
    let source = r#"
generator client {
  provider = "nautilus-client-js"
  output   = "./db"
}

generator extra {
  provider = "nautilus-client-js"
  output   = "./extra"
}

model User {
  id Int @id
}
"#;
    let ast = parse(source).unwrap();
    let err = validate_schema(ast).unwrap_err();
    match err {
        SchemaError::Validation(msg, _) => {
            assert!(msg.contains("Duplicate generator 'extra'"), "{}", msg);
        }
        _ => panic!("Expected validation error"),
    }
}

const SELF_RELATIONS: &str = r#"
model Revision {
  id           Int        @id @default(autoincrement())
  supersedesId Int?       @unique
  supersedes   Revision?  @relation(name: "Revisions", fields: [supersedesId], references: [id])
  successor    Revision?  @relation(name: "Revisions")
  parentId     Int?
  parent       Revision?  @relation(name: "Tree", fields: [parentId], references: [id])
  children     Revision[] @relation(name: "Tree")
}
"#;

/// The owning side of a one-to-one or one-to-many a model has with itself and
/// its opposite field share the relation's name: that name is what pairs them.
#[test]
fn test_named_self_relations_pair_their_two_ends() {
    use nautilus_schema::ir::ResolvedFieldType;

    let ir = validate_schema(parse(SELF_RELATIONS).unwrap()).unwrap();
    let revision = ir.get_model("Revision").unwrap();
    let relation = |field: &str| match &revision.find_field(field).unwrap().field_type {
        ResolvedFieldType::Relation(relation) => relation.clone(),
        other => panic!("{field} is not a relation: {other:?}"),
    };
    for (field, name, fields) in [
        ("supersedes", "Revisions", vec!["supersedesId".to_string()]),
        ("successor", "Revisions", vec![]),
        ("parent", "Tree", vec!["parentId".to_string()]),
        ("children", "Tree", vec![]),
    ] {
        let relation = relation(field);
        assert_eq!(relation.target_model, "Revision", "{field}");
        assert_eq!(relation.name.as_deref(), Some(name), "{field}");
        assert_eq!(relation.fields, fields, "{field}");
    }
}

/// Only one owning side may carry a name inside a model: two would be two
/// relations, and the name would no longer tell which one a field closes.
#[test]
fn test_two_owning_self_relations_cannot_share_a_name() {
    let source = r#"
model Revision {
  id    Int       @id
  aId   Int?      @unique
  a     Revision? @relation(name: "Same", fields: [aId], references: [id])
  bId   Int?      @unique
  b     Revision? @relation(name: "Same", fields: [bId], references: [id])
  back  Revision? @relation(name: "Same")
}
"#;
    match validate_schema(parse(source).unwrap()).unwrap_err() {
        SchemaError::Validation(msg, _) => assert!(
            msg.contains("Duplicate relation name 'Same' in model 'Revision'"),
            "unexpected message: {msg}"
        ),
        other => panic!("Expected a validation error, got {other:?}"),
    }
}

#[test]
fn an_omit_field_is_marked_in_the_ir() {
    let source = r#"
model User {
  id       Int     @id
  password String  @omit
  token    String? @omit @map("api_token")
  name     String
}

view Account {
  id     Int    @id
  secret String @omit
}
"#;
    let ir = validate_schema(parse(source).unwrap()).unwrap();
    let omitted = |model: &str| -> Vec<&str> {
        ir.models[model]
            .fields
            .iter()
            .filter(|field| field.is_omitted)
            .map(|field| field.logical_name.as_str())
            .collect()
    };
    assert_eq!(omitted("User"), ["password", "token"]);
    assert_eq!(omitted("Account"), ["secret"]);
}

#[test]
fn omit_is_refused_where_a_field_cannot_be_left_out() {
    let cases = [
        (
            "model User {\n  id Int @id @omit\n}\n",
            "Field 'id' in model 'User' cannot be @omit: the primary key is part of every result",
        ),
        (
            "model Pair {\n  a Int @omit\n  b Int\n  @@id([a, b])\n}\n",
            "Field 'a' in model 'Pair' cannot be @omit: the primary key is part of every result",
        ),
        (
            "model User {\n  id Int @id\n  posts Post[] @omit\n}\n\nmodel Post {\n  id Int @id\n  userId Int\n  user User @relation(fields: [userId], references: [id])\n}\n",
            "Field 'posts' in model 'User' cannot be @omit: a relation is loaded only when include asks for it",
        ),
        (
            "model User {\n  id Int @id\n  posts Post[]\n}\n\nmodel Post {\n  id Int @id\n  userId Int\n  user User @relation(fields: [userId], references: [id]) @omit\n}\n",
            "Field 'user' in model 'Post' cannot be @omit: a relation is loaded only when include asks for it",
        ),
        (
            "model User {\n  id Int @id\n  legacy String? @ignore @omit\n}\n",
            "Field 'legacy' in model 'User' cannot be @omit: @ignore already leaves it out of the client",
        ),
        (
            "view Report {\n  id Int @id @omit\n}\n",
            "Field 'id' in view 'Report' cannot be @omit: the primary key is part of every result",
        ),
        (
            "type Address {\n  street String @omit\n}\n\nmodel User {\n  id Int @id\n  home Address?\n}\n",
            "@omit is not allowed on fields inside a composite type (field 'street' in type 'Address')",
        ),
    ];
    for (source, expected) in cases {
        let ast = parse(source).unwrap();
        match validate_schema(ast).unwrap_err() {
            SchemaError::Validation(msg, _) => assert!(msg.contains(expected), "{source}\n{msg}"),
            other => panic!("expected a validation error for {source}, got {other:?}"),
        }
    }
}

#[test]
fn omit_is_allowed_on_a_foreign_key_and_on_enum_and_list_fields() {
    let source = r#"
enum Role {
  USER
  ADMIN
}

model User {
  id    Int      @id
  role  Role     @omit
  tags  String[] @omit
  posts Post[]
}

model Post {
  id     Int  @id
  userId Int  @omit
  user   User @relation(fields: [userId], references: [id])
}
"#;
    let ir = validate_schema(parse(source).unwrap()).unwrap();
    assert!(
        ir.models["Post"]
            .fields
            .iter()
            .any(|f| f.logical_name == "userId" && f.is_omitted)
    );
    assert!(
        ir.models["User"]
            .fields
            .iter()
            .filter(|f| f.is_omitted)
            .count()
            == 2
    );
}
