//! Scalar type inference: what a live column's SQL type is called in a schema,
//! and whether it has a faithful spelling there at all.

use std::collections::{HashMap, HashSet};

use super::naming::{enum_source_name, to_pascal_case};
use crate::ddl::DatabaseProvider;
use crate::live::{LiveCompositeType, LiveSchema};
pub(super) use crate::utils::parse_inline_enum_variants;
use nautilus_core::TableName;

pub(super) fn enum_variant_names(labels: &[String]) -> Vec<String> {
    fn is_identifier(label: &str) -> bool {
        let mut chars = label.chars();
        chars
            .next()
            .is_some_and(|ch| ch.is_alphabetic() || ch == '_')
            && label != "_"
            && chars.all(|ch| ch.is_alphanumeric() || ch == '_')
            && !nautilus_schema::TokenKind::from_ident(label).is_keyword()
    }

    let mut used: HashSet<String> = labels
        .iter()
        .filter(|label| is_identifier(label))
        .cloned()
        .collect();
    labels
        .iter()
        .map(|label| {
            if is_identifier(label) {
                return label.clone();
            }
            let base: String = label
                .chars()
                .map(|ch| {
                    if ch.is_ascii_alphanumeric() {
                        ch.to_ascii_uppercase()
                    } else {
                        '_'
                    }
                })
                .collect();
            let base = base.trim_matches('_');
            let base = if base.is_empty() {
                "VALUE".to_owned()
            } else if base.starts_with(|ch: char| ch.is_ascii_digit()) {
                format!("VALUE_{base}")
            } else {
                base.to_owned()
            };
            super::naming::choose_unique_field_name(vec![base], &mut used)
        })
        .collect()
}

/// Infer the `.nautilus` scalar type name from a normalised SQL type string.
///
/// `enums` is the map of live enum type names (lower-cased) to their variants.
/// `composite_types` is the map of live composite type names (lower-cased) to their definitions.
/// When `sql_type` matches a known enum or composite type the corresponding PascalCase name
/// is returned.  Array types (ending with `[]`) are handled recursively.
/// Unrecognised types fall back to `String`.
/// Whether `db pull` has a faithful Nautilus spelling for a live column type.
///
/// `infer_nautilus_type` falls back to `String` for anything it does not know,
/// which is fine for display but disastrous for a round-trip: the very next
/// `db push` would see `interval` on one side and `text` on the other and
/// propose rewriting the column. Columns that hit the fallback are marked
/// `@ignore` instead, so Nautilus leaves them alone.
pub(super) fn is_representable_type(
    provider: DatabaseProvider,
    sql_type: &str,
    enums: &HashMap<String, Vec<String>>,
    composite_types: &HashMap<String, LiveCompositeType>,
) -> bool {
    let t = sql_type.trim();
    if let Some(inner) = t.strip_suffix("[]") {
        return is_representable_type(provider, inner, enums, composite_types);
    }
    if t.is_empty() {
        return false;
    }
    if provider == DatabaseProvider::Mysql
        && (matches!(
            t,
            "text" | "tinyint" | "mediumint" | "datetime" | "time" | "binary" | "varbinary"
        ) || t.starts_with("timestamp")
            || (t.starts_with("datetime(") && t != "datetime(6)")
            || (t.starts_with("time(") && t != "time(6)"))
    {
        // A different length, precision or timestamp type would change the
        // live column on the next push. The schema cannot spell these types.
        return false;
    }
    infer_nautilus_type(sql_type, enums, composite_types) != "String"
        || is_known_string_type(&t.to_lowercase())
}

/// The live types that legitimately map onto `String`, as opposed to reaching
/// the `infer_nautilus_type` fallback.
fn is_known_string_type(lowercased: &str) -> bool {
    matches!(lowercased, "text" | "clob")
        || lowercased.starts_with("varchar")
        || lowercased.starts_with("character varying")
        || (lowercased.starts_with("char(") && !lowercased.starts_with("char(36"))
}

