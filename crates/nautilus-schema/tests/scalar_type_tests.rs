//! The date, time, interval, network and narrow numeric scalars in a schema:
//! how they resolve, which providers take them, their defaults and the names
//! they reserve.

use nautilus_schema::ast::FieldType;
use nautilus_schema::ir::{ResolvedFieldType, ScalarType};
use nautilus_schema::{parse_schema_source, validate_schema_source};

fn schema(provider: &str, fields: &str) -> String {
    format!(
        "datasource db {{\n  provider = \"{provider}\"\n  url = env(\"DATABASE_URL\")\n}}\n\nmodel Sample {{\n  id Int @id\n{fields}\n}}\n"
    )
}

fn validation_error(source: &str) -> String {
    match validate_schema_source(source) {
        Ok(_) => panic!("schema should not validate:\n{source}"),
        Err(error) => error.to_string(),
    }
}

#[test]
fn every_new_scalar_resolves_to_its_ir_type() {
    let source = schema(
        "postgresql",
        "  seats SmallInt\n  ratio Float4\n  at DateTimeTz\n  day Date\n  clock Time\n  uptime Interval\n  address Inet\n  network Cidr\n  days Date[]",
    );
    let ir = validate_schema_source(&source)
        .expect("schema should validate")
        .ir;
    let model = &ir.models["Sample"];
    let scalar = |name: &str| match &model.find_field(name).unwrap().field_type {
        ResolvedFieldType::Scalar(scalar) => *scalar,
        other => panic!("{name} resolved to {other:?}"),
    };
    for (name, expected) in [
        ("seats", ScalarType::SmallInt),
        ("ratio", ScalarType::Float4),
        ("at", ScalarType::DateTimeTz),
        ("day", ScalarType::Date),
        ("clock", ScalarType::Time),
        ("uptime", ScalarType::Interval),
        ("address", ScalarType::Inet),
        ("network", ScalarType::Cidr),
        ("days", ScalarType::Date),
    ] {
        assert_eq!(scalar(name), expected, "{name}");
    }
    assert!(model.find_field("days").unwrap().is_array);
}

#[test]
fn interval_inet_and_cidr_are_postgres_only_and_the_rest_portable() {
    for provider in ["sqlite", "mysql"] {
        for ty in ["Interval", "Inet", "Cidr"] {
            let message = validation_error(&schema(provider, &format!("  value {ty}")));
            assert!(
                message.contains(&format!("Type '{ty}' is not supported by provider"))
                    && message.contains("PostgreSQL only"),
                "{provider}/{ty}: {message}"
            );
        }
        validate_schema_source(&schema(
            provider,
            "  seats SmallInt\n  ratio Float4\n  at DateTimeTz\n  day Date\n  clock Time",
        ))
        .unwrap_or_else(|error| panic!("{provider}: {error}"));
    }
}

#[test]
fn defaults_follow_the_column_type() {
    for fields in [
        "  at DateTimeTz @default(now())",
        "  day Date @default(\"2026-01-01\")",
        "  clock Time @default(\"09:00:00\")",
        "  uptime Interval @default(\"P1D\")",
        "  address Inet @default(\"127.0.0.1\")",
        "  network Cidr @default(\"10.0.0.0/8\")",
        "  seats SmallInt @default(3)",
        "  ratio Float4 @default(0.5)",
    ] {
        validate_schema_source(&schema("postgresql", fields))
            .unwrap_or_else(|error| panic!("{fields}: {error}"));
    }
    for (fields, expected) in [
        (
            "  day Date @default(now())",
            "now() can only be used with DateTime or DateTimeTz fields",
        ),
        (
            "  at DateTimeTz @default(\"2026-01-01T00:00:00Z\")",
            "Type mismatch",
        ),
        ("  seats SmallInt @default(\"3\")", "Type mismatch"),
        ("  ratio Float4 @default(true)", "Type mismatch"),
    ] {
        let message = validation_error(&schema("postgresql", fields));
        assert!(message.contains(expected), "{fields}: {message}");
    }
}

#[test]
fn updated_at_takes_a_datetime_tz() {
    validate_schema_source(&schema("sqlite", "  touchedAt DateTimeTz @updatedAt"))
        .expect("@updatedAt on DateTimeTz should validate");
    let message = validation_error(&schema("sqlite", "  touchedOn Date @updatedAt"));
    assert!(
        message.contains("@updatedAt can only be applied to DateTime or DateTimeTz fields"),
        "{message}"
    );
}

#[test]
fn a_declaration_cannot_take_the_name_of_a_built_in_scalar() {
    for (declaration, kind) in [
        ("model Date {\n  id Int @id\n}", "model"),
        ("enum Interval {\n  SHORT\n}", "enum"),
        ("type Inet {\n  host String\n}", "type"),
    ] {
        let source = format!(
            "datasource db {{\n  provider = \"postgresql\"\n  url = \"x\"\n}}\n{declaration}\n"
        );
        let message = validation_error(&source);
        assert!(
            message.contains("is a built-in scalar type and cannot name a")
                && message.contains(&format!("rename the {kind}")),
            "{message}"
        );
    }
}

#[test]
fn every_reserved_scalar_name_parses_as_a_scalar() {
    for name in [
        "String",
        "Boolean",
        "Int",
        "BigInt",
        "SmallInt",
        "Float",
        "Float4",
        "DateTime",
        "DateTimeTz",
        "Date",
        "Time",
        "Interval",
        "Bytes",
        "Json",
        "Uuid",
        "Citext",
        "Hstore",
        "Ltree",
        "Geometry",
        "Geography",
        "Jsonb",
        "Xml",
        "Inet",
        "Cidr",
    ] {
        assert!(FieldType::is_builtin_scalar_name(name), "{name}");
        let ast = parse_schema_source(&format!("model Sample {{\n  value {name}\n}}\n")).unwrap();
        let model = ast.models().next().unwrap();
        assert!(
            !matches!(model.fields[0].field_type, FieldType::UserType(_)),
            "{name} parsed as a user type"
        );
    }
    for name in ["Vector", "Char", "VarChar", "Decimal"] {
        assert!(FieldType::is_builtin_scalar_name(name), "{name}");
    }
    assert!(!FieldType::is_builtin_scalar_name("Timestamp"));
}
