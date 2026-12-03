//! Expressions carried back from the database: `DEFAULT` clauses, `CHECK`
//! predicates and index predicates.
//!
//! Each arrives as provider SQL naming physical columns, and has to leave as
//! schema source naming logical fields — which means parsing it rather than
//! rewriting the text.

use std::collections::HashMap;

use nautilus_schema::{
    Lexer, Span, Token, TokenKind,
    bool_expr::{BoolExpr, Operand, parse_bool_expr},
    sql_expr::{SqlExpr, parse_sql_expr},
};

use super::escape_schema_string;
use super::types::{
    can_infer_autoincrement, enum_variant_names, matching_named_type, parse_inline_enum_variants,
};
use crate::ddl::is_sqlite_now;
use crate::normalize::predicates::{decode_escaped_literal, unescape_mysql_expression};
use crate::normalize::sql_text::quoted_sql_prefix_len;
use crate::provider::DatabaseProvider;
use crate::utils::{is_one_string_literal, quote_enum_label};

/// Try to produce a `@default(...)` attribute from a raw DEFAULT expression
/// string as returned by the database: a literal or a function the schema
/// names, `dbgenerated("…")` for any other expression. Returns `None` for a
/// `NULL` default and for a sequence on a column `autoincrement()` cannot
/// describe.
pub(super) fn infer_default_attr(
    raw: &str,
    col_type: &str,
    enums: &HashMap<String, Vec<String>>,
) -> Option<String> {
    let raw = raw.trim();
    let t = raw.to_lowercase();
    if t.is_empty() || t == "null" {
        return None;
    }
    let inline_variants = parse_inline_enum_variants(col_type);
    let sql_type = col_type.trim();
    let named_variants = matching_named_type(sql_type, enums).map(|name| &enums[name]);
    if let Some(variants) = inline_variants.as_ref().or(named_variants) {
        let provider = if inline_variants.is_some() {
            DatabaseProvider::Mysql
        } else {
            DatabaseProvider::Postgres
        };
        if let Some(index) = variants.iter().position(|label| {
            raw == quote_enum_label(provider, label)
                || (provider == DatabaseProvider::Postgres
                    && raw == quote_enum_label(DatabaseProvider::Sqlite, label))
        }) {
            return Some(format!("@default({})", enum_variant_names(variants)[index]));
        }
        return Some(database_generated_default(raw));
    }
    if let Some(name) = sql_type
        .strip_suffix("[]")
        .and_then(|base| matching_named_type(base, enums))
    {
        return Some(
            infer_enum_array_default(raw, &enums[name])
                .unwrap_or_else(|| database_generated_default(raw)),
        );
    }

    if t.contains("nextval") || t.contains("autoincrement") {
        if can_infer_autoincrement(col_type) {
            return Some("@default(autoincrement())".to_string());
        }
        return None;
    }

    if t == "true" || t == "false" {
        return Some(format!("@default({})", t));
    }

    // MySQL stores booleans as `tinyint(1)` and reports their default as `1` or
    // `0`. Rendering that verbatim produces `Boolean @default(1)`, which the
    // schema validator rejects as a type mismatch.
    if col_type.trim().eq_ignore_ascii_case("boolean") {
        match t.as_str() {
            "1" => return Some("@default(true)".to_string()),
            "0" => return Some("@default(false)".to_string()),
            _ => {}
        }
    }

    if t.parse::<f64>().is_ok() {
        return Some(format!("@default({})", t));
    }

    // A JSON document has no literal in the schema, so its default is the
    // SQL text the database holds.
    let is_json = matches!(col_type.trim().to_lowercase().as_str(), "json" | "jsonb");
    if is_one_string_literal(raw) && !is_json {
        let inner = &raw[1..raw.len() - 1];
        return Some(format!(
            "@default(\"{}\")",
            escape_schema_string(&unescape_sql_string_literal(inner))
        ));
    }

    if t == "now()" || t.starts_with("current_timestamp") || is_sqlite_now(raw) {
        return Some("@default(now())".to_string());
    }

    if t.contains("uuidv7") {
        return Some("@default(uuidv7())".to_string());
    }

    if t.contains("uuid") || t.contains("newid") {
        return Some("@default(uuid())".to_string());
    }

    // Any other expression is kept as the database reports it, so a later
    // push writes the same default back instead of dropping it.
    Some(database_generated_default(raw))
}

