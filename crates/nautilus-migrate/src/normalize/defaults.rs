//! `DEFAULT` expressions: the form introspection stores, and the form the diff
//! compares.

use super::sql_text::{
    collapse_whitespace, quoted_sql_prefix_len, strip_casts, unquote_numeric_cast_literals,
};
use crate::provider::DatabaseProvider;
use crate::utils::{lowercase_outside_quotes, strip_outer_parens};
use nautilus_core::Value;

/// Strip Postgres-generated type casts from a default expression.
pub(crate) fn normalize_pg_default(default: &str) -> String {
    let s = unquote_numeric_cast_literals(default.trim());
    let s = strip_casts(&s);
    collapse_whitespace(&s)
}

/// Normalise a SQLite default expression for comparison.
pub(crate) fn normalize_sqlite_default(raw: &str) -> String {
    let s = raw.trim();
    strip_outer_parens(s)
}

/// Normalise a default-value expression for comparison so that cosmetic
/// differences don't cause false-positive [`Change::DefaultChanged`](crate::Change::DefaultChanged).
///
/// Ignore SQL keyword case and optional outer parentheses. Literal values
/// must retain their case, since a change to them affects future inserts.
pub(crate) fn normalize_default(s: &str) -> String {
    let lowered = lowercase_outside_quotes(s.trim());
    strip_outer_parens(&lowered)
}

pub(crate) fn normalize_float_default(s: &str, single_precision: bool) -> String {
    let s = normalize_default(s);
    if single_precision {
        s.parse::<f32>()
            .map(|number| number.to_string())
            .unwrap_or(s)
    } else {
        s.parse::<f64>()
            .map(|number| number.to_string())
            .unwrap_or(s)
    }
}

pub(crate) fn normalize_decimal_default(s: &str) -> String {
    let normalized = normalize_default(s);
    match nautilus_core::parse_decimal(&normalized) {
        Some(Value::Decimal(value)) => value.normalize().to_string(),
        Some(Value::WideDecimal(value)) => value,
        _ => normalized,
    }
}

/// MySQL pads literal TIME defaults to the precision of the column.
pub(crate) fn normalize_mysql_time_default(s: &str) -> String {
    let normalized = normalize_default(s);
    normalized
        .strip_prefix('\'')
        .and_then(|literal| literal.strip_suffix('\''))
        .and_then(nautilus_core::parse_time)
        .map_or(normalized, |time| {
            format!("'{}'", nautilus_core::IsoTime(time))
        })
}

pub(crate) fn normalize_enum_default(s: &str, provider: DatabaseProvider) -> String {
    let s = strip_outer_parens(s.trim());
    if provider != DatabaseProvider::Postgres {
        return s;
    }

    let s = strip_casts(&s);
    let mut rest = s.as_str();
    let mut result = String::with_capacity(rest.len());
    while let Some(index) = rest.find('\'') {
        let escaped = rest[..index].ends_with(['E', 'e']);
        result.push_str(&rest[..index]);
        rest = &rest[index..];
        let len = quoted_sql_prefix_len(rest, escaped);
        let literal = &rest[..len];
        // pg_get_expr emits ordinary strings under standard_conforming_strings.
        if !escaped && literal.contains('\\') {
            result.push('E');
            result.push_str(&literal.replace('\\', "\\\\"));
        } else {
            result.push_str(literal);
        }
        rest = &rest[len..];
    }
    result.push_str(rest);
    collapse_whitespace(&result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_comparison_preserves_literal_case() {
        assert_eq!(
            normalize_default(" (LOWER('It''s Blue')) "),
            "lower('It''s Blue')"
        );
        assert_ne!(normalize_default("'Blue'"), normalize_default("'BLUE'"));
    }

    #[test]
    fn mysql_time_default_padding_is_not_a_change() {
        for (declared, inspected) in [
            ("'08:30:00'", "'08:30:00.000000'"),
            ("'16:30:00.25'", "'16:30:00.250000'"),
        ] {
            assert_eq!(
                normalize_mysql_time_default(declared),
                normalize_mysql_time_default(inspected)
            );
        }
        assert_ne!(
            normalize_mysql_time_default("'08:30:00.1'"),
            normalize_mysql_time_default("'08:30:00.000001'")
        );
        assert_eq!(
            normalize_mysql_time_default("CURRENT_TIME(6)"),
            "current_time(6)"
        );
    }

    #[test]
    fn pg_default_strips_cast() {
        assert_eq!(normalize_pg_default("'hello'::text"), "'hello'");
    }

    #[test]
    fn pg_numeric_default_casts_preserve_literal_precision_and_type() {
        assert_eq!(normalize_pg_default("'-3'::integer"), "-3");
        assert_eq!(
            normalize_pg_default("'9007199254740993'::bigint"),
            "9007199254740993"
        );
        assert_eq!(normalize_pg_default("'-12.50'::numeric"), "-12.50");
        assert_eq!(
            normalize_pg_default("'-1.5e-10'::double precision"),
            "-1.5e-10"
        );
        assert_eq!(normalize_pg_default("'-3'::text"), "'-3'");
    }

    #[test]
    fn equivalent_float_default_notations_compare_equal() {
        for single_precision in [false, true] {
            assert_eq!(
                normalize_float_default("-1.5e-10", single_precision),
                normalize_float_default("-0.00000000015", single_precision)
            );
            assert_ne!(
                normalize_float_default("-1.5e-10", single_precision),
                normalize_float_default("-1.6e-10", single_precision)
            );
        }
    }

    #[test]
    fn pg_default_no_cast() {
        assert_eq!(normalize_pg_default("42"), "42");
    }

    #[test]
    fn pg_default_preserves_function() {
        assert_eq!(normalize_pg_default("now()"), "now()");
    }

    #[test]
    fn pg_default_nextval_keeps_closing_paren() {
        assert_eq!(
            normalize_pg_default("nextval('tags_id_seq'::regclass)"),
            "nextval('tags_id_seq')"
        );
        assert_eq!(
            normalize_pg_default("nextval('_nautilus_migrations_id_seq'::regclass)"),
            "nextval('_nautilus_migrations_id_seq')"
        );
    }

    #[test]
    fn pg_default_character_varying_cast() {
        assert_eq!(
            normalize_pg_default("'DRAFT'::character varying"),
            "'DRAFT'"
        );
    }

    #[test]
    fn pg_default_quoted_identifier_cast() {
        assert_eq!(normalize_pg_default("'DRAFT'::\"poststatus\""), "'DRAFT'");
        assert_eq!(normalize_pg_default("'user'::\"role\""), "'user'");
        assert_eq!(normalize_pg_default("'USER'::\"Role\""), "'USER'");
    }

    #[test]
    fn sqlite_default_strips_parens() {
        assert_eq!(normalize_sqlite_default("(42)"), "42");
    }

    #[test]
    fn sqlite_default_preserves_nested_parens() {
        assert_eq!(normalize_sqlite_default("((1+2))"), "(1+2)");
    }

    #[test]
    fn sqlite_default_no_parens() {
        assert_eq!(normalize_sqlite_default("'hello'"), "'hello'");
    }

    #[test]
    fn sqlite_default_preserves_string_casing() {
        assert_eq!(normalize_sqlite_default("'Hello World'"), "'Hello World'");
    }
}
