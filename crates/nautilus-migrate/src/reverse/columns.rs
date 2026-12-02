use super::{ChangeReverser, cannot_reverse, missing_snapshot};
use crate::ddl::{DatabaseProvider, generated_column_clause};
use crate::plan::ReversalPlan;
use crate::provider::column_check_constraint_name;
use nautilus_core::TableName;

impl ChangeReverser<'_> {
    pub(super) fn reverse_added_column(&self, table: &TableName, column: &str) -> ReversalPlan {
        match self.provider {
            DatabaseProvider::Postgres | DatabaseProvider::Mysql => {
                vec![self.strategy.drop_column_sql(table, column)].into()
            }
            DatabaseProvider::Sqlite => {
                cannot_reverse(format!("ADD COLUMN on SQLite: {}.{}", table, column))
            }
        }
    }

    /// Restore the column definition and its named CHECK from the live snapshot.
    pub(super) fn reverse_dropped_column(&self, table: &TableName, column: &str) -> ReversalPlan {
        let missing = || missing_snapshot(format!("column {}.{} was dropped", table, column));
        let Some(live_column) = self
            .live
            .tables
            .get(table)
            .and_then(|live_table| live_table.columns.iter().find(|c| c.name == column))
        else {
            return missing();
        };

        match self.provider {
            DatabaseProvider::Postgres | DatabaseProvider::Mysql => {
                let not_null = if live_column.nullable {
                    ""
                } else {
                    " NOT NULL"
                };
                let column_definition = if let Some(expr) = &live_column.generated_expr {
                    let Some(kind) = live_column.computed_kind else {
                        return missing_snapshot(format!("storage kind of {}.{}", table, column));
                    };
                    let generated = generated_column_clause(self.provider, expr, kind);
                    format!("{} {generated}{not_null}", live_column.col_type)
                } else {
                    let default_clause = live_column
                        .default_value
                        .as_deref()
                        .map(|default| format!(" DEFAULT {}", default))
                        .unwrap_or_default();
                    format!(
                        "{}{not_null}{default_clause}",
                        live_column.col_type.to_uppercase()
                    )
                };

                let mut statements = vec![format!(
                    "ALTER TABLE {} ADD COLUMN {} {}",
                    self.quote_table(table),
                    self.quote(column),
                    column_definition,
                )];
                if let Some(expr) = &live_column.check_expr {
                    let name = column_check_constraint_name(&table.name, column);
                    let sql_expr = crate::utils::schema_bool_expr_to_sql(expr);
                    statements.push(
                        self.strategy
                            .add_check_constraint_sql(table, &name, &sql_expr),
                    );
                }
                statements.into()
            }
            DatabaseProvider::Sqlite => {
                cannot_reverse(format!("dropped column on SQLite: {}.{}", table, column))
            }
        }
    }

    /// Restore the column's `AUTO_INCREMENT` state as the live snapshot recorded
    /// it, by restating the definition MySQL had before the change.
    pub(super) fn reverse_auto_increment_change(
        &self,
        table: &TableName,
        column: &str,
    ) -> ReversalPlan {
        if self.provider != DatabaseProvider::Mysql {
            return cannot_reverse(format!("AUTO_INCREMENT change: {}.{}", table, column));
        }

        let Some(live_column) = self
            .live
            .tables
            .get(table)
            .and_then(|live_table| live_table.columns.iter().find(|c| c.name == column))
        else {
            return missing_snapshot(format!("AUTO_INCREMENT change on {}.{}", table, column));
        };

        let not_null = if live_column.nullable {
            ""
        } else {
            " NOT NULL"
        };
        let auto_increment = if live_column.auto_increment {
            " AUTO_INCREMENT"
        } else {
            ""
        };

        vec![format!(
            "ALTER TABLE {} MODIFY COLUMN {} {}{}{}",
            self.quote_table(table),
            self.quote(column),
            live_column.col_type.to_uppercase(),
            not_null,
            auto_increment,
        )]
        .into()
    }

    pub(super) fn reverse_type_change(
        &self,
        table: &TableName,
        column: &str,
        from: &str,
    ) -> ReversalPlan {
        self.strategy
            .reverse_column_type_sql(table, column, from)
            .map(ReversalPlan::from)
            .unwrap_or_else(|| {
                cannot_reverse(format!(
                    "TYPE change on {}.{} (was {})",
                    table, column, from
                ))
            })
    }

    pub(super) fn reverse_nullability_change(
        &self,
        table: &TableName,
        column: &str,
        now_required: bool,
    ) -> ReversalPlan {
        self.strategy
            .reverse_nullability_change_sql(table, column, now_required)
            .map(ReversalPlan::from)
            .unwrap_or_else(|| cannot_reverse(format!("nullability change: {}.{}", table, column)))
    }

    pub(super) fn reverse_default_change(
        &self,
        table: &TableName,
        column: &str,
        from: Option<&str>,
    ) -> ReversalPlan {
        self.strategy
            .reverse_default_change_sql(table, column, from)
            .map(ReversalPlan::from)
            .unwrap_or_else(|| cannot_reverse(format!("DEFAULT change: {}.{}", table, column)))
    }
}
