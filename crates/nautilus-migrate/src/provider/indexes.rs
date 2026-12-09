use super::{DatabaseProvider, ProviderStrategy, pgvector};
use crate::utils::index_order_sql;
use nautilus_core::TableName;
use nautilus_schema::ir::{BasicIndexType, IndexColumnOrder, IndexKind};

pub(crate) struct CreateIndex<'a> {
    pub(crate) table: &'a TableName,
    pub(crate) name: &'a str,
    pub(crate) columns: &'a [String],
    /// Key order of each column; a missing entry is the default order.
    pub(crate) orders: &'a [IndexColumnOrder],
    pub(crate) unique: bool,
    pub(crate) kind: &'a IndexKind,
    pub(crate) if_not_exists: bool,
    /// Partial-index predicate, already rendered against physical column names.
    pub(crate) predicate: Option<&'a str>,
}

impl ProviderStrategy {
    pub(crate) fn create_index_sql(&self, index: CreateIndex<'_>) -> String {
        let q = |name: &str| self.provider.quote_identifier(name);
        let unique_kw = if index.unique { "UNIQUE " } else { "" };
        let columns_sql = self.index_columns_sql(&index);

        let where_clause = match index.predicate {
            Some(predicate) if self.provider != DatabaseProvider::Mysql => {
                format!(" WHERE {}", predicate)
            }
            _ => String::new(),
        };

        if self.provider == DatabaseProvider::Mysql
            && matches!(index.kind, IndexKind::Basic(BasicIndexType::FullText))
        {
            return format!(
                "CREATE FULLTEXT INDEX {} ON {} ({})",
                q(index.name),
                self.quote_table(index.table),
                columns_sql,
            );
        }

        let using_clause = self.using_clause(index.kind);
        let with_clause = match (self.provider, index.kind) {
            (DatabaseProvider::Postgres, IndexKind::Pgvector(p)) => {
                pgvector::with_clause(p.method, &p.options)
            }
            _ => String::new(),
        };

        match self.provider {
            DatabaseProvider::Postgres | DatabaseProvider::Sqlite => {
                let if_not_exists = if index.if_not_exists {
                    " IF NOT EXISTS"
                } else {
                    ""
                };
                format!(
                    "CREATE {}INDEX{} {} ON {}{} ({})",
                    unique_kw,
                    if_not_exists,
                    q(index.name),
                    self.quote_table(index.table),
                    using_clause,
                    columns_sql,
                ) + &with_clause
                    + &where_clause
            }
            DatabaseProvider::Mysql => format!(
                "CREATE {}INDEX {} ON {} ({}){}",
                unique_kw,
                q(index.name),
                self.quote_table(index.table),
                columns_sql,
                using_clause,
            ),
        }
    }

    fn index_columns_sql(&self, index: &CreateIndex<'_>) -> String {
        let opclass_suffix = match index.kind {
            IndexKind::Pgvector(p) => pgvector::opclass_suffix(p),
            _ => None,
        };
        index
            .columns
            .iter()
            .enumerate()
            .map(|(idx, column)| {
                let mut rendered = self.provider.quote_identifier(column);
                if idx == 0
                    && let Some(suffix) = opclass_suffix
                {
                    rendered.push(' ');
                    rendered.push_str(suffix);
                }
                rendered.push_str(index_order_sql(IndexColumnOrder::at(index.orders, idx)));
                rendered
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// MySQL: replace the index named `index.name` with this definition in
    /// one `ALTER TABLE`. A separate `DROP INDEX` fails while a foreign key
    /// needs the index, and the new one cannot be created beside it under the
    /// same name.
    pub(crate) fn replace_index_sql(&self, index: CreateIndex<'_>) -> String {
        let name = self.provider.quote_identifier(index.name);
        let kind = if matches!(index.kind, IndexKind::Basic(BasicIndexType::FullText)) {
            "FULLTEXT "
        } else if index.unique {
            "UNIQUE "
        } else {
            ""
        };
        format!(
            "ALTER TABLE {} DROP INDEX {name}, ADD {kind}INDEX {name} ({}){}",
            self.quote_table(index.table),
            self.index_columns_sql(&index),
            self.using_clause(index.kind),
        )
    }

    /// Omit the default BTree method. MySQL FULLTEXT uses dedicated CREATE syntax
    /// in [`Self::create_index_sql`] rather than a USING clause.
    fn using_clause(&self, kind: &IndexKind) -> String {
        match (self.provider, kind) {
            (_, IndexKind::Default) => String::new(),
            (_, IndexKind::Basic(BasicIndexType::BTree)) => String::new(),
            (DatabaseProvider::Postgres, IndexKind::Basic(b)) => {
                format!(" USING {}", b.as_ddl_str().to_uppercase())
            }
            (DatabaseProvider::Postgres, IndexKind::Pgvector(p)) => {
                format!(" USING {}", p.method.as_ddl_str().to_uppercase())
            }
            (DatabaseProvider::Mysql, IndexKind::Basic(BasicIndexType::Hash)) => {
                " USING HASH".to_string()
            }
            _ => String::new(),
        }
    }

    pub(crate) fn drop_index_sql(&self, table: &TableName, name: &str) -> String {
        match self.provider {
            DatabaseProvider::Postgres => format!(
                "DROP INDEX IF EXISTS {}",
                self.quote_table(&TableName::with_schema(table.schema(), name)),
            ),
            DatabaseProvider::Sqlite => {
                format!(
                    "DROP INDEX IF EXISTS {}",
                    self.provider.quote_identifier(name)
                )
            }
            DatabaseProvider::Mysql => format!(
                "DROP INDEX {} ON {}",
                self.provider.quote_identifier(name),
                self.quote_table(table),
            ),
        }
    }
}
