//! Clause fragments every dialect writes the same way and that bind nothing.
//!
//! They write identifiers and keywords only, so they need the SQL buffer and
//! the dialect's quote character, not its render context or expression
//! renderer: that is what lets them be functions rather than macros.

use nautilus_core::{
    ColumnMarker, ColumnRef, Error, Insert, OrderBy, OrderDir, PartitionWindow, Result, Select,
    SelectItem,
};

use crate::ident::{
    WINDOW_ROW_NUMBER_ALIAS, WINDOW_SUBQUERY_ALIAS, push_column_alias, push_column_reference,
    push_qualified_identifier, push_quoted_identifier, push_u32, push_u64,
};

/// How a dialect writes the rows of an INSERT that leaves every column to its
/// default.
#[derive(Clone, Copy)]
pub(crate) enum DefaultsOnlyRows {
    /// `DEFAULT VALUES`, one row per statement (PostgreSQL, SQLite).
    DefaultValues,
    /// `() VALUES (), ...`, any number of rows (MySQL).
    EmptyRows,
}

/// Append the rows of an INSERT with no columns.
pub(crate) fn push_defaults_only_rows(sql: &mut String, rows: usize, style: DefaultsOnlyRows) {
    match style {
        DefaultsOnlyRows::DefaultValues => sql.push_str(" DEFAULT VALUES"),
        DefaultsOnlyRows::EmptyRows => {
            sql.push_str(" () VALUES ");
            for row in 0..rows {
                if row > 0 {
                    sql.push_str(", ");
                }
                sql.push_str("()");
            }
        }
    }
}

/// The opening words of an INSERT on a dialect that writes a skipped
/// duplicate in its conflict clause.
pub(crate) fn insert_into(_insert: &Insert) -> &'static str {
    "INSERT INTO "
}

/// Reject a SELECT that reads from a function: only PostgreSQL calls one in
/// `FROM`.
pub(crate) fn check_no_function_source(
    select: &nautilus_core::Select,
    dialect: &str,
) -> Result<()> {
    match &select.source {
        Some(source) => Err(Error::InvalidQuery(format!(
            "{dialect} cannot read rows from the function '{}'",
            source.name
        ))),
        None => Ok(()),
    }
}

/// Reject an INSERT that `DEFAULT VALUES` cannot write: it inserts exactly
/// one row, and SQLite takes no conflict clause after it.
pub(crate) fn check_defaults_only_insert(
    insert: &Insert,
    dialect: &str,
    allows_conflict_clause: bool,
) -> Result<()> {
    if !insert.columns.is_empty() {
        return Ok(());
    }
    if insert.values.len() != 1 {
        return Err(Error::InvalidQuery(format!(
            "{dialect} inserts one row of DEFAULT VALUES per statement, not {}",
            insert.values.len()
        )));
    }
    if insert.on_conflict.is_some() && !allows_conflict_clause {
        return Err(Error::InvalidQuery(format!(
            "{dialect} takes no conflict clause after DEFAULT VALUES"
        )));
    }
    Ok(())
}

/// Append `table.column AS table__column`, the projection of a plain column.
pub(crate) fn push_aliased_column(sql: &mut String, col: &ColumnMarker, quote: char) {
    push_qualified_identifier(sql, &col.table, &col.name, quote);
    sql.push_str(" AS ");
    push_column_alias(sql, col, quote);
}

/// Append the unqualified names of `columns`, comma-separated.
pub(crate) fn push_column_names(sql: &mut String, columns: &[ColumnMarker], quote: char) {
    for (i, col) in columns.iter().enumerate() {
        if i > 0 {
            sql.push_str(", ");
        }
        push_quoted_identifier(sql, &col.name, quote);
    }
}

/// Append column references, comma-separated.
pub(crate) fn push_column_references(sql: &mut String, columns: &[ColumnRef], quote: char) {
    for (i, column) in columns.iter().enumerate() {
        if i > 0 {
            sql.push_str(", ");
        }
        push_column_reference(sql, column, quote);
    }
}

/// Append `DISTINCT ON (...) ` when the dialect has it, or `DISTINCT `, when
/// the select deduplicates at all.
pub(crate) fn push_distinct(
    sql: &mut String,
    distinct: &[ColumnRef],
    distinct_on: bool,
    quote: char,
) {
    if distinct.is_empty() {
        return;
    }
    if distinct_on {
        sql.push_str("DISTINCT ON (");
        push_column_references(sql, distinct, quote);
        sql.push_str(") ");
    } else {
        sql.push_str("DISTINCT ");
    }
}

