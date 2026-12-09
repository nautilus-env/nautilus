use super::{DatabaseProvider, ProviderStrategy};
use nautilus_core::TableName;
use nautilus_schema::ir::RowLevelSecurity;

impl ProviderStrategy {
    /// The `ALTER TABLE` statements that take a table's row-level security
    /// from `from` to `to`; none outside PostgreSQL.
    pub(crate) fn row_level_security_sql(
        &self,
        table: &TableName,
        from: RowLevelSecurity,
        to: RowLevelSecurity,
    ) -> Vec<String> {
        if self.provider != DatabaseProvider::Postgres {
            return Vec::new();
        }
        let table = self.quote_table(table);
        let mut statements = Vec::new();
        if from.enabled != to.enabled {
            let action = if to.enabled { "ENABLE" } else { "DISABLE" };
            statements.push(format!("ALTER TABLE {table} {action} ROW LEVEL SECURITY"));
        }
        if from.force != to.force {
            let action = if to.force { "FORCE" } else { "NO FORCE" };
            statements.push(format!("ALTER TABLE {table} {action} ROW LEVEL SECURITY"));
        }
        statements
    }
}