pub(super) fn infer_nautilus_type(
    sql_type: &str,
    enums: &HashMap<String, Vec<String>>,
    composite_types: &HashMap<String, LiveCompositeType>,
) -> String {
    // A MySQL column enum names no type, so it is resolved by its variants
    // against the declarations `lift_inline_enums` produced for them.
    if let Some(variants) = parse_inline_enum_variants(sql_type)
        && let Some(name) = enums
            .iter()
            .find(|(_, known)| **known == variants)
            .map(|(name, _)| name)
    {
        return enum_source_name(name, enums, composite_types);
    }

    let raw = sql_type.trim().trim_matches('"');

    if let Some(inner) = sql_type.trim().strip_suffix("[]") {
        let inner_type = infer_nautilus_type(inner, enums, composite_types);
        return format!("{}[]", inner_type);
    }

    if let Some(enum_name) = matching_named_type(raw, enums) {
        return enum_source_name(enum_name, enums, composite_types);
    }

    if let Some(composite_name) = matching_named_type(raw, composite_types) {
        return to_pascal_case(composite_name);
    }

    let t = raw.to_ascii_lowercase();
    if let Some(inner) = t
        .strip_prefix("decimal(")
        .or_else(|| t.strip_prefix("numeric("))
        && let Some(inner) = inner.strip_suffix(')')
    {
        let parts: Vec<&str> = inner.splitn(2, ',').collect();
        if parts.len() == 2 {
            let p = parts[0].trim();
            let s = parts[1].trim();
            return format!("Decimal({}, {})", p, s);
        }
    }

    if let Some(length) = parse_sized_type_length(&t, "varchar(")
        .or_else(|| parse_sized_type_length(&t, "character varying("))
    {
        return format!("VarChar({})", length);
    }

    if let Some(dimension) = parse_sized_type_length(&t, "vector(") {
        return format!("Vector({})", dimension);
    }

    if t == "geometry" || t.starts_with("geometry(") {
        return "Geometry".to_string();
    }

    if t == "geography" || t.starts_with("geography(") {
        return "Geography".to_string();
    }

    if let Some(length) =
        parse_sized_type_length(&t, "char(").or_else(|| parse_sized_type_length(&t, "character("))
    {
        if length == 36 {
            return "Uuid".to_string();
        }
        return format!("Char({})", length);
    }

    match t.as_str() {
        "text" | "clob" => "String".to_string(),
        "citext" => "Citext".to_string(),
        "hstore" => "Hstore".to_string(),
        "ltree" => "Ltree".to_string(),
        "geometry" => "Geometry".to_string(),
        "geography" => "Geography".to_string(),
        t if t.starts_with("varchar") || t.starts_with("character varying") => "String".to_string(),
        "uuid" | "char(36)" => "Uuid".to_string(),
        t if t.starts_with("char(") && !t.starts_with("char(36") => "String".to_string(),
        "integer" | "int" | "int4" | "tinyint" | "mediumint" => "Int".to_string(),
        "smallint" | "int2" => "SmallInt".to_string(),
        "bigint" | "int8" | "bigserial" | "unsigned bigint" => "BigInt".to_string(),
        "boolean" | "bool" => "Boolean".to_string(),
        // PostgreSQL's `real` is normalised to `float4`, the spelling a
        // `Float4` column is created with; a bare `real` is SQLite's `Float`.
        "float4" | "float" => "Float4".to_string(),
        "real" | "double precision" | "float8" | "double" => "Float".to_string(),
        "decimal" | "numeric" => "Float".to_string(),
        "timestamp" | "timestamp without time zone" | "datetime" => "DateTime".to_string(),
        "timestamptz" | "timestamp with time zone" => "DateTimeTz".to_string(),
        t if t.starts_with("datetime(") || t.starts_with("timestamp(") => "DateTime".to_string(),
        "date" => "Date".to_string(),
        "time" | "time without time zone" => "Time".to_string(),
        t if t.starts_with("time(") => "Time".to_string(),
        "interval" => "Interval".to_string(),
        "inet" => "Inet".to_string(),
        "cidr" => "Cidr".to_string(),
        "bytea" | "blob" | "binary" | "varbinary" => "Bytes".to_string(),
        "json" => "Json".to_string(),
        "jsonb" => "Jsonb".to_string(),
        "xml" => "Xml".to_string(),
        _ => "String".to_string(),
    }
}

