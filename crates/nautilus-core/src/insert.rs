//! INSERT query AST and builder.

use crate::column::ColumnMarker;
use crate::error::{Error, Result};
use crate::table::TableName;
use crate::update::Assignment;
use crate::value::Value;

/// What an INSERT does when a row collides with a unique constraint.
///
/// Renders as `ON CONFLICT (...) DO UPDATE` / `DO NOTHING` on PostgreSQL and
/// SQLite, and as `ON DUPLICATE KEY UPDATE` on MySQL. MySQL has no conflict
/// target in its syntax and picks the violated key itself, so `target` is only
/// used by the dialects that require it.
///
/// An empty `target` with no `update` is [`OnConflict::skip_duplicates`]: a
/// row that collides with any unique constraint is left out.
#[derive(Debug, Clone, PartialEq)]
pub struct OnConflict {
    /// Columns forming the unique constraint the insert may violate.
    pub target: Vec<ColumnMarker>,
    /// Assignments applied to the conflicting row. Empty means "do nothing".
    pub update: Vec<(ColumnMarker, Assignment)>,
}

impl OnConflict {
    /// Conflict clause that leaves the existing row untouched.
    pub fn do_nothing(target: Vec<ColumnMarker>) -> Self {
        Self {
            target,
            update: Vec::new(),
        }
    }

    /// Conflict clause that overwrites the listed columns on the existing row.
    pub fn do_update(target: Vec<ColumnMarker>, update: Vec<(ColumnMarker, Assignment)>) -> Self {
        Self { target, update }
    }

    /// Conflict clause that leaves out every row colliding with the primary
    /// key or any unique constraint, and inserts the others.
    ///
    /// PostgreSQL and SQLite render it `ON CONFLICT DO NOTHING`, which only
    /// ever catches uniqueness. MySQL renders it `INSERT IGNORE`, which also
    /// turns the other errors of a row into warnings: a string cut to the
    /// column's length, a NOT NULL column written with its type's zero value,
    /// a row dropped for a failing foreign key. A caller there has to read
    /// `SHOW WARNINGS` on the same connection to tell those from duplicates.
    pub fn skip_duplicates() -> Self {
        Self {
            target: Vec::new(),
            update: Vec::new(),
        }
    }

    /// Whether this is [`OnConflict::skip_duplicates`].
    pub fn skips_duplicates(&self) -> bool {
        self.target.is_empty() && self.update.is_empty()
    }
}

/// One cell of an inserted row.
#[derive(Debug, Clone, PartialEq)]
pub enum InsertValue {
    /// A value written to the column; [`Value::Null`] is written as `NULL`.
    Value(Value),
    /// The column's own default, as if the row had left the column out: SQL
    /// `DEFAULT`, which SQLite does not accept inside `VALUES`.
    Default,
}

impl From<Value> for InsertValue {
    fn from(value: Value) -> Self {
        Self::Value(value)
    }
}

/// INSERT query AST node.
#[derive(Debug, Clone, PartialEq)]
pub struct Insert {
    /// Table name.
    pub table: TableName,
    /// Columns to insert into. Empty means every column takes its default, and
    /// then each row is empty too.
    pub columns: Vec<ColumnMarker>,
    /// Rows of values to insert (each inner Vec is one row).
    pub values: Vec<Vec<InsertValue>>,
    /// Conflict-resolution clause. `None` = plain insert, errors on collision.
    pub on_conflict: Option<OnConflict>,
    /// Columns to return (RETURNING clause). Empty = no RETURNING.
    pub returning: Vec<ColumnMarker>,
}

impl Insert {
    /// Creates a new INSERT query builder for the given table.
    pub fn into_table(table: impl Into<TableName>) -> InsertBuilder {
        InsertBuilder {
            table: table.into(),
            columns: Vec::new(),
            values: Vec::new(),
            on_conflict: None,
            returning: Vec::new(),
        }
    }
}

/// Reserved capacities for the `Vec`s maintained by an [`InsertBuilder`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct InsertCapacity {
    /// Expected number of insert columns.
    pub columns: usize,
    /// Expected number of rows to insert.
    pub rows: usize,
    /// Expected number of `RETURNING` columns.
    pub returning: usize,
}

/// Builder for INSERT queries.
#[derive(Debug, Clone)]
pub struct InsertBuilder {
    table: TableName,
    columns: Vec<ColumnMarker>,
    values: Vec<Vec<InsertValue>>,
    on_conflict: Option<OnConflict>,
    returning: Vec<ColumnMarker>,
}

