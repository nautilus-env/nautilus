use super::snapshot::{create_table_sql_from_live, foreign_key_definition};
use super::{ChangeReverser, cannot_reverse, missing_snapshot};
use crate::ddl::DatabaseProvider;
use crate::plan::ReversalPlan;
use nautilus_core::TableName;

impl ChangeReverser<'_> {
    pub(super) fn reverse_new_table(&self, table: &TableName) -> ReversalPlan {
        vec![
            self.strategy
                .drop_table_sql(table, self.provider == DatabaseProvider::Postgres),
        ]
        .into()
    }

    pub(super) fn reverse_dropped_table(&self, table: &TableName) -> ReversalPlan {
        let Some(live_table) = self.live.tables.get(table) else {
            return missing_snapshot(format!("table {} was dropped", table));
        };
        let statements = create_table_sql_from_live(live_table, self.live, self.provider);
        let mut plan = ReversalPlan::from(statements);
        if self.provider != DatabaseProvider::Sqlite {
            plan = plan.with_deferred_foreign_keys(live_table.foreign_keys.iter().map(|fk| {
                format!(
                    "ALTER TABLE {} ADD {}",
                    self.quote_table(table),
                    foreign_key_definition(fk, self.provider)
                )
            }));
        }
        plan
    }

    pub(super) fn reverse_primary_key_change(&self, table: &TableName) -> ReversalPlan {
        let Some(live_table) = self.live.tables.get(table) else {
            return cannot_reverse(format!("PRIMARY KEY change on {}: no live snapshot", table));
        };
        if live_table.primary_key.is_empty() {
            return cannot_reverse(format!("PRIMARY KEY change on {}: no live PK info", table));
        }

        let pk_cols = self.quote_all(&live_table.primary_key);
        match self.provider {
            DatabaseProvider::Postgres => vec![
                self.strategy
                    .drop_constraint_sql(table, &format!("{}_pkey", table.name)),
                format!(
                    "ALTER TABLE {} ADD PRIMARY KEY ({})",
                    self.quote_table(table),
                    pk_cols
                ),
            ]
            .into(),
            DatabaseProvider::Mysql => vec![format!(
                "ALTER TABLE {} DROP PRIMARY KEY, ADD PRIMARY KEY ({})",
                self.quote_table(table),
                pk_cols,
            )]
            .into(),
            DatabaseProvider::Sqlite => cannot_reverse(format!(
                "PRIMARY KEY change on {} (SQLite requires table rebuild)",
                table
            )),
        }
    }
}