pub(super) fn matching_named_type<'a, T>(
    candidate: &str,
    named_types: &'a HashMap<String, T>,
) -> Option<&'a str> {
    named_types
        .get_key_value(candidate)
        .map(|(name, _)| name.as_str())
        .or_else(|| {
            let mut candidates = named_types
                .keys()
                .filter(|name| name.eq_ignore_ascii_case(candidate));
            candidates
                .next()
                .filter(|_| candidates.next().is_none())
                .map(String::as_str)
        })
}

pub(super) fn render_column_type(
    live: &LiveSchema,
    provider: DatabaseProvider,
    column: &crate::live::LiveColumn,
) -> String {
    let mut type_str = infer_nautilus_type(&column.col_type, &live.enums, &live.composite_types);
    if provider == DatabaseProvider::Sqlite
        && (type_str.starts_with("VarChar(") || type_str.starts_with("Char("))
    {
        type_str = "String".to_string();
    }
    if column.nullable && type_supports_optional_modifier(&type_str) {
        format!("{}?", type_str)
    } else {
        type_str
    }
}

fn type_supports_optional_modifier(nautilus_type: &str) -> bool {
    !nautilus_type.ends_with("[]")
}

fn parse_sized_type_length(sql_type: &str, prefix: &str) -> Option<usize> {
    let inner = sql_type.strip_prefix(prefix)?.strip_suffix(')')?;
    inner.trim().parse().ok()
}

pub(super) fn can_infer_autoincrement(col_type: &str) -> bool {
    let normalized = col_type.trim().to_lowercase();
    let base = normalized.strip_suffix("[]").unwrap_or(&normalized);
    matches!(
        base,
        "integer"
            | "int"
            | "int2"
            | "int4"
            | "smallint"
            | "tinyint"
            | "mediumint"
            | "bigint"
            | "int8"
            | "unsigned bigint"
    )
}