fn database_generated_default(raw: &str) -> String {
    format!("@default(dbgenerated(\"{}\"))", escape_schema_string(raw))
}

fn infer_enum_array_default(raw: &str, labels: &[String]) -> Option<String> {
    let mut rest = raw.strip_prefix("ARRAY[")?.strip_suffix(']')?.trim();
    let names = enum_variant_names(labels);
    let mut defaults = Vec::new();
    while !rest.is_empty() {
        let (index, tail) = labels.iter().enumerate().find_map(|(index, label)| {
            [DatabaseProvider::Sqlite, DatabaseProvider::Postgres]
                .iter()
                .find_map(|provider| {
                    let after = rest
                        .strip_prefix(&quote_enum_label(*provider, label))?
                        .trim_start();
                    (after.is_empty() || after.starts_with(',')).then_some((index, after))
                })
        })?;
        defaults.push(names[index].as_str());
        if tail.is_empty() {
            break;
        }
        rest = tail[1..].trim_start();
    }
    Some(format!("@default([{}])", defaults.join(", ")))
}

/// Undo SQL's doubling of the quote that delimits a string literal.
///
/// `'It''s fine'` reaches the serializer with its body still SQL-escaped, and a
/// schema string uses its own escaping. Writing the body through unchanged
/// doubles the quote again on every `pull` and `push` round trip.
fn unescape_sql_string_literal(body: &str) -> String {
    body.replace("''", "'")
}

pub(super) fn remap_sql_expr_identifiers(
    expr: &str,
    field_map: &HashMap<String, String>,
    provider: DatabaseProvider,
) -> String {
    parse_catalog_sql_expr(expr, provider)
        .map(|parsed| render_sql_expr_with_field_map(&parsed, field_map))
        .unwrap_or_else(|| expr.to_string())
}

/// Render a live CHECK expression (or index predicate) as schema text.
///
/// Predicates the expression language covers are re-rendered with logical field
/// names. Anything else — `IS NULL`, `LIKE`, function calls, typed literals —
/// is emitted as a raw quoted predicate rather than as bare database text: bare
/// text does not reparse, so the pulled schema would be unusable, while the raw
/// form round-trips and still pushes back verbatim.
pub(super) fn remap_bool_expr_identifiers(
    expr: &str,
    field_map: &HashMap<String, String>,
) -> String {
    parse_schema_bool_expr(expr)
        .map(|parsed| render_bool_expr_with_field_map(&parsed, field_map))
        .unwrap_or_else(|| format!("\"{}\"", escape_schema_string(&restore_sql_in_lists(expr))))
}

