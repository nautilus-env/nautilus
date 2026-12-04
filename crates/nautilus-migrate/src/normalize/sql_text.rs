//! Rewrites at the level of SQL text.
//!
//! Shared by the provider rules, which read an expression out of a database,
//! and the comparison rules, which reduce two expressions to a common form.

use nautilus_schema::{Lexer, Span, Token, TokenKind};

use super::predicates::decode_escaped_literal;
use crate::{provider::DatabaseProvider, utils::strip_sql_outer_parens};

/// Remove every `::typename` cast suffix.
///
/// PostgreSQL adds them to defaults, CHECK constraints and generated
/// expressions alike; a quoted type name (`::"MyEnum"`) is consumed whole.
pub(crate) fn strip_casts(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(index) = rest.find(['\'', '"', ':']) {
        result.push_str(&rest[..index]);
        match rest.as_bytes()[index] {
            quote @ (b'\'' | b'"') => {
                let escaped = quote == b'\'' && rest[..index].ends_with(['E', 'e']);
                let end = index + quoted_sql_prefix_len(&rest[index..], escaped);
                result.push_str(&rest[index..end]);
                rest = &rest[end..];
            }
            _ if rest[index..].starts_with("::") => {
                let after = &rest[index + 2..];
                let type_end = if after.starts_with('"') {
                    quoted_sql_prefix_len(after, false)
                } else {
                    after
                        .find(|c: char| !c.is_alphanumeric() && c != '_' && c != ' ')
                        .unwrap_or(after.len())
                };
                rest = &after[type_end..];
                if let Some(args) = rest.strip_prefix('(')
                    && let Some((modifier, tail)) = args.split_once(')')
                    && modifier.bytes().any(|byte| byte.is_ascii_digit())
                    && modifier
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || matches!(byte, b',' | b' ' | b'-'))
                {
                    rest = tail;
                }
                while let Some(after_array) = rest.strip_prefix("[]") {
                    rest = after_array;
                }
            }
            _ => {
                result.push(':');
                rest = &rest[index + 1..];
            }
        }
    }
    result.push_str(rest);
    result
}