fn insert_row(row: Vec<Value>) -> Vec<InsertValue> {
    row.into_iter().map(InsertValue::Value).collect()
}

impl InsertBuilder {
    /// Reserve capacity for the builder's internal vectors.
    #[must_use]
    pub fn with_capacity(mut self, capacity: InsertCapacity) -> Self {
        self.columns.reserve(capacity.columns);
        self.values.reserve(capacity.rows);
        self.returning.reserve(capacity.returning);
        self
    }

    /// Sets the columns to insert into.
    #[must_use]
    pub fn columns(mut self, columns: Vec<ColumnMarker>) -> Self {
        self.columns = columns;
        self
    }

    /// Adds a column to insert into.
    #[must_use]
    pub fn column(mut self, column: ColumnMarker) -> Self {
        self.columns.push(column);
        self
    }

    /// Adds a row of values to insert.
    ///
    /// Each call adds one row. The number of values must match
    /// the number of columns when `build()` is called.
    #[must_use]
    pub fn values(mut self, row: Vec<Value>) -> Self {
        self.values.push(insert_row(row));
        self
    }

    /// Sets all rows to insert in one call.
    #[must_use]
    pub fn rows(mut self, rows: Vec<Vec<Value>>) -> Self {
        self.values = rows.into_iter().map(insert_row).collect();
        self
    }

    /// Sets all rows to insert in one call, with cells that may leave their
    /// column to its default.
    #[must_use]
    pub fn rows_with_defaults(mut self, rows: Vec<Vec<InsertValue>>) -> Self {
        self.values = rows;
        self
    }

    /// Sets the conflict-resolution clause.
    #[must_use]
    pub fn on_conflict(mut self, on_conflict: OnConflict) -> Self {
        self.on_conflict = Some(on_conflict);
        self
    }

    /// Sets the RETURNING clause columns.
    #[must_use]
    pub fn returning(mut self, columns: Vec<ColumnMarker>) -> Self {
        self.returning = columns;
        self
    }

