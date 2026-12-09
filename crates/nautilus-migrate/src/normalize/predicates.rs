//! Boolean SQL expressions: `CHECK` constraints, partial-index predicates and
//! generated-column expressions.

use nautilus_schema::Span;
use nautilus_schema::bool_expr::BoolExpr;

use crate::provider::DatabaseProvider;

use super::sql_text::{
    collapse_whitespace, convert_any_array_to_in, convert_in_parens_to_brackets, lex_catalog_expr,
    quoted_sql_prefix_len, strip_all_outer_parens, strip_all_sql_outer_parens, strip_casts,
    strip_numeric_paren_literals, unquote_numeric_cast_literals,
};

/// A policy expression with its whitespace collapsed outside literals and its
/// outer parentheses removed: the form `db pull` writes, and the one the diff
/// compares when PostgreSQL could not rewrite a declared expression.
pub(crate) fn tidy_policy_expr(sql: &str) -> String {
    let mut s = collapse_whitespace(sql);
    loop {
        let stripped = collapse_whitespace(&crate::utils::strip_sql_outer_parens(&s, false));
        if stripped == s {
            return s;
        }
        s = stripped;
    }
}

/// Extract and normalise the expression body from a PostgreSQL CHECK constraint definition.
pub(crate) fn normalize_pg_check_expr(constraint_def: &str) -> String {
    let s = constraint_def.trim();
    let s_lower = s.to_lowercase();

    let s = if let Some(inner_lower) = s_lower.strip_prefix("check (") {
        let inner = &s[7..];
        if inner_lower.ends_with(')') {
            &inner[..inner.len() - 1]
        } else {
            inner
        }
    } else {
        s
    };

    let s = unquote_numeric_cast_literals(s.trim());
    let s = strip_casts(&s);
    let s = strip_numeric_paren_literals(&s);
    let s = strip_all_outer_parens(s.trim());

    let s = collapse_whitespace(&s);
    let s = convert_any_array_to_in(&s);
    convert_in_parens_to_brackets(&s, false)
}

/// Normalise a MySQL CHECK expression into a form the Nautilus schema parser accepts.
///
/// MySQL stores `CHECK_CLAUSE` in `information_schema` with backtick-quoted
/// identifiers (e.g. `` `status` in ('Draft', 'PUBLISHED') ``), redundant outer
/// parentheses, and lowercased SQL keywords. Normalisation strips the backtick
/// quoting, removes outer parentheses, collapses whitespace, and converts SQL
/// `IN (...)` syntax to the Nautilus bracket form `IN [...]`.
pub(crate) fn normalize_mysql_check_expr(expr: &str) -> String {
    let s = unescape_mysql_expression(expr.trim());
    let s = strip_mysql_backtick_quotes(&s);
    let s = strip_all_sql_outer_parens(&s, true);
    let s = collapse_whitespace(&s);
    convert_in_parens_to_brackets(&s, true)
}

/// An expression as `information_schema` reports it on MySQL — a
/// `CHECK_CLAUSE`, or a `COLUMN_DEFAULT` flagged `DEFAULT_GENERATED` — read
/// back as SQL: without the extra layer of escaping and the charset
/// introducers (`concat(_utf8mb4\'a\',…)` -> `concat('a',…)`).
pub(crate) fn unescape_mysql_expression(s: &str) -> String {
    strip_mysql_charset_introducers(&unescape_mysql_check_clause(s))
}

/// Undo the extra layer of backslash escaping MySQL applies to a stored
/// `CHECK_CLAUSE`.
///
/// `information_schema` reports `upper(`code`) like _utf8mb4\'DEV-%\'` — the
/// quotes delimiting the literal are escaped, and so is every backslash inside
/// it. That text is not valid SQL, so a constraint pulled from MySQL could not
/// be pushed back until the escaping is removed.
fn unescape_mysql_check_clause(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\'
            && let Some('\'' | '\\') = chars.peek()
        {
            out.push(chars.next().expect("peeked character"));
            continue;
        }
        out.push(ch);
    }
    out
}