/// Parse the variants out of a MySQL inline column enum, `enum('A','B')`.
///
/// Returns `None` for any other column type. A quote inside a variant is
/// doubled by MySQL, matching the escaping the DDL generator emits.
/// Promote every inline column enum to a named entry in [`LiveSchema::enums`].
///
/// Columns sharing a variant list share one declaration, named after the first
/// table and column that introduce it, so the pulled schema does not repeat the
/// same enum once per column. Returns `None` when there is nothing to lift, so
/// the common case does not pay for a clone.
pub(super) fn lift_inline_enums(live: &LiveSchema) -> Option<LiveSchema> {
    let mut lifted: Vec<(String, Vec<String>)> = Vec::new();

    let mut table_names: Vec<&TableName> = live.tables.keys().collect();
    table_names.sort();
    for table_name in table_names {
        let table = &live.tables[table_name];
        for column in &table.columns {
            let Some(variants) = parse_inline_enum_variants(&column.col_type) else {
                continue;
            };
            if lifted.iter().any(|(_, known)| *known == variants) {
                continue;
            }
            let base = format!("{}_{}", table_name, column.name);
            let name = std::iter::once(base.clone())
                .chain((2..).map(|suffix| format!("{base}_{suffix}")))
                .find(|name| {
                    !live.enums.contains_key(name)
                        && !lifted.iter().any(|(existing, _)| existing == name)
                })
                .expect("one enum declaration name is free");
            lifted.push((name, variants));
        }
    }

    if lifted.is_empty() {
        return None;
    }

    let mut augmented = live.clone();
    augmented.enums.extend(lifted);
    Some(augmented)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn infers_types_correctly() {
        let no_enums = HashMap::new();
        let no_composites = HashMap::new();
        assert_eq!(
            infer_nautilus_type("text", &no_enums, &no_composites),
            "String"
        );
        assert_eq!(
            infer_nautilus_type("integer", &no_enums, &no_composites),
            "Int"
        );
        assert_eq!(
            infer_nautilus_type("bigint", &no_enums, &no_composites),
            "BigInt"
        );
        assert_eq!(
            infer_nautilus_type("boolean", &no_enums, &no_composites),
            "Boolean"
        );
        assert_eq!(
            infer_nautilus_type("double precision", &no_enums, &no_composites),
            "Float"
        );
        assert_eq!(
            infer_nautilus_type("timestamp", &no_enums, &no_composites),
            "DateTime"
        );
        assert_eq!(
            infer_nautilus_type("uuid", &no_enums, &no_composites),
            "Uuid"
        );
        assert_eq!(
            infer_nautilus_type("citext", &no_enums, &no_composites),
            "Citext"
        );
        assert_eq!(
            infer_nautilus_type("hstore", &no_enums, &no_composites),
            "Hstore"
        );
        assert_eq!(
            infer_nautilus_type("ltree", &no_enums, &no_composites),
            "Ltree"
        );
        assert_eq!(
            infer_nautilus_type("vector(1536)", &no_enums, &no_composites),
            "Vector(1536)"
        );
        assert_eq!(
            infer_nautilus_type("jsonb", &no_enums, &no_composites),
            "Jsonb"
        );
        assert_eq!(
            infer_nautilus_type("bytea", &no_enums, &no_composites),
            "Bytes"
        );
        assert_eq!(
            infer_nautilus_type("decimal(10, 2)", &no_enums, &no_composites),
            "Decimal(10, 2)"
        );
        assert_eq!(
            infer_nautilus_type("varchar(255)", &no_enums, &no_composites),
            "VarChar(255)"
        );
        assert_eq!(
            infer_nautilus_type("char(36)", &no_enums, &no_composites),
            "Uuid"
        );
        assert_eq!(
            infer_nautilus_type("char(10)", &no_enums, &no_composites),
            "Char(10)"
        );
        for (live, expected) in [
            ("smallint", "SmallInt"),
            ("float4", "Float4"),
            ("float", "Float4"),
            ("real", "Float"),
            ("double", "Float"),
            ("timestamptz", "DateTimeTz"),
            ("timestamp with time zone", "DateTimeTz"),
            ("date", "Date"),
            ("time", "Time"),
            ("time(6)", "Time"),
            ("interval", "Interval"),
            ("inet", "Inet"),
            ("cidr", "Cidr"),
            ("date[]", "Date[]"),
        ] {
            assert_eq!(
                infer_nautilus_type(live, &no_enums, &no_composites),
                expected,
                "{live}"
            );
        }
        assert!(!is_representable_type(
            DatabaseProvider::Postgres,
            "timetz",
            &no_enums,
            &no_composites
        ));

        let mut with_enums = HashMap::new();
        with_enums.insert(
            "role".to_string(),
            vec!["ADMIN".to_string(), "USER".to_string()],
        );
        assert_eq!(
            infer_nautilus_type("role", &with_enums, &no_composites),
            "Role"
        );
    }

    #[test]
    fn infers_scalar_arrays() {
        let no_enums = HashMap::new();
        let no_composites = HashMap::new();
        assert_eq!(
            infer_nautilus_type("integer[]", &no_enums, &no_composites),
            "Int[]"
        );
        assert_eq!(
            infer_nautilus_type("text[]", &no_enums, &no_composites),
            "String[]"
        );
        assert_eq!(
            infer_nautilus_type("boolean[]", &no_enums, &no_composites),
            "Boolean[]"
        );
        assert_eq!(
            infer_nautilus_type("uuid[]", &no_enums, &no_composites),
            "Uuid[]"
        );
        assert_eq!(
            infer_nautilus_type("citext[]", &no_enums, &no_composites),
            "Citext[]"
        );
        assert_eq!(
            infer_nautilus_type("jsonb[]", &no_enums, &no_composites),
            "Jsonb[]"
        );
    }

    #[test]
    fn infers_enum_array() {
        let no_composites = HashMap::new();
        let mut enums = HashMap::new();
        enums.insert(
            "status".to_string(),
            vec!["ACTIVE".to_string(), "INACTIVE".to_string()],
        );
        assert_eq!(
            infer_nautilus_type("status[]", &enums, &no_composites),
            "Status[]"
        );
    }

    #[test]
    fn infers_composite_type() {
        use crate::live::LiveCompositeType;
        let no_enums = HashMap::new();
        let mut composites = HashMap::new();
        composites.insert(
            "address".to_string(),
            LiveCompositeType {
                name: "address".to_string(),
                fields: vec![],
            },
        );
        assert_eq!(
            infer_nautilus_type("address", &no_enums, &composites),
            "Address"
        );
        assert_eq!(
            infer_nautilus_type("address[]", &no_enums, &composites),
            "Address[]"
        );
    }
}
