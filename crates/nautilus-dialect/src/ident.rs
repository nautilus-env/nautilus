//! Text written straight into a statement rather than bound as a parameter:
//! identifiers, column aliases, JSON path keys, string literals and integers.
//!
//! Quoting itself belongs to `nautilus_core::ident`, which every provider shares;
//! this module adds the shapes only a rendered statement needs.

/// Alias of the row-number column a [`nautilus_core::PartitionWindow`] adds to
/// the inner select. Never projected by the outer query, so callers see the same
/// columns they would without a window.
pub(crate) const WINDOW_ROW_NUMBER_ALIAS: &str = "__nautilus_rn";

/// Alias of the subquery a [`nautilus_core::PartitionWindow`] wraps the select in.
pub(crate) const WINDOW_SUBQUERY_ALIAS: &str = "__nautilus_win";

/// Alias of the child table in the subquery of a relation predicate on a self
/// relation, whose parent table is the child's too.
pub(crate) const RELATED_TABLE_ALIAS: &str = "nautilus__related";

/// Identifier quoting, owned by [`nautilus_core::ident`] so that migrations,
/// introspection and rendered queries all delimit and escape a name the same way.
pub(crate) use nautilus_core::ident::{
    push_qualified_ident as push_qualified_identifier, push_quoted_ident as push_quoted_identifier,
    push_table_name,
};

/// Render a join-safe `table__column` alias directly into the SQL buffer.
pub(crate) fn push_column_alias(
    sql: &mut String,
    column: &nautilus_core::ColumnMarker,
    quote: char,
) {
    nautilus_core::ident::push_quoted_ident_segments(
        sql,
        &[column.table.as_ref(), "__", column.name.as_ref()],
        quote,
    );
}

/// Render a column reference: `table.column` when it is qualified, the bare
/// column otherwise.
pub(crate) fn push_column_reference(
    sql: &mut String,
    column: &nautilus_core::ColumnRef,
    quote: char,
) {
    match column.table() {
        Some(table) => push_qualified_identifier(sql, table, column.name(), quote),
        None => push_quoted_identifier(sql, column.name(), quote),
    }
}

/// Render a PostgreSQL native composite field reference.
pub(crate) fn push_composite_field_reference(
    sql: &mut String,
    table: &str,
    column: &str,
    field: &str,
    quote: char,
) {
    sql.push('(');
    push_qualified_identifier(sql, table, column, quote);
    sql.push(')');
    sql.push('.');
    push_quoted_identifier(sql, field, quote);
}

fn push_json_path_key(sql: &mut String, key: &str) {
    sql.push_str("$.\"");
    for ch in key.chars() {
        match ch {
            '"' | '\\' => {
                sql.push('\\');
                sql.push(ch);
            }
            other => sql.push(other),
        }
    }
    sql.push('"');
}

/// Render a JSON object path literal for a schema-known key, written with the
/// dialect's string literal renderer.
pub(crate) fn push_json_object_path_literal(
    sql: &mut String,
    key: &str,
    push_literal: fn(&mut String, &str),
) {
    let mut path = String::with_capacity(key.len() + 4);
    push_json_path_key(&mut path, key);
    push_literal(sql, &path);
}

/// Render a single-quoted SQL string literal directly into the SQL buffer.
///
/// Only a quote needs escaping on PostgreSQL and SQLite; MySQL goes through
/// [`push_mysql_string_literal`].
pub(crate) fn push_sql_string_literal(sql: &mut String, value: &str) {
    sql.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            sql.push('\'');
        }
        sql.push(ch);
    }
    sql.push('\'');
}

/// Render a string literal that MySQL reads the same way in every `sql_mode`.
///
/// A backslash starts an escape unless `NO_BACKSLASH_ESCAPES` is set, so no
/// quoting of it is right in both modes: a value holding one is written as a
/// hex literal with a character set introducer instead.
pub(crate) fn push_mysql_string_literal(sql: &mut String, value: &str) {
    if !value.contains('\\') {
        push_sql_string_literal(sql, value);
        return;
    }
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    sql.reserve(value.len() * 2 + 12);
    sql.push_str("_utf8mb4 X'");
    for byte in value.bytes() {
        sql.push(char::from(HEX[usize::from(byte >> 4)]));
        sql.push(char::from(HEX[usize::from(byte & 0x0F)]));
    }
    sql.push('\'');
}

/// Append a `u64` value directly into the SQL buffer.
pub(crate) fn push_u64(sql: &mut String, mut value: u64) {
    let mut digits = [0_u8; 20];
    let mut idx = digits.len();

    loop {
        idx -= 1;
        digits[idx] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }

    for digit in &digits[idx..] {
        sql.push(char::from(*digit));
    }
}

/// Append a `u32` value directly into the SQL buffer.
pub(crate) fn push_u32(sql: &mut String, value: u32) {
    push_u64(sql, u64::from(value));
}

/// Append a `usize` value directly into the SQL buffer.
pub(crate) fn push_usize(sql: &mut String, value: usize) {
    push_u64(sql, value as u64);
}