/// Undo the inspector's `IN (...)` -> `IN [...]` rewrite.
///
/// A raw predicate is pushed back to the database verbatim, so it has to be
/// SQL. The inspector normalises live expressions into the schema dialect
/// before the serializer sees them, and the bracket form is the one piece of
/// that dialect no database accepts.
fn restore_sql_in_lists(expr: &str) -> String {
    let lower = expr.to_lowercase();
    let marker = " in [";
    if !lower.contains(marker) {
        return expr.to_string();
    }

    let mut result = String::with_capacity(expr.len());
    let mut pos = 0usize;

    while let Some(rel) = lower[pos..].find(marker) {
        let abs = pos + rel;
        result.push_str(&expr[pos..abs]);
        result.push_str(" IN (");

        let after_open = abs + marker.len();
        let rest = &expr[after_open..];

        let mut depth = 1i32;
        let mut close = rest.len();
        for (i, c) in rest.char_indices() {
            match c {
                '[' => depth += 1,
                ']' => {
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
        result.push(')');
        pos = (after_open + close + 1).min(expr.len());
    }

    result.push_str(&expr[pos..]);
    result
}

pub(crate) fn parse_catalog_sql_expr(expr: &str, provider: DatabaseProvider) -> Option<SqlExpr> {
    let mysql = provider == DatabaseProvider::Mysql;
    let sql = if mysql {
        std::borrow::Cow::Owned(unescape_mysql_expression(expr))
    } else {
        std::borrow::Cow::Borrowed(expr)
    };
    let mut tokens = Vec::new();
    let mut rest = sql.as_ref();
    while let Some(index) = rest.find(['\'', '"', '`']) {
        let mut prefix = &rest[..index];
        rest = &rest[index..];
        let quote = char::from(rest.as_bytes()[0]);
        let pg_escape =
            provider == DatabaseProvider::Postgres && quote == '\'' && prefix.ends_with(['E', 'e']);
        if pg_escape {
            prefix = &prefix[..prefix.len() - 1];
        }
        let escape = quote == '\'' && (pg_escape || mysql);
        let len = quoted_sql_prefix_len(rest, escape);
        let body = rest[..len].strip_prefix(quote)?.strip_suffix(quote)?;
        rest = &rest[len..];
        let kind = if mysql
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
        } else {
            let doubled = format!("{quote}{quote}");
            TokenKind::Ident(body.replace(&doubled, &quote.to_string()))
        };
        tokens.extend(lex_expression_tokens(prefix).ok()?);
        tokens.push(Token::new(kind, Span::new(0, len)));
    }
    tokens.extend(lex_expression_tokens(rest).ok()?);
    parse_sql_expr(&tokens, Span::new(0, expr.len())).ok()
}

fn decode_utf8_hex(hex: &str) -> Option<String> {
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

fn parse_schema_bool_expr(expr: &str) -> Option<BoolExpr> {
    let tokens = lex_expression_tokens(expr).ok()?;
    // Double quotes delimit identifiers in catalog SQL. The schema lexer
    // treats them as string literals, so preserve the SQL verbatim instead.
    if tokens.iter().any(|token| {
        matches!(&token.kind, TokenKind::String(_)) && expr[token.span.start..].starts_with('"')
    }) {
        return None;
    }
    parse_bool_expr(&tokens, Span::new(0, expr.len())).ok()
}

fn lex_expression_tokens(expr: &str) -> nautilus_schema::Result<Vec<Token>> {
    let mut lexer = Lexer::new(expr);
    let mut tokens = Vec::new();
    loop {
        let token = lexer.next_token()?;
        if matches!(token.kind, TokenKind::Eof) {
            break;
        }
        tokens.push(token);
    }
    Ok(tokens)
}

fn render_sql_expr_with_field_map(expr: &SqlExpr, field_map: &HashMap<String, String>) -> String {
    match expr {
        SqlExpr::Ident(name) => field_map.get(name).cloned().unwrap_or_else(|| name.clone()),
        SqlExpr::Number(n) => n.clone(),
        SqlExpr::StringLit(s) => format!("\"{}\"", escape_schema_string(s)),
        SqlExpr::Bool(b) => b.to_string(),
        SqlExpr::BinaryOp { left, op, right } => format!(
            "{} {} {}",
            render_sql_expr_with_field_map(left, field_map),
            op,
            render_sql_expr_with_field_map(right, field_map)
        ),
        SqlExpr::UnaryOp { op, operand } => {
            format!(
                "{}{}",
                op,
                render_sql_expr_with_field_map(operand, field_map)
            )
        }
        SqlExpr::FnCall { name, args } => format!(
            "{}({})",
            name,
            args.iter()
                .map(|arg| render_sql_expr_with_field_map(arg, field_map))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        SqlExpr::Paren(inner) => format!("({})", render_sql_expr_with_field_map(inner, field_map)),
    }
}

fn render_bool_expr_with_field_map(expr: &BoolExpr, field_map: &HashMap<String, String>) -> String {
    match expr {
        BoolExpr::Comparison { left, op, right } => format!(
            "{} {} {}",
            render_bool_operand_with_field_map(left, field_map, false),
            op,
            render_bool_operand_with_field_map(right, field_map, false)
        ),
        BoolExpr::And(left, right) => format!(
            "{} AND {}",
            render_bool_expr_with_field_map(left, field_map),
            render_bool_expr_with_field_map(right, field_map)
        ),
        BoolExpr::Or(left, right) => format!(
            "{} OR {}",
            render_bool_expr_with_field_map(left, field_map),
            render_bool_expr_with_field_map(right, field_map)
        ),
        BoolExpr::Not(inner) => {
            format!("NOT {}", render_bool_expr_with_field_map(inner, field_map))
        }
        BoolExpr::In { field, values } => format!(
            "{} IN [{}]",
            field_map
                .get(field)
                .cloned()
                .unwrap_or_else(|| field.clone()),
            values
                .iter()
                .map(|value| render_bool_operand_with_field_map(value, field_map, true))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        BoolExpr::Paren(inner) => {
            format!("({})", render_bool_expr_with_field_map(inner, field_map))
        }
        BoolExpr::Raw(_) => expr.to_string(),
    }
}

fn render_bool_operand_with_field_map(
    operand: &Operand,
    field_map: &HashMap<String, String>,
    enum_variant_in_list: bool,
) -> String {
    match operand {
        Operand::Field(name) => field_map.get(name).cloned().unwrap_or_else(|| name.clone()),
        Operand::EnumVariant(variant) if enum_variant_in_list => variant.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computed_expressions_map_catalog_identifiers_and_keep_literal_values() {
        let fields = HashMap::from([("net amount".into(), "amount".into())]);
        assert_eq!(
            remap_sql_expr_identifiers("(`net amount` * 2)", &fields, DatabaseProvider::Mysql),
            "(amount * 2)"
        );
        assert_eq!(
            remap_sql_expr_identifiers(
                r"concat(`net amount`,convert(unhex(_utf8mb4\'433a5c646972\') using utf8mb4))",
                &fields,
                DatabaseProvider::Mysql
            ),
            r#"concat(amount, "C:\\dir")"#
        );
        assert_eq!(
            remap_sql_expr_identifiers(
                r#""net amount" || 'C:\dir'"#,
                &fields,
                DatabaseProvider::Postgres
            ),
            r#"amount || "C:\\dir""#
        );
    }

    #[test]
    fn default_string_unescapes_the_sql_quote() {
        let no_enums: HashMap<String, Vec<String>> = HashMap::new();
        assert_eq!(
            infer_default_attr("'It''s fine'", "text", &no_enums),
            Some("@default(\"It's fine\")".into())
        );
    }

    #[test]
    fn default_string_escapes_a_double_quote_for_the_schema() {
        let no_enums: HashMap<String, Vec<String>> = HashMap::new();
        assert_eq!(
            infer_default_attr(r#"'say "hi"'"#, "text", &no_enums),
            Some(r#"@default("say \"hi\"")"#.into())
        );
    }

    #[test]
    fn default_boolean() {
        let no_enums: HashMap<String, Vec<String>> = HashMap::new();
        assert_eq!(
            infer_default_attr("true", "boolean", &no_enums),
            Some("@default(true)".into())
        );
    }

    #[test]
    fn default_boolean_from_mysql_tinyint() {
        let no_enums = HashMap::new();
        // MySQL reports a boolean default as 1/0; rendering it verbatim would
        // produce `Boolean @default(1)`, which fails schema validation.
        assert_eq!(
            infer_default_attr("1", "boolean", &no_enums),
            Some("@default(true)".into())
        );
        assert_eq!(
            infer_default_attr("0", "boolean", &no_enums),
            Some("@default(false)".into())
        );
    }

    #[test]
    fn numeric_defaults_on_non_boolean_columns_are_untouched() {
        let no_enums = HashMap::new();
        assert_eq!(
            infer_default_attr("1", "integer", &no_enums),
            Some("@default(1)".into())
        );
        assert_eq!(
            infer_default_attr("0", "integer", &no_enums),
            Some("@default(0)".into())
        );
    }

    #[test]
    fn default_number() {
        let no_enums: HashMap<String, Vec<String>> = HashMap::new();
        assert_eq!(
            infer_default_attr("42", "integer", &no_enums),
            Some("@default(42)".into())
        );
    }

    #[test]
    fn default_string() {
        let no_enums: HashMap<String, Vec<String>> = HashMap::new();
        assert_eq!(
            infer_default_attr("'hello'", "text", &no_enums),
            Some("@default(\"hello\")".into())
        );
    }

    #[test]
    fn default_now() {
        let no_enums: HashMap<String, Vec<String>> = HashMap::new();
        for raw in [
            "current_timestamp",
            "CURRENT_TIMESTAMP",
            "replace(strftime('%Y-%m-%dT%H:%M:%f', 'now'), '.000', '')",
        ] {
            assert_eq!(
                infer_default_attr(raw, "timestamp", &no_enums),
                Some("@default(now())".into()),
                "{raw}"
            );
        }
        assert_eq!(
            infer_default_attr(
                "replace(strftime('%Y-%m-%d %H:%M:%f', 'now'), '.000', '')",
                "datetime",
                &no_enums
            ),
            Some(
                "@default(dbgenerated(\"replace(strftime('%Y-%m-%d %H:%M:%f', 'now'), '.000', '')\"))"
                    .into()
            ),
            "another spelling of the time is the user's own expression"
        );
    }

    #[test]
    fn default_uuid() {
        let no_enums: HashMap<String, Vec<String>> = HashMap::new();
        assert_eq!(
            infer_default_attr("gen_random_uuid()", "uuid", &no_enums),
            Some("@default(uuid())".into())
        );
    }

    #[test]
    fn default_uuidv7() {
        let no_enums: HashMap<String, Vec<String>> = HashMap::new();
        assert_eq!(
            infer_default_attr("uuidv7()", "uuid", &no_enums),
            Some("@default(uuidv7())".into())
        );
    }

    #[test]
    fn default_nextval_skipped() {
        let no_enums: HashMap<String, Vec<String>> = HashMap::new();
        assert_eq!(
            infer_default_attr("nextval('seq')", "integer", &no_enums),
            Some("@default(autoincrement())".into())
        );
    }

    #[test]
    fn default_enum_literal() {
        let mut enums: HashMap<String, Vec<String>> = HashMap::new();
        enums.insert(
            "status".to_string(),
            vec!["DRAFT".to_string(), "PUBLISHED".to_string()],
        );
        assert_eq!(
            infer_default_attr("'DRAFT'", "status", &enums),
            Some("@default(DRAFT)".into())
        );
    }

    #[test]
    fn other_expressions_come_back_as_dbgenerated() {
        let no_enums: HashMap<String, Vec<String>> = HashMap::new();
        assert_eq!(
            infer_default_attr(" random() ", "double precision", &no_enums),
            Some(r#"@default(dbgenerated("random()"))"#.into())
        );
        assert_eq!(
            infer_default_attr("concat('a', \"b\\c\")", "text", &no_enums),
            Some(r#"@default(dbgenerated("concat('a', \"b\\c\")"))"#.into())
        );
        assert_eq!(
            infer_default_attr("CURRENT_DATE", "date", &no_enums),
            Some(r#"@default(dbgenerated("CURRENT_DATE"))"#.into())
        );
        for no_default in ["NULL", "null", "  "] {
            assert_eq!(infer_default_attr(no_default, "text", &no_enums), None);
        }
        assert_eq!(
            infer_default_attr("nextval('seq')", "numeric", &no_enums),
            None
        );
    }

    #[test]
    fn default_string_not_confused_with_enum() {
        let no_enums: HashMap<String, Vec<String>> = HashMap::new();
        assert_eq!(
            infer_default_attr("'hello'", "text", &no_enums),
            Some("@default(\"hello\")".into())
        );
    }
}