/// Drop the charset introducer MySQL prefixes to every string literal in a
/// stored `CHECK_CLAUSE` (`_utf8mb4'DEV-%'` -> `'DEV-%'`).
///
/// The introducer names the charset the server resolved the literal to, not
/// anything the schema declared, and it stops the expression parser from seeing
/// a string at all — an `IN` list of literals would otherwise never round-trip
/// as an expression.
fn strip_mysql_charset_introducers(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    let mut in_literal = false;

    while i < chars.len() {
        let ch = chars[i];

        if in_literal {
            out.push(ch);
            if ch == '\\' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if ch == '\'' {
                in_literal = false;
            }
            i += 1;
            continue;
        }

        if ch == '_' {
            let mut end = i + 1;
            while end < chars.len() && (chars[end].is_ascii_alphanumeric() || chars[end] == '_') {
                end += 1;
            }
            if end > i + 1 && chars.get(end) == Some(&'\'') {
                i = end;
                continue;
            }
        }

        if ch == '\'' {
            in_literal = true;
        }
        out.push(ch);
        i += 1;
    }

    out
}

/// Strip MySQL backtick-quoted identifiers, keeping the bare identifier name.
///
/// MySQL wraps column and table names in backticks when storing expressions in
/// `information_schema` (e.g. `` `status` `` → `status`). Backtick-quoted names
/// are passed through verbatim without any further escaping because Nautilus
/// schema identifiers are unquoted plain names.
fn strip_mysql_backtick_quotes(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch == '`' {
            for inner in chars.by_ref() {
                if inner == '`' {
                    break;
                }
                result.push(inner);
            }
        } else {
            result.push(ch);
        }
    }
    result
}

/// Normalise a SQLite CHECK expression into a form the Nautilus schema parser accepts.
pub(crate) fn normalize_sqlite_check_expr(expr: &str) -> String {
    let s = strip_all_outer_parens(expr.trim());
    let s = collapse_whitespace(&s);
    convert_in_parens_to_brackets(&s, false)
}

pub(crate) fn normalize_check_expr(s: &str) -> String {
    normalize_provider_check_expr(s, DatabaseProvider::Postgres)
}

pub(crate) fn normalize_provider_check_expr(s: &str, provider: DatabaseProvider) -> String {
    let s = unquote_numeric_cast_literals(s.trim());
    let s = strip_casts(&s);
    let s = strip_numeric_paren_literals(&s);
    let s = strip_all_sql_outer_parens(s.trim(), provider == DatabaseProvider::Mysql);
    let s = collapse_whitespace(&s);
    let s = convert_any_array_to_in(&s);
    let s = convert_in_parens_to_brackets(&s, provider == DatabaseProvider::Mysql);
    canonicalize_check_bool_expr(&s, provider).unwrap_or_else(|| strip_identifier_quotes(&s))
}

pub(super) fn strip_identifier_quotes(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_single = false;
    let mut chars = s.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch == '\'' {
            out.push(ch);
            if in_single && chars.peek() == Some(&'\'') {
                out.push('\'');
                chars.next();
                continue;
            }
            in_single = !in_single;
            continue;
        }

        if !in_single && (ch == '`' || ch == '"') {
            continue;
        }

        out.push(ch);
    }

    out
}

fn canonicalize_check_bool_expr(s: &str, provider: DatabaseProvider) -> Option<String> {
    let tokens = lex_catalog_expr(s, provider, false)?;
    if tokens.is_empty() {
        return Some(String::new());
    }

    nautilus_schema::bool_expr::parse_bool_expr(&tokens, Span::new(0, 0))
        .ok()
        .map(|expr| canonical_bool_expr(&expr))
}

/// Render a parsed predicate with parentheses only where precedence needs them.
///
/// PostgreSQL wraps every operand of `AND` and `OR` in parentheses when it
/// prints a constraint back (`(a >= 0) AND (a <= 9)`), while a schema usually
/// does not, and both nest a chain differently. Chains are flattened, so
/// `a AND (b AND c)` and `(a AND b) AND c` compare equal; an `OR` inside an
/// `AND`, or a chain under `NOT`, keeps its parentheses.
fn canonical_bool_expr(expr: &BoolExpr) -> String {
    match expr {
        BoolExpr::Paren(inner) => canonical_bool_expr(inner),
        BoolExpr::And(..) => canonical_chain(expr, true),
        BoolExpr::Or(..) => canonical_chain(expr, false),
        BoolExpr::Not(inner) => match unparenthesized(inner) {
            chain @ (BoolExpr::And(..) | BoolExpr::Or(..)) => {
                format!("NOT ({})", canonical_bool_expr(chain))
            }
            operand => format!("NOT {}", canonical_bool_expr(operand)),
        },
        BoolExpr::Comparison { .. } | BoolExpr::In { .. } | BoolExpr::Raw(_) => expr.to_string(),
    }
}

