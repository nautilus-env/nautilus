//! Shared low-level utilities for `nautilus-migrate`.

use crate::provider::DatabaseProvider;

pub(crate) fn quote_enum_label(provider: DatabaseProvider, label: &str) -> String {
    let quoted = label.replace('\'', "''");
    match provider {
        DatabaseProvider::Postgres if quoted.contains('\\') => {
            format!("E'{}'", quoted.replace('\\', "\\\\"))
        }
        DatabaseProvider::Mysql => format!("'{}'", quoted.replace('\\', "\\\\")),
        _ => format!("'{quoted}'"),
    }
}

/// Parse the labels from a native MySQL column type.
pub(crate) fn parse_inline_enum_variants(col_type: &str) -> Option<Vec<String>> {
    let col_type = col_type.trim();
    if !col_type.get(..5)?.eq_ignore_ascii_case("enum(") {
        return None;
    }
    let mut rest = col_type[5..].strip_suffix(')')?.trim();
    let mut labels = Vec::new();
    loop {
        let body = rest.strip_prefix('\'')?;
        let mut chars = body.char_indices().peekable();
        let mut label = String::new();
        let end = loop {
            let (index, ch) = chars.next()?;
            match ch {
                '\'' if chars.next_if(|(_, next)| *next == '\'').is_some() => label.push('\''),
                '\'' => break index + 1,
                '\\' => label.push(match chars.next()?.1 {
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    'b' => '\u{8}',
                    'Z' => '\u{1a}',
                    '0' => '\0',
                    other => other,
                }),
                ch => label.push(ch),
            }
        };
        labels.push(label);
        rest = body[end..].trim();
        if rest.is_empty() {
            return Some(labels);
        }
        rest = rest.strip_prefix(',')?.trim_start();
    }
}

/// Whether `sql` is exactly one quoted string literal, with its quotes
/// escaped by doubling or by a backslash: `'it''s'` is one, `'a' || 'b'` is
/// not.
pub(crate) fn is_one_string_literal(sql: &str) -> bool {
    let Some(body) = sql
        .strip_prefix('\'')
        .and_then(|rest| rest.strip_suffix('\''))
    else {
        return false;
    };
    let mut chars = body.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                chars.next();
            }
            '\'' if chars.next() != Some('\'') => return false,
            _ => {}
        }
    }
    true
}

/// Strip a single balanced outer layer of parentheses from `s`, if present.
///
/// Used when comparing DEFAULT expressions: SQLite versions differ on whether
/// they wrap expressions in parentheses in `PRAGMA table_info` output, and
/// PostgreSQL sometimes adds them too.  By stripping exactly one balanced
/// layer in both the live value and the schema-generated value, we avoid
/// false-positive [`crate::diff::Change::DefaultChanged`] detections.
///
/// Only strips if `s` begins with `(`, ends with `)`, and the opening paren
/// is closed by that final paren rather than by an earlier one: `(a)` becomes
/// `a`, while `(a) OR (b)` and `((a)(b))` are left alone. Parentheses inside
/// single-quoted literals are not counted.
pub(crate) fn strip_outer_parens(s: &str) -> String {
    if !(s.starts_with('(') && s.ends_with(')')) {
        return s.to_string();
    }

    let inner = &s[1..s.len() - 1];
    let mut depth: i32 = 0;
    let mut in_quotes = false;
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' if in_quotes => {
                chars.next();
            }
            '\'' => in_quotes = !in_quotes,
            '(' if !in_quotes => depth += 1,
            ')' if !in_quotes => {
                depth -= 1;
                if depth < 0 {
                    return s.to_string();
                }
            }
            _ => {}
        }
    }

    if depth == 0 && !in_quotes {
        return inner.to_string();
    }
    s.to_string()
}

