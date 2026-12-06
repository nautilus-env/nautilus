use super::DiffApplier;
use crate::ddl::DatabaseProvider;
use crate::error::{MigrationError, Result};
use crate::provider::CreateIndex;
use crate::utils::default_index_name;
use nautilus_core::TableName;

impl DiffApplier<'_> {
    pub(super) fn sql_create_index(
        &self,
        table: &TableName,
        columns: &[String],
        unique: bool,
        kind: &nautilus_schema::ir::IndexKind,
        index_name: Option<&str>,
        predicate: Option<&str>,
    ) -> Result<Vec<String>> {
        let idx_name = index_name
            .map(|s| s.to_string())
            .unwrap_or_else(|| default_index_name(self.provider, &table.name, columns));
        if self.provider == DatabaseProvider::Sqlite
            && self
                .live
                .sqlite_expression_indexes
                .contains(&idx_name.to_ascii_lowercase())
        {
            return Err(MigrationError::UnsupportedChange(format!(
                "Index '{idx_name}' conflicts with an existing SQLite expression index. Choose a different name or change the expression index in a manual migration."
            )));
        }
        if unique && let Some(constraint) = self.live.unique_constraint_name(table, &idx_name) {
            return Ok(vec![
                self.strategy()
                    .add_unique_constraint_sql(table, constraint, columns),
            ]);
        }
        Ok(vec![self.strategy().create_index_sql(CreateIndex {
            table,
            name: &idx_name,
            columns,
            unique,
            kind,
            if_not_exists: true,
            predicate,
        })])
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