fn canonical_chain(expr: &BoolExpr, is_and: bool) -> String {
    let mut operands = Vec::new();
    collect_chain(expr, is_and, &mut operands);
    let separator = if is_and { " AND " } else { " OR " };
    operands
        .into_iter()
        .map(|operand| match operand {
            BoolExpr::Or(..) if is_and => format!("({})", canonical_bool_expr(operand)),
            _ => canonical_bool_expr(operand),
        })
        .collect::<Vec<_>>()
        .join(separator)
}

fn collect_chain<'a>(expr: &'a BoolExpr, is_and: bool, operands: &mut Vec<&'a BoolExpr>) {
    match unparenthesized(expr) {
        BoolExpr::And(left, right) if is_and => {
            collect_chain(left, is_and, operands);
            collect_chain(right, is_and, operands);
        }
        BoolExpr::Or(left, right) if !is_and => {
            collect_chain(left, is_and, operands);
            collect_chain(right, is_and, operands);
        }
        operand => operands.push(operand),
    }
}

fn unparenthesized(expr: &BoolExpr) -> &BoolExpr {
    match expr {
        BoolExpr::Paren(inner) => unparenthesized(inner),
        _ => expr,
    }
}

/// Normalise a generation expression for comparison.
///
/// Databases reformat `GENERATED ALWAYS AS (...)` expressions aggressively:
///   - PostgreSQL adds type casts (`::text`, `::integer`) and extra parens
///   - MySQL lower-cases and may rewrite operator spacing
///   - SQLite preserves the original expression mostly as-is
///
fn normalize_generated_expr(s: &str, provider: DatabaseProvider) -> String {
    let sql = match provider {
        DatabaseProvider::Postgres => strip_casts(&unquote_numeric_cast_literals(s)),
        DatabaseProvider::Mysql => unescape_mysql_expression(s),
        DatabaseProvider::Sqlite => s.to_owned(),
    };
    let sql = strip_all_outer_parens(sql.trim());
    let mut rest = sql.as_str();
    let mut canonical = String::with_capacity(sql.len());
    while let Some(index) = rest.find(['\'', '"', '`']) {
        let prefix = &rest[..index];
        rest = &rest[index..];
        let quote = rest.as_bytes()[0];
        let pg_escape = provider == DatabaseProvider::Postgres
            && quote == b'\''
            && prefix.ends_with(['E', 'e']);
        let mysql_escape = provider == DatabaseProvider::Mysql && quote == b'\'';
        let len = quoted_sql_prefix_len(rest, pg_escape || mysql_escape);
        let token = &rest[..len];
        rest = &rest[len..];
        if (pg_escape || mysql_escape) && token.len() >= 2 && token.ends_with('\'') {
            let prefix = if pg_escape {
                &prefix[..prefix.len() - 1]
            } else {
                prefix
            };
            push_generated_sql(&mut canonical, prefix);
            let value = decode_escaped_literal(&token[1..token.len() - 1]);
            push_canonical_literal(&mut canonical, &value);
        } else {
            push_generated_sql(&mut canonical, prefix);
            if provider == DatabaseProvider::Mysql
                && let Some(name) = token.strip_prefix('`').and_then(|s| s.strip_suffix('`'))
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                canonical.push_str(&name.to_lowercase());
            } else {
                canonical.push_str(token);
            }
        }
    }
    push_generated_sql(&mut canonical, rest);
    canonical
}

pub(crate) fn generated_expressions_match(
    target: &str,
    live: &str,
    provider: DatabaseProvider,
) -> bool {
    let target = normalize_generated_expr(target, provider);
    let live = normalize_generated_expr(live, provider);
    if target == live {
        return true;
    }
    // The catalog parenthesizes subexpressions. Compare their trees, preserving
    // grouping when it changes evaluation. PostgreSQL and the schema parser
    // differ on precedence between comparisons and concatenation.
    if provider != DatabaseProvider::Postgres
        || (target.contains("||") && target.contains(['<', '>']))
    {
        return false;
    }
    let parse = |sql: &str| crate::serializer::parse_catalog_sql_expr(sql, provider);
    parse(&target)
        .zip(parse(&live))
        .is_some_and(|(target, live)| same_expression(&target, &live))
}