/// Length of a quoted PostgreSQL literal or identifier at the start of `sql`.
pub(crate) fn quoted_sql_prefix_len(sql: &str, backslash_escapes: bool) -> usize {
    let bytes = sql.as_bytes();
    let quote = bytes[0];
    let mut i = 1;
    while i < bytes.len() {
        if backslash_escapes && bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == quote {
            if bytes.get(i + 1) == Some(&quote) {
                i += 2;
                continue;
            }
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

/// Tokenize catalog expressions without applying Nautilus string escapes to
/// SQL literals. The migration renderer can retain the original spelling of
/// quoted identifiers so it can emit them again as SQL.
pub(crate) fn lex_catalog_expr(
    expr: &str,
    provider: DatabaseProvider,
    keep_identifier_quotes: bool,
) -> Option<Vec<Token>> {
    let mysql = provider == DatabaseProvider::Mysql;
    let mut tokens = Vec::new();
    let mut rest = expr;
    while let Some(index) = rest.find(['\'', '"', '`']) {
        let mut prefix = &rest[..index];
        let start = expr.len() - rest.len() + index;
        rest = &rest[index..];
        let quote = char::from(rest.as_bytes()[0]);
        let pg_escape =
            provider == DatabaseProvider::Postgres && quote == '\'' && prefix.ends_with(['E', 'e']);
        if pg_escape {
            prefix = &prefix[..prefix.len() - 1];
        }
        let escape = quote == '\'' && (pg_escape || mysql);
        let len = quoted_sql_prefix_len(rest, escape);
        let quoted = &rest[..len];
        let body = quoted.strip_prefix(quote)?.strip_suffix(quote)?;
        rest = &rest[len..];
        let kind = if mysql
            && quote == '\''
            && let Some(before) = prefix.strip_suffix("_utf8mb4 X")
        {
            prefix = before;
            TokenKind::String(decode_utf8_hex(body)?)
        } else if mysql
            && quote == '\''
            && let Some(before) = prefix.strip_suffix("convert(unhex(")
            && let Some(after) = rest.strip_prefix(") using utf8mb4)")
        {
            prefix = before;
            rest = after;
            TokenKind::String(decode_utf8_hex(body)?)
        } else if quote == '\'' {
            TokenKind::String(if escape {
                decode_escaped_literal(body)
            } else {
                body.replace("''", "'")
            })
        } else if keep_identifier_quotes {
            TokenKind::Ident(quoted.to_string())
        } else {
            let doubled = format!("{quote}{quote}");
            TokenKind::Ident(body.replace(&doubled, &quote.to_string()))
        };
        push_expression_tokens(prefix, start - index, &mut tokens)?;
        tokens.push(Token::new(kind, Span::new(start, start + len)));
    }
    push_expression_tokens(rest, expr.len() - rest.len(), &mut tokens)?;
    Some(tokens)
}

fn push_expression_tokens(expr: &str, offset: usize, tokens: &mut Vec<Token>) -> Option<()> {
    let mut lexer = Lexer::new(expr);
    loop {
        let token = lexer.next_token().ok()?;
        match token.kind {
            TokenKind::Eof => return Some(()),
            TokenKind::Newline => {}
            kind => tokens.push(Token::new(
                kind,
                Span::new(offset + token.span.start, offset + token.span.end),
            )),
        }
    }
}

pub(crate) fn decode_utf8_hex(hex: &str) -> Option<String> {
    if !hex.is_ascii() || !hex.len().is_multiple_of(2) {
        return None;
    }
    let bytes = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16))
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    String::from_utf8(bytes).ok()
}

/// Numeric type names a quoted literal may be cast to.
const NUMERIC_CAST_TYPES: &[&str] = &[
    "smallint",
    "integer",
    "bigint",
    "int2",
    "int4",
    "int8",
    "numeric",
    "decimal",
    "real",
    "double precision",
    "float4",
    "float8",
];

/// Drop the quotes of a numeric literal that carries a numeric cast.
///
/// PostgreSQL prints a constant it cannot show as a bare `int4` (a negative
/// number, or one beyond 32 bits in a `bigint` or `numeric` comparison) as a
/// quoted literal with a cast: `'4294967295'::bigint`, `'-5'::integer`.
/// Once [`strip_casts`] removes the cast, the quotes would turn the number into
/// a string and the expression would never match the one written in the
/// schema. Run this before [`strip_casts`]; other quoted literals are kept.
pub(crate) fn unquote_numeric_cast_literals(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find('\'') {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + 1..];
        let Some(len) = after_open.find('\'') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let literal = &after_open[..len];
        let after_close = &after_open[len + 1..];
        let is_number = {
            let (mantissa, exponent) = literal
                .split_once(['e', 'E'])
                .map_or((literal, None), |(mantissa, exponent)| {
                    (mantissa, Some(exponent))
                });
            let digits = mantissa.strip_prefix(['-', '+']).unwrap_or(mantissa);
            digits.chars().all(|c| c.is_ascii_digit() || c == '.')
                && digits.chars().filter(|&c| c == '.').count() <= 1
                && digits.chars().any(|c| c.is_ascii_digit())
                && exponent.is_none_or(|exponent| {
                    let digits = exponent.strip_prefix(['-', '+']).unwrap_or(exponent);
                    !digits.is_empty() && digits.bytes().all(|digit| digit.is_ascii_digit())
                })
        };
        let numeric_cast = after_close.strip_prefix("::").is_some_and(|cast| {
            let cast = cast.to_ascii_lowercase();
            NUMERIC_CAST_TYPES.iter().any(|ty| cast.starts_with(ty))
        });
        if is_number && numeric_cast {
            out.push_str(literal);
        } else {
            out.push('\'');
            out.push_str(literal);
            out.push('\'');
        }
        rest = after_close;
    }
    out.push_str(rest);
    out
}

/// Remove parentheses that wrap a single numeric literal.
pub(crate) fn strip_numeric_paren_literals(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch == '(' {
            let mut inner = String::new();
            let mut depth = 1i32;
            for c in chars.by_ref() {
                match c {
                    '(' => {
                        depth += 1;
                        inner.push(c);
                    }
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                        inner.push(c);
                    }
                    _ => inner.push(c),
                }
            }
            let trimmed = inner.trim();
            let is_numeric = !trimmed.is_empty()
                && trimmed
                    .chars()
                    .all(|c| c.is_ascii_digit() || c == '.' || c == '-');
            if is_numeric {
                result.push_str(trimmed);
            } else {
                result.push('(');
                result.push_str(&strip_numeric_paren_literals(&inner));
                result.push(')');
            }
        } else {
            result.push(ch);
        }
    }

    result
}