/// Lower-case a SQL fragment, leaving single-quoted literals untouched.
///
/// A MySQL `enum('DRAFT','PUBLISHED')` is reported by the server with the
/// variants spelled as declared, so folding their case would make the type
/// compare unequal to the one the DDL generator emits.
pub(crate) fn lowercase_outside_quotes(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut in_quotes = false;
    for ch in sql.chars() {
        if ch == '\'' {
            in_quotes = !in_quotes;
            out.push(ch);
        } else if in_quotes {
            out.push(ch);
        } else {
            out.extend(ch.to_lowercase());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_simple_parens() {
        assert_eq!(strip_outer_parens("(42)"), "42");
    }

    #[test]
    fn strips_nested_inner_parens() {
        assert_eq!(strip_outer_parens("((a)(b))"), "(a)(b)");
    }

    #[test]
    fn no_strip_unbalanced() {
        assert_eq!(strip_outer_parens("(a(b)"), "(a(b)");
    }

    #[test]
    fn no_strip_when_the_first_paren_closes_early() {
        assert_eq!(
            strip_outer_parens("(notes IS NULL) OR (char_length(notes) > 3)"),
            "(notes IS NULL) OR (char_length(notes) > 3)"
        );
    }

    #[test]
    fn parens_inside_string_literals_do_not_count() {
        assert_eq!(strip_outer_parens("(code LIKE 'a)b')"), "code LIKE 'a)b'");
    }

    #[test]
    fn no_strip_without_parens() {
        assert_eq!(strip_outer_parens("hello"), "hello");
    }

    #[test]
    fn no_strip_empty() {
        assert_eq!(strip_outer_parens(""), "");
    }
}

/// Re-render a boolean expression written in the Nautilus schema dialect as
/// plain SQL.
///
/// The inspector stores index predicates and CHECK expressions in the schema
/// dialect (`status IN ['A', 'B']`, `active = TRUE`) so they can be written
/// straight back out by `db pull`. Down-migrations rebuild the same index from
/// that snapshot and need real SQL again, which is what
/// [`nautilus_schema::bool_expr::BoolExpr::to_sql`] produces. Expressions the
/// parser does not understand are passed through unchanged.
pub(crate) fn schema_bool_expr_to_sql(expr: &str) -> String {
    let mut lexer = nautilus_schema::Lexer::new(expr);
    let mut tokens = Vec::new();
    loop {
        match lexer.next_token() {
            Ok(token) if matches!(token.kind, nautilus_schema::TokenKind::Eof) => break,
            Ok(mut token) => {
                let source = &expr[token.span.start..token.span.end];
                if matches!(token.kind, nautilus_schema::TokenKind::String(_))
                    && source.starts_with('"')
                {
                    token.kind = nautilus_schema::TokenKind::Ident(source.to_owned());
                }
                tokens.push(token);
            }
            Err(_) => return expr.to_string(),
        }
    }

    nautilus_schema::bool_expr::parse_bool_expr(&tokens, nautilus_schema::Span::new(0, expr.len()))
        .map(|parsed| parsed.to_sql())
        .unwrap_or_else(|_| expr.to_string())
}

#[cfg(test)]
mod bool_expr_tests {
    use super::schema_bool_expr_to_sql;

    #[test]
    fn bracket_in_list_becomes_sql_in_list() {
        assert_eq!(
            schema_bool_expr_to_sql("status IN [ACTIVE, PENDING]"),
            "status IN ('ACTIVE', 'PENDING')"
        );
    }

    #[test]
    fn boolean_comparison_round_trips() {
        assert_eq!(schema_bool_expr_to_sql("active = true"), "active = TRUE");
    }

    #[test]
    fn unparseable_expression_is_passed_through() {
        assert_eq!(
            schema_bool_expr_to_sql("lower(name) LIKE 'a%'"),
            "lower(name) LIKE 'a%'"
        );
    }
}

/// The physical name of an index declared without `map:`.
///
/// The name lists the columns sorted, so it does not change when the same
/// columns are declared in another order; the index key keeps the declared
/// order.
pub(crate) fn default_index_name(table: &str, columns: &[String]) -> String {
    let mut sorted = columns.to_vec();
    sorted.sort();
    format!("idx_{}_{}", table, sorted.join("_"))
}

pub use crate::plan::requires_own_transaction;

#[cfg(test)]
mod own_transaction_tests {
    use super::requires_own_transaction;

    #[test]
    fn enum_add_value_runs_alone() {
        assert!(requires_own_transaction(
            "ALTER TYPE \"shade\" ADD VALUE IF NOT EXISTS 'blue'"
        ));
    }

    #[test]
    fn other_statements_stay_in_the_transaction() {
        assert!(!requires_own_transaction(
            "ALTER TABLE \"Box\" ALTER COLUMN \"shade\" SET DEFAULT 'blue'"
        ));
        assert!(!requires_own_transaction(
            "ALTER TYPE \"shade\" RENAME TO \"shade_old\""
        ));
    }
}