fn same_expression(
    left: &nautilus_schema::sql_expr::SqlExpr,
    right: &nautilus_schema::sql_expr::SqlExpr,
) -> bool {
    use nautilus_schema::sql_expr::SqlExpr;

    match (left, right) {
        (SqlExpr::Paren(inner), right) => same_expression(inner, right),
        (left, SqlExpr::Paren(inner)) => same_expression(left, inner),
        (
            SqlExpr::BinaryOp {
                left: lhs,
                op: left_op,
                right: rhs,
            },
            SqlExpr::BinaryOp {
                left: other_lhs,
                op: right_op,
                right: other_rhs,
            },
        ) => {
            left_op == right_op
                && same_expression(lhs, other_lhs)
                && same_expression(rhs, other_rhs)
        }
        (
            SqlExpr::UnaryOp {
                op: left_op,
                operand: lhs,
            },
            SqlExpr::UnaryOp {
                op: right_op,
                operand: rhs,
            },
        ) => left_op == right_op && same_expression(lhs, rhs),
        (
            SqlExpr::FnCall { name, args },
            SqlExpr::FnCall {
                name: other_name,
                args: other_args,
            },
        ) => {
            name == other_name
                && args.len() == other_args.len()
                && args
                    .iter()
                    .zip(other_args)
                    .all(|(left, right)| same_expression(left, right))
        }
        _ => left == right,
    }
}

fn push_generated_sql(sql: &mut String, text: &str) {
    sql.extend(
        text.chars()
            .filter(|c| !c.is_whitespace())
            .flat_map(char::to_lowercase),
    );
}

pub(crate) fn decode_escaped_literal(body: &str) -> String {
    let mut value = String::with_capacity(body.len());
    let mut chars = body.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\'' && chars.next_if_eq(&'\'').is_some() {
            value.push('\'');
        } else if ch == '\\'
            && let Some(escaped) = chars.next()
        {
            match escaped {
                '\\' | '\'' | '"' => value.push(escaped),
                'n' => value.push('\n'),
                'r' => value.push('\r'),
                't' => value.push('\t'),
                other => {
                    value.push('\\');
                    value.push(other);
                }
            }
        } else {
            value.push(ch);
        }
    }
    value
}

