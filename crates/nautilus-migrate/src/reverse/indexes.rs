use super::ChangeReverser;
use super::snapshot::{create_index_sql_from_live, replace_index_sql_from_live};
use crate::ddl::DatabaseProvider;
use crate::plan::ReversalPlan;
use crate::provider::CreateIndex;
use crate::utils::default_index_name;
use nautilus_core::TableName;
use nautilus_schema::ir::IndexKind;

impl ChangeReverser<'_> {
    pub(super) fn reverse_index_added(
        &self,
        table: &TableName,
        columns: &[String],
        unique: bool,
        index_name: Option<&str>,
    ) -> ReversalPlan {
        let index_name = index_name
            .map(|name| name.to_string())
            .unwrap_or_else(|| default_index_name(self.provider, &table.name, columns));
        if self.provider == DatabaseProvider::Mysql
            && !unique
            && let Some(replaced) = self.live.tables.get(table).and_then(|live| {
                live.indexes
                    .iter()
                    .find(|index| !index.unique && index.name == index_name)
            })
        {
            return vec![replace_index_sql_from_live(table, replaced, self.provider)].into();
        }
        vec![self.strategy.drop_index_sql(table, &index_name)].into()
    }

    pub(super) fn reverse_index_dropped(
        &self,
        table: &TableName,
        columns: &[String],
        unique: bool,
        index_name: &str,
    ) -> ReversalPlan {
        if let Some(constraint) = self.live.unique_constraint_name(table, index_name) {
            return vec![
                self.strategy
                    .add_unique_constraint_sql(table, constraint, columns),
            ]
            .into();
        }
        if let Some(live_index) = self
            .live
            .tables
            .get(table)
            .and_then(|t| t.indexes.iter().find(|i| i.name == *index_name))
        {
            if self.provider == DatabaseProvider::Sqlite
                && index_name.starts_with("sqlite_autoindex_")
            {
                let mut index = live_index.clone();
                let base = format!("restored_{index_name}");
                index.name = base.clone();
                let occupied = |name: &str| {
                    self.live
                        .tables
                        .keys()
                        .chain(self.live.views.keys())
                        .any(|table| table.name.eq_ignore_ascii_case(name))
                        || self
                            .live
                            .tables
                            .values()
                            .flat_map(|table| &table.indexes)
                            .any(|index| index.name.eq_ignore_ascii_case(name))
                };
                for suffix in 1.. {
                    if !occupied(&index.name) {
                        break;
                    }
                    index.name = format!("{base}_{suffix}");
                }
                return vec![create_index_sql_from_live(table, &index, self.provider)].into();
            }
            return vec![create_index_sql_from_live(table, live_index, self.provider)].into();
        }

        vec![self.strategy.create_index_sql(CreateIndex {
            table,
            name: index_name,
            columns,
            orders: &[],
            unique,
            kind: &IndexKind::Default,
            if_not_exists: true,
            predicate: None,
        })]
        .into()
    }
}
