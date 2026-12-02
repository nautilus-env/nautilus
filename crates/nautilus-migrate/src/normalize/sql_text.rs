//! Rewrites at the level of SQL text.
//!
//! Shared by the provider rules, which read an expression out of a database,
//! and the comparison rules, which reduce two expressions to a common form.

use crate::utils::strip_outer_parens;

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
pub(crate) fn convert_in_parens_to_brackets(s: &str) -> String {
    let lower = s.to_lowercase();
    let marker = " in (";

    if !lower.contains(marker) {
        return s.to_string();
    }

    let mut result = String::with_capacity(s.len());
    let mut pos = 0usize;

    while let Some(rel) = lower[pos..].find(marker) {
        let abs = pos + rel;
        result.push_str(&s[pos..abs]);
        result.push_str(" IN [");

        let after_open = abs + marker.len();
        let rest = &s[after_open..];

        let mut depth = 1i32;
        let mut close = rest.len();
        for (i, c) in rest.char_indices() {
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        close = i;
                        break;
                    }
                }
                _ => {}
            }
        }

        result.push_str(&rest[..close]);
        result.push(']');
        pos = after_open + close + 1;
    }

    result.push_str(&s[pos..]);
    result
}

/// Strip every balanced layer of outer parentheses, not just the outermost one.
pub(crate) fn strip_all_outer_parens(s: &str) -> String {
    let mut s = s.to_string();
    loop {
        let stripped = strip_outer_parens(&s);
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