fn push_canonical_literal(sql: &mut String, value: &str) {
    sql.push('\'');
    sql.push_str(&value.replace('\'', "''"));
    sql.push('\'');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_backslashes_participate_in_predicate_comparison() {
        for provider in [DatabaseProvider::Postgres, DatabaseProvider::Sqlite] {
            let normalize = |sql| normalize_provider_check_expr(sql, provider);
            assert_ne!(normalize(r"label <> 'C:\x'"), normalize("label <> 'C:x'"));
            assert_ne!(
                normalize(r"label <> 'two\nchars'"),
                normalize("label <> 'two\nchars'")
            );
            assert_eq!(normalize(r"(label <> 'a\')"), normalize(r"label <> 'a\'"));
            assert_eq!(
                normalize(r"label IN ('İn in (x)', 'a\')"),
                normalize(r"label IN ['İn in (x)', 'a\']"),
            );
        }
    }

    #[test]
    fn mysql_check_in_list_preserves_casing() {
        assert_eq!(
            normalize_mysql_check_expr("status IN ('Draft', 'PUBLISHED')"),
            "status IN ['Draft', 'PUBLISHED']"
        );
    }

    #[test]
    fn mysql_check_strips_backtick_quotes() {
        assert_eq!(
            normalize_mysql_check_expr("(`status` in ('Draft', 'PUBLISHED'))"),
            "status IN ['Draft', 'PUBLISHED']"
        );
    }

    #[test]
    fn mysql_check_strips_backtick_quotes_numeric() {
        assert_eq!(
            normalize_mysql_check_expr("(`quantity` > 0)"),
            "quantity > 0"
        );
    }

    #[test]
    fn mysql_check_unescapes_literals_and_drops_charset_introducers() {
        assert_eq!(
            normalize_mysql_check_expr(r"(`status` in (_utf8mb4\'Draft\',_utf8mb4\'PUBLISHED\'))"),
            "status IN ['Draft','PUBLISHED']"
        );
    }

    #[test]
    fn mysql_check_keeps_an_escaped_quote_inside_a_literal() {
        assert_eq!(
            normalize_mysql_check_expr(r"(`code` <> _latin1\'O\\\'Reilly\')"),
            r"code <> 'O\'Reilly'"
        );
    }

    #[test]
    fn mysql_check_keeps_an_unparseable_predicate_executable() {
        assert_eq!(
            normalize_mysql_check_expr(r"(upper(`code`) like _utf8mb4\'DEV-%\')"),
            "upper(code) like 'DEV-%'"
        );
    }

    #[test]
    fn sqlite_check_in_list_preserves_casing() {
        assert_eq!(
            normalize_sqlite_check_expr(r#""Role" IN ('ADMIN', 'User')"#),
            r#""Role" IN ['ADMIN', 'User']"#
        );
    }

    #[test]
    fn pg_check_simple_integer() {
        assert_eq!(
            normalize_pg_check_expr("CHECK ((quantity > 0))"),
            "quantity > 0"
        );
    }

    #[test]
    fn pg_check_numeric_literal_cast() {
        assert_eq!(
            normalize_pg_check_expr("CHECK ((price > (0)::numeric))"),
            "price > 0"
        );
    }

    #[test]
    fn pg_check_gte_numeric() {
        assert_eq!(
            normalize_pg_check_expr("CHECK ((stock >= (0)::numeric))"),
            "stock >= 0"
        );
    }

    #[test]
    fn pg_check_no_cast() {
        assert_eq!(
            normalize_pg_check_expr("CHECK ((total_amount > 0))"),
            "total_amount > 0"
        );
    }

    #[test]
    fn pg_check_in_list_preserves_casing() {
        assert_eq!(
            normalize_pg_check_expr("CHECK ((status IN ('DRAFT', 'PUBLISHED')))"),
            "status IN ['DRAFT', 'PUBLISHED']"
        );
    }

    #[test]
    fn pg_check_any_array_to_in() {
        assert_eq!(
            normalize_pg_check_expr(
                "CHECK ((status = ANY (ARRAY['DRAFT'::character varying, 'PUBLISHED'::character varying])))"
            ),
            "status IN ['DRAFT', 'PUBLISHED']"
        );
    }

    #[test]
    fn pg_check_any_array_no_cast() {
        assert_eq!(
            normalize_pg_check_expr("CHECK ((status = ANY (ARRAY['DRAFT', 'PUBLISHED'])))"),
            "status IN ['DRAFT', 'PUBLISHED']"
        );
    }

    #[test]
    fn pg_check_compound_with_in() {
        assert_eq!(
            normalize_pg_check_expr("CHECK ((price > 0 AND role IN ('ADMIN', 'USER')))"),
            "price > 0 AND role IN ['ADMIN', 'USER']"
        );
    }

    #[test]
    fn normalize_generated_expr_strips_pg_casts() {
        assert_eq!(
            normalize_generated_expr(
                "(first_name || (' '::text) || last_name)",
                DatabaseProvider::Postgres
            ),
            "first_name||(' ')||last_name"
        );
    }

    #[test]
    fn normalize_generated_expr_strips_outer_parens() {
        assert_eq!(
            normalize_generated_expr("((price * quantity))", DatabaseProvider::Postgres),
            "price*quantity"
        );
    }

    #[test]
    fn postgres_generated_expressions_compare_their_grouping() {
        let provider = DatabaseProvider::Postgres;
        for (target, live) in [
            (
                "first_name || ' ' || last_name",
                "((first_name || ' '::text) || last_name)",
            ),
            ("a * -1", "(a * '-1'::integer)"),
            ("a + b * 2", "(a + (b * 2))"),
            ("- -a", "(- (- a))"),
            ("abs(a * -1)", "abs((a * '-1'::integer))"),
        ] {
            assert!(
                generated_expressions_match(target, live, provider),
                "{target} vs {live}"
            );
        }
        for (target, live) in [
            ("a - (b - c)", "((a - b) - c)"),
            ("(a + b) * 2", "(a + (b * 2))"),
            (
                "first_name || ' ' || last_name",
                "((first_name || '_'::text) || last_name)",
            ),
        ] {
            assert!(
                !generated_expressions_match(target, live, provider),
                "{target} vs {live}"
            );
        }
    }

    #[test]
    fn computed_literal_spellings_compare_by_value() {
        for (provider, catalog, declared) in [
            (
                DatabaseProvider::Postgres,
                r"('C:\dir'::text || 'Suffix'::text)",
                r"E'C:\\dir' || 'Suffix'",
            ),
            (
                DatabaseProvider::Mysql,
                r"concat(convert(unhex(_utf8mb4\'433a5c646972\') using utf8mb4),_utf8mb4\'Suffix\')",
                "CONCAT(CONVERT(UNHEX('433a5c646972') USING utf8mb4), 'Suffix')",
            ),
        ] {
            assert_eq!(
                normalize_generated_expr(catalog, provider),
                normalize_generated_expr(declared, provider)
            );
            assert_ne!(
                normalize_generated_expr(catalog, provider),
                normalize_generated_expr(&declared.replace("Suffix", "suffix"), provider)
            );
        }
    }

    #[test]
    fn normalize_check_expr_sql_and_bracket_forms_match() {
        assert_eq!(
            normalize_check_expr("status IN ('Draft', 'PUBLISHED')"),
            normalize_check_expr("status IN ['Draft', 'PUBLISHED']")
        );
    }

    #[test]
    fn normalize_check_expr_preserves_string_literal_casing() {
        assert_ne!(
            normalize_check_expr("status IN ('Draft', 'PUBLISHED')"),
            normalize_check_expr("status IN ('draft', 'PUBLISHED')")
        );
    }

    /// What the diff compares for a constraint read back from PostgreSQL.
    fn pg_comparison_form(constraint_def: &str) -> String {
        normalize_check_expr(&normalize_pg_check_expr(constraint_def))
    }

    #[test]
    fn pg_check_compound_matches_the_schema_without_parentheses() {
        assert_eq!(
            pg_comparison_form("CHECK (((small >= 1) AND (small <= 10)))"),
            normalize_check_expr("small >= 1 AND small <= 10")
        );
        assert_eq!(
            pg_comparison_form("CHECK (((a > 0) OR (b > 0) OR (c > 0)))"),
            normalize_check_expr("a > 0 OR b > 0 OR c > 0")
        );
    }

    #[test]
    fn pg_check_quoted_numeric_literals_match_bare_numbers() {
        for (live, schema) in [
            ("CHECK ((big <= '4294967295'::bigint))", "big <= 4294967295"),
            (
                "CHECK (((amount >= (0)::numeric) AND (amount <= '18446744073709551615'::numeric)))",
                "amount >= 0 AND amount <= 18446744073709551615",
            ),
            ("CHECK ((delta > '-5'::integer))", "delta > -5"),
            ("CHECK ((ratio < '0.5'::double precision))", "ratio < 0.5"),
        ] {
            assert_eq!(
                pg_comparison_form(live),
                normalize_check_expr(schema),
                "{live}"
            );
        }
    }

    #[test]
    fn a_quoted_literal_without_a_numeric_cast_stays_a_string() {
        assert_eq!(
            normalize_check_expr("code <> '42'::text"),
            normalize_check_expr("code <> '42'")
        );
        assert_ne!(
            normalize_check_expr("code <> '42'"),
            normalize_check_expr("code <> 42")
        );
        assert_eq!(
            unquote_numeric_cast_literals("label <> 'O''Reilly' AND n < '7'::int8"),
            "label <> 'O''Reilly' AND n < 7::int8"
        );
    }

    #[test]
    fn check_chains_compare_equal_however_they_nest() {
        assert_eq!(
            normalize_check_expr("a > 0 AND (b > 0 AND c > 0)"),
            normalize_check_expr("(a > 0 AND b > 0) AND c > 0")
        );
        assert_eq!(
            normalize_check_expr("NOT ((a > 0))"),
            normalize_check_expr("NOT a > 0")
        );
    }

    #[test]
    fn parentheses_that_change_the_meaning_are_kept() {
        let grouped = normalize_check_expr("a > 0 AND (b > 0 OR c > 0)");
        assert_eq!(grouped, "a > 0 AND (b > 0 OR c > 0)");
        assert_ne!(grouped, normalize_check_expr("a > 0 AND b > 0 OR c > 0"));
        assert_eq!(
            normalize_check_expr("NOT (a > 0 AND b > 0)"),
            "NOT (a > 0 AND b > 0)"
        );
    }

    #[test]
    fn normalize_check_expr_strips_mysql_backticks() {
        assert_eq!(
            normalize_check_expr("(`status` in ('Draft', 'PUBLISHED'))"),
            "status IN ['Draft', 'PUBLISHED']"
        );
    }
}