/// Append ` GROUP BY table.column, ...` when `group_by` is non-empty.
pub(crate) fn push_group_by(sql: &mut String, group_by: &[ColumnMarker], quote: char) {
    if group_by.is_empty() {
        return;
    }
    sql.push_str(" GROUP BY ");
    for (i, col) in group_by.iter().enumerate() {
        if i > 0 {
            sql.push_str(", ");
        }
        push_qualified_identifier(sql, &col.table, &col.name, quote);
    }
}

/// Append ` ASC` or ` DESC`.
pub(crate) fn push_direction(sql: &mut String, dir: OrderDir) {
    match dir {
        OrderDir::Asc => sql.push_str(" ASC"),
        OrderDir::Desc => sql.push_str(" DESC"),
    }
}

/// Append one column entry of an `ORDER BY` list.
pub(crate) fn push_column_order(sql: &mut String, order: &OrderBy, quote: char) {
    push_column_reference(sql, &order.column, quote);
    push_direction(sql, order.direction);
}

/// Append ` RETURNING table.column AS table__column, ...` when `returning` is
/// non-empty.
pub(crate) fn push_returning(sql: &mut String, returning: &[ColumnMarker], quote: char) {
    if returning.is_empty() {
        return;
    }
    sql.push_str(" RETURNING ");
    for (i, col) in returning.iter().enumerate() {
        if i > 0 {
            sql.push_str(", ");
        }
        push_aliased_column(sql, col, quote);
    }
}

/// Append the statement's `LIMIT`, and the `OFFSET` keyword its caller writes
/// the offset after.
///
/// The limit stays a literal: PostgreSQL would plan a statement with a bound
/// `LIMIT` on every execution, since the generic plan it weighs against the
/// custom one assumes the limit keeps a tenth of the rows, and SQLite only
/// uses a constant limit when it chooses a plan. Page sizes are few, so
/// keeping them in the text costs few statements.
///
/// A negative `take` asks for backward pagination, which the caller serves by
/// reversing the ordering, so only its magnitude reaches the SQL. MySQL and
/// SQLite reject a bare `OFFSET`, so a provider that needs one passes the
/// largest limit it accepts as `offset_limit_sentinel`; an empty sentinel
/// writes the `OFFSET` alone.
pub(crate) fn push_limit_offset_keywords(
    sql: &mut String,
    take: Option<i32>,
    skip: Option<u32>,
    offset_limit_sentinel: &str,
) {
    if let Some(take) = take {
        sql.push_str(" LIMIT ");
        push_u32(sql, take.unsigned_abs());
    } else if skip.is_some() && !offset_limit_sentinel.is_empty() {
        sql.push_str(" LIMIT ");
        sql.push_str(offset_limit_sentinel);
    }

    if skip.is_some() {
        sql.push_str(" OFFSET ");
    }
}

/// Render the outer projection of a partition-window subquery: the inner select
/// list referenced by alias, so the row-number column stays internal and the
/// result keeps exactly the columns an unwindowed render would return.
pub(crate) fn push_window_projection(sql: &mut String, select: &Select, quote: char) {
    let items = select
        .items
        .iter()
        .chain(select.joins.iter().flat_map(|join| join.items.iter()));
    let mut first = true;
    for item in items {
        if !first {
            sql.push_str(", ");
        }
        first = false;
        match item {
            SelectItem::Column(col) => push_column_alias(sql, col, quote),
            SelectItem::Computed { alias, .. } => push_quoted_identifier(sql, alias, quote),
        }
    }
    if first {
        sql.push('*');
    }
}

/// Close a partition-window subquery and keep the rows whose number falls in
/// `(skip, skip + take]`, in partition order.
pub(crate) fn push_window_bounds(sql: &mut String, window: &PartitionWindow, quote: char) {
    sql.push_str(") AS ");
    push_quoted_identifier(sql, WINDOW_SUBQUERY_ALIAS, quote);

    let mut first_bound = true;
    if window.skip > 0 {
        sql.push_str(" WHERE ");
        first_bound = false;
        push_quoted_identifier(sql, WINDOW_ROW_NUMBER_ALIAS, quote);
        sql.push_str(" > ");
        push_u32(sql, window.skip);
    }
    if let Some(take) = window.take {
        sql.push_str(if first_bound { " WHERE " } else { " AND " });
        push_quoted_identifier(sql, WINDOW_ROW_NUMBER_ALIAS, quote);
        sql.push_str(" <= ");
        push_u64(sql, u64::from(window.skip) + u64::from(take));
    }

    sql.push_str(" ORDER BY ");
    push_quoted_identifier(sql, WINDOW_ROW_NUMBER_ALIAS, quote);
    sql.push_str(" ASC");
}
