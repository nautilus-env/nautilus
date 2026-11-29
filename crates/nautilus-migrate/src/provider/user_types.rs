use super::ProviderStrategy;
use nautilus_core::ident::quote_ident;

impl ProviderStrategy {
    pub(crate) fn create_schema_sql(&self, name: &str) -> String {
        format!(
            "CREATE SCHEMA IF NOT EXISTS {}",
            self.provider.quote_identifier(name)
        )
    }

    /// PostgreSQL has no `CREATE TYPE IF NOT EXISTS` syntax.
    pub(crate) fn create_enum_sql<'a>(
        &self,
        name: &str,
        variants: impl Iterator<Item = &'a str>,
    ) -> String {
        let variants = variants
            .map(|label| crate::utils::quote_enum_label(self.provider, label))
            .collect::<Vec<_>>()
            .join(", ");
        let body = format!(
            " BEGIN CREATE TYPE {} AS ENUM ({}); \
             EXCEPTION WHEN duplicate_object THEN NULL; END ",
            self.provider.quote_identifier(name),
            variants,
        );
        let mut dollar_tag = "$$".to_string();
        let mut suffix = 0;
        while body.contains(&dollar_tag) {
            dollar_tag = format!("$nautilus{suffix}$");
            suffix += 1;
        }
        format!("DO {dollar_tag}{body}{dollar_tag}")
    }

    pub(crate) fn drop_type_sql(&self, name: &str) -> String {
        format!(
            "DROP TYPE IF EXISTS {}",
            self.provider.quote_identifier(name)
        )
    }

    /// Omits CASCADE so dependent objects prevent the drop.
    pub(crate) fn drop_extension_sql(&self, name: &str) -> String {
        format!("DROP EXTENSION IF EXISTS {}", quote_ident(name, '"'))
    }
}
