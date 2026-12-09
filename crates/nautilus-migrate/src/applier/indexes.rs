use super::DiffApplier;
use crate::ddl::DatabaseProvider;
use crate::error::{MigrationError, Result};
use crate::provider::CreateIndex;
use nautilus_core::TableName;

impl DiffApplier<'_> {
    pub(super) fn sql_create_index(&self, index: CreateIndex<'_>) -> Result<Vec<String>> {
        let table = index.table;
        if self.provider == DatabaseProvider::Sqlite
            && self
                .live
                .sqlite_expression_indexes
                .contains(&index.name.to_ascii_lowercase())
        {
            return Err(MigrationError::UnsupportedChange(format!(
                "Index '{}' conflicts with an existing SQLite expression index. Choose a different name or change the expression index in a manual migration.",
                index.name
            )));
        }
        if index.unique
            && let Some(constraint) = self.live.unique_constraint_name(table, index.name)
        {
            return Ok(vec![self.strategy().add_unique_constraint_sql(
                table,
                constraint,
                index.columns,
            )]);
        }
        if self.provider == DatabaseProvider::Mysql
            && !index.unique
            && self.live.tables.get(table).is_some_and(|live| {
                live.indexes
                    .iter()
                    .any(|live| !live.unique && live.name == index.name)
            })
        {
            return Ok(vec![self.strategy().replace_index_sql(index)]);
        }
        Ok(vec![self.strategy().create_index_sql(index)])
    }

    pub(super) fn sql_drop_index(
        &self,
        table: &TableName,
        index_name: &str,
    ) -> Result<Vec<String>> {
        if self.provider == DatabaseProvider::Sqlite && index_name.starts_with("sqlite_autoindex_")
        {
            return self.sqlite_rebuild(table);
        }
        if let Some(constraint) = self.live.unique_constraint_name(table, index_name) {
            return Ok(vec![self.strategy().drop_constraint_sql(table, constraint)]);
        }
        Ok(vec![self.strategy().drop_index_sql(table, index_name)])
    }
}
