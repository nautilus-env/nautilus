//! Conservative comparison when PostgreSQL cannot normalize a declared policy.

use std::borrow::Cow;

use super::sql_text::quoted_sql_prefix_len;

pub(crate) fn same_policy_expression(
    current: &str,
    declared: &str,
    text_columns: &[String],
) -> bool {
    let (Some(current), Some(declared)) = (tokens(current), tokens(declared)) else {
        return false;
    };
    let current: Vec<&str> = current.iter().map(AsRef::as_ref).collect();
    let declared: Vec<&str> = declared.iter().map(AsRef::as_ref).collect();
    let current = strip_group(&current);
    let declared = strip_group(&declared);
    if current == declared {
        return true;
    }

    let (Some(current), Some(declared)) = (boolean_terms(current), boolean_terms(declared)) else {
        return false;
    };
    current.len() == declared.len()
        && current.iter().zip(declared).all(|(&current, declared)| {
            current == declared
                || same_scalar_select(current, declared)
                || same_text_test(current, declared, text_columns)
        })
}

/// Treat a SQL literal and a quoted identifier as single tokens with their
/// original spelling. Leave unfamiliar syntax to the ordinary diff.
fn tokens(mut sql: &str) -> Option<Vec<Cow<'_, str>>> {
    let mut tokens = Vec::new();
    while let Some(&first) = sql.trim_start().as_bytes().first() {
        sql = sql.trim_start();
        let len = match first {
            b'\'' | b'"' => {
                let len = quoted_sql_prefix_len(sql, false);
                let body = sql.get(1..len.checked_sub(1)?)?;
                if sql.as_bytes().get(len - 1) != Some(&first)
                    || body.contains('\\')
                    || (first == b'\''
                        && tokens
                            .last()
                            .is_some_and(|token: &Cow<'_, str>| token.starts_with('\'')))
                {
                    return None;
                }
                len
            }
            b'A'..=b'Z' | b'a'..=b'z' | b'_' | b'0'..=b'9' => {
                let len = sql
                    .bytes()
                    .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
                    .count();
                if matches!(sql.as_bytes().get(len), Some(b'\'' | b'"'))
                    || (first.is_ascii_digit()
                        && (!sql[..len].bytes().all(|byte| byte.is_ascii_digit())
                            || sql.as_bytes().get(len) == Some(&b'.')))
                {
                    return None;
                }
                len
            }
            b':' if sql.starts_with("::") => 2,
            b'=' | b'<' | b'>' | b'!' => sql
                .bytes()
                .take_while(|byte| b"+-*/<>=~!@#%^&|?".contains(byte))
                .count(),
            b'(' | b')' | b'[' | b']' | b',' => 1,
            b'.' if !sql.as_bytes().get(1).is_some_and(u8::is_ascii_digit) => 1,
            _ => return None,
        };
        let (token, rest) = sql.split_at(len);
        tokens.push(
            if first.is_ascii_alphabetic() && token.bytes().any(|b| b.is_ascii_uppercase()) {
                Cow::Owned(token.to_ascii_lowercase())
            } else {
                Cow::Borrowed(token)
            },
        );
        sql = rest;
    }
    Some(tokens)
}

fn strip_group<'a, 'sql>(mut tokens: &'a [&'sql str]) -> &'a [&'sql str] {
    while let ["(", inner @ .., ")"] = tokens {
        let mut depth = 1;
        if inner.iter().any(|token| {
            depth += match *token {
                "(" => 1,
                ")" => -1,
                _ => 0,
            };
            depth == 0
        }) || depth != 1
            || inner.first() == Some(&"select")
        {
            break;
        }
        tokens = inner;
    }
    tokens
}

/// Keep every top-level connective and all internal grouping. Constructs
/// with their own top-level AND or OR, such as BETWEEN, are left alone.
fn boolean_terms<'a, 'sql>(tokens: &'a [&'sql str]) -> Option<Vec<&'a [&'sql str]>> {
    let mut depth = 0;
    let mut start = 0;
    let mut terms = Vec::new();
    for (index, &token) in tokens.iter().enumerate() {
        match token {
            "(" | "[" => depth += 1,
            ")" | "]" => depth -= 1,
            "between" | "case" if depth == 0 => return None,
            "and" | "or" if depth == 0 => {
                terms.push(&tokens[start..index]);
                terms.push(&tokens[index..index + 1]);
                start = index + 1;
            }
            _ => {}
        }
    }
    terms.push(&tokens[start..]);
    (depth == 0).then_some(terms)
}

/// Deparsing adds the inferred result name to a scalar SELECT of a single
/// function call. The name has no effect on a scalar comparison.
fn same_scalar_select(current: &[&str], declared: &[&str]) -> bool {
    let [
        "(",
        "(",
        "select",
        call @ ..,
        "as",
        alias,
        ")",
        ")",
        "=",
        column,
    ] = current
    else {
        return false;
    };
    matches!(call, [name, "(", ")"] | [_, ".", name, "(", ")"] if name == alias)
        && matches!(declared, ["(", "select", wanted @ .., ")", "=", actual]
            if wanted == call && actual == column)
}

/// On a text column, PostgreSQL gives unknown string literals the text type
/// in comparisons and constant IN lists. The deparser prints those casts.
fn same_text_test(current: &[&str], declared: &[&str], text_columns: &[String]) -> bool {
    let Some((&column, rest)) = declared.split_first() else {
        return false;
    };
    if !text_columns
        .iter()
        .any(|name| name == column || nautilus_core::ident::quote_ident(name, '"') == column)
    {
        return false;
    }
    match (current, rest) {
        ([actual, operator, value, "::", "text"], [wanted, expected]) => {
            *actual == column
                && operator == wanted
                && matches!(*operator, "=" | "<>" | "<" | ">" | "<=" | ">=")
                && value == expected
                && value.starts_with('\'')
        }
        (
            [actual, "=", "any", "(", "array", "[", values @ .., "]", ")"],
            ["in", "(", expected @ .., ")"],
        ) if *actual == column && expected.contains(&",") => {
            let values = values.split(|token| *token == ",");
            let expected = expected.split(|token| *token == ",");
            values.clone().count() == expected.clone().count()
                && values.zip(expected).all(|(value, expected)| {
                    matches!((value, expected), ([literal, "::", "text"], [wanted])
                        if literal == wanted && literal.starts_with('\''))
                })
        }
        _ => false,
    }
}