    /// Builds the final INSERT query.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The table name is empty
    /// - No rows of values are specified
    /// - Any row has a different number of values than columns
    /// - A conflict clause that updates the row has an empty target
    ///
    /// No columns at all is an insert of rows made only of defaults.
    pub fn build(self) -> Result<Insert> {
        if self.table.is_empty() {
            return Err(Error::MissingField("table".to_string()));
        }

        if self.values.is_empty() {
            return Err(Error::MissingField("values".to_string()));
        }

        let col_count = self.columns.len();
        for (i, row) in self.values.iter().enumerate() {
            if row.len() != col_count {
                return Err(Error::InvalidQuery(format!(
                    "row {} has {} values but {} columns were specified",
                    i,
                    row.len(),
                    col_count
                )));
            }
        }

        if let Some(on_conflict) = &self.on_conflict
            && on_conflict.target.is_empty()
            && !on_conflict.update.is_empty()
        {
            return Err(Error::MissingField("on_conflict.target".to_string()));
        }

        Ok(Insert {
            table: self.table,
            columns: self.columns,
            values: self.values,
            on_conflict: self.on_conflict,
            returning: self.returning,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_simple_insert() {
        let insert = Insert::into_table("users")
            .column(ColumnMarker::new("users", "email"))
            .values(vec![Value::String("alice@example.com".to_string())])
            .build()
            .unwrap();

        assert_eq!(insert.table, "users");
        assert_eq!(insert.columns.len(), 1);
        assert_eq!(insert.columns[0].name, "email");
        assert_eq!(insert.values.len(), 1);
        assert!(insert.returning.is_empty());
    }

    #[test]
    fn test_multi_column_insert() {
        let insert = Insert::into_table("users")
            .columns(vec![
                ColumnMarker::new("users", "email"),
                ColumnMarker::new("users", "name"),
            ])
            .values(vec![
                Value::String("alice@example.com".to_string()),
                Value::String("Alice".to_string()),
            ])
            .build()
            .unwrap();

        assert_eq!(insert.columns.len(), 2);
        assert_eq!(insert.values.len(), 1);
        assert_eq!(insert.values[0].len(), 2);
    }

    #[test]
    fn test_batch_insert() {
        let insert = Insert::into_table("users")
            .column(ColumnMarker::new("users", "email"))
            .values(vec![Value::String("alice@example.com".to_string())])
            .values(vec![Value::String("bob@example.com".to_string())])
            .values(vec![Value::String("charlie@example.com".to_string())])
            .build()
            .unwrap();

        assert_eq!(insert.values.len(), 3);
    }

    #[test]
    fn test_insert_with_returning() {
        let insert = Insert::into_table("users")
            .column(ColumnMarker::new("users", "email"))
            .values(vec![Value::String("alice@example.com".to_string())])
            .returning(vec![
                ColumnMarker::new("users", "id"),
                ColumnMarker::new("users", "email"),
            ])
            .build()
            .unwrap();

        assert_eq!(insert.returning.len(), 2);
        assert_eq!(insert.returning[0].name, "id");
        assert_eq!(insert.returning[1].name, "email");
    }

    #[test]
    fn test_on_conflict_update_requires_a_target() {
        let result = Insert::into_table("users")
            .column(ColumnMarker::new("users", "email"))
            .values(vec![Value::String("alice@example.com".to_string())])
            .on_conflict(OnConflict::do_update(
                Vec::new(),
                vec![(
                    ColumnMarker::new("users", "name"),
                    Assignment::Value(Value::String("Alice".to_string())),
                )],
            ))
            .build();

        assert!(matches!(result, Err(Error::MissingField(field)) if field == "on_conflict.target"));
    }

    #[test]
    fn test_skip_duplicates_needs_no_target() {
        let insert = Insert::into_table("users")
            .column(ColumnMarker::new("users", "email"))
            .values(vec![Value::String("alice@example.com".to_string())])
            .on_conflict(OnConflict::skip_duplicates())
            .build()
            .unwrap();

        let on_conflict = insert.on_conflict.expect("conflict clause should be kept");
        assert!(on_conflict.skips_duplicates());
        assert!(
            !OnConflict::do_nothing(vec![ColumnMarker::new("users", "email")]).skips_duplicates()
        );
    }

    #[test]
    fn test_rows_may_leave_cells_to_the_default_or_write_no_column() {
        let insert = Insert::into_table("users")
            .columns(vec![
                ColumnMarker::new("users", "email"),
                ColumnMarker::new("users", "name"),
            ])
            .rows_with_defaults(vec![
                vec![
                    InsertValue::Value(Value::String("a@x".to_string())),
                    InsertValue::Default,
                ],
                vec![InsertValue::Default, Value::String("B".to_string()).into()],
            ])
            .build()
            .unwrap();
        assert_eq!(insert.values[0][1], InsertValue::Default);

        let defaults_only = Insert::into_table("users")
            .rows_with_defaults(vec![vec![], vec![]])
            .build()
            .unwrap();
        assert!(defaults_only.columns.is_empty());
        assert_eq!(defaults_only.values.len(), 2);
    }

    #[test]
    fn test_on_conflict_is_carried_into_the_ast() {
        let insert = Insert::into_table("users")
            .column(ColumnMarker::new("users", "email"))
            .values(vec![Value::String("alice@example.com".to_string())])
            .on_conflict(OnConflict::do_update(
                vec![ColumnMarker::new("users", "email")],
                vec![(
                    ColumnMarker::new("users", "name"),
                    Assignment::Value(Value::String("Alice".to_string())),
                )],
            ))
            .build()
            .unwrap();

        let on_conflict = insert.on_conflict.expect("conflict clause should be kept");
        assert_eq!(on_conflict.target.len(), 1);
        assert_eq!(on_conflict.update.len(), 1);
    }

    #[test]
    fn test_missing_table() {
        let result = Insert::into_table("")
            .column(ColumnMarker::new("users", "email"))
            .values(vec![Value::String("test".to_string())])
            .build();

        assert!(result.is_err());
    }

    #[test]
    fn test_missing_columns() {
        let result = Insert::into_table("users")
            .values(vec![Value::String("test".to_string())])
            .build();

        assert!(result.is_err());
    }

    #[test]
    fn test_missing_values() {
        let result = Insert::into_table("users")
            .column(ColumnMarker::new("users", "email"))
            .build();

        assert!(result.is_err());
    }

    #[test]
    fn test_mismatched_values_count() {
        let result = Insert::into_table("users")
            .columns(vec![
                ColumnMarker::new("users", "email"),
                ColumnMarker::new("users", "name"),
            ])
            .values(vec![Value::String("alice@example.com".to_string())])
            .build();

        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(matches!(err, Error::InvalidQuery(_)));
    }
}