/// Convert `col = ANY (ARRAY['A', 'B'])` into the Nautilus bracket form.
pub(crate) fn convert_any_array_to_in(s: &str) -> String {
    let lower = s.to_lowercase();
    let marker = "= any (array[";

    let Some(eq_pos) = lower.find(marker) else {
        return s.to_string();
    };

    let field = s[..eq_pos].trim();
    let bracket_start = eq_pos + marker.len();
    let rest = &s[bracket_start..];

    let mut depth = 1i32;
    let mut bracket_end = None;
    for (i, c) in rest.char_indices() {
        match c {
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    bracket_end = Some(i);
                    break;
                }
            }
            _ => {}
        }
    }

    let Some(bclose) = bracket_end else {
        return s.to_string();
    };

    let items = &rest[..bclose];
    let after_array = rest[bclose + 1..].trim_start();
    let after_paren = after_array.strip_prefix(')').unwrap_or(after_array);

    if after_paren.is_empty() {
        format!("{} IN [{}]", field, items)
    } else {
        format!("{} IN [{}] {}", field, items, after_paren.trim_start())
    }
}

/// Convert all SQL `col IN (...)` occurrences into Nautilus `col IN [...]`.
pub(crate) fn convert_in_parens_to_brackets(s: &str, mysql_escapes: bool) -> String {
    rewrite_in_lists(s, true, mysql_escapes)
}

/// Translate introspected lists back to SQL when the predicate stays opaque.
pub(crate) fn restore_sql_in_lists(s: &str, mysql_escapes: bool) -> String {
    rewrite_in_lists(s, false, mysql_escapes)
}

fn rewrite_in_lists(s: &str, to_brackets: bool, mysql_escapes: bool) -> String {
    let (open, close, new_open, new_close) = if to_brackets {
        (b'(', b')', '[', ']')
    } else {
        (b'[', b']', '(', ')')
    };
    let marker = [b' ', b'I', b'N', b' ', open];
    let mut result = String::with_capacity(s.len());
    let mut pos = 0;
    let mut depth = 0;

    while pos < s.len() {
        let rest = &s[pos..];
        let first = rest.as_bytes()[0];
        if matches!(first, b'\'' | b'"' | b'`') {
            let escape = first == b'\'' && (mysql_escapes || s[..pos].ends_with(['E', 'e']));
            let len = quoted_sql_prefix_len(rest, escape);
            result.push_str(&rest[..len]);
            pos += len;
            continue;
        }

        if depth == 0
            && rest
                .as_bytes()
                .get(..marker.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(&marker))
        {
            result.push_str(" IN ");
            result.push(new_open);
            depth = 1;
            pos += marker.len();
            continue;
        }

        let ch = rest.chars().next().expect("nonempty SQL fragment");
        if depth != 0 && first == close {
            depth -= 1;
            result.push(if depth == 0 { new_close } else { ch });
        } else {
            if depth != 0 && first == open {
                depth += 1;
            }
            result.push(ch);
        }
        pos += ch.len_utf8();
    }

    if depth == 0 { result } else { s.to_string() }
}

/// Strip every balanced layer of outer parentheses, not just the outermost one.
pub(crate) fn strip_all_outer_parens(s: &str) -> String {
    strip_all_sql_outer_parens(s, false)
}

pub(super) fn strip_all_sql_outer_parens(s: &str, mysql_escapes: bool) -> String {
    let mut s = s.to_string();
    loop {
        let stripped = strip_sql_outer_parens(&s, mysql_escapes);
        if stripped == s {
            return s;
        }
        s = stripped;
    }
}

/// Collapse every run of whitespace to a single space, and trim the ends.
pub(crate) fn collapse_whitespace(s: &str) -> String {
    fn push_unquoted(target: &mut String, text: &str) {
        for ch in text.chars() {
            if !ch.is_whitespace() {
                target.push(ch);
            } else if !target.ends_with(' ') {
                target.push(' ');
            }
        }
    }

    let mut rest = s.trim();
    let mut result = String::with_capacity(rest.len());
    while let Some(index) = rest.find(['\'', '"']) {
        let escaped = rest.as_bytes()[index] == b'\'' && rest[..index].ends_with(['E', 'e']);
        push_unquoted(&mut result, &rest[..index]);
        rest = &rest[index..];
        let len = quoted_sql_prefix_len(rest, escaped);
        result.push_str(&rest[..len]);
        rest = &rest[len..];
    }
    push_unquoted(&mut result, rest);
    result
}
