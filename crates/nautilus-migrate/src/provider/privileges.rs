use super::{DatabaseProvider, ProviderStrategy};
use crate::privileges::{
    DefaultPrivileges, Object, Statement, StatementKind, TablePrivileges, plan_privileges,
};
use nautilus_core::TableName;
use nautilus_schema::ir::PUBLIC_ROLE;

impl ProviderStrategy {
    /// The `GRANT`s and `REVOKE`s that take the managed roles' privileges on
    /// `table` from `from` to `to`; `from` is `None` for a new table.
    pub(crate) fn privileges_sql(
        &self,
        table: &TableName,
        from: Option<&TablePrivileges>,
        to: &TablePrivileges,
    ) -> Vec<String> {
        if self.provider != DatabaseProvider::Postgres {
            return Vec::new();
        }
        plan_privileges(from, to)
            .iter()
            .map(|statement| self.privilege_statement_sql(table, statement))
            .collect()
    }

    fn privilege_statement_sql(&self, table: &TableName, statement: &Statement) -> String {
        let (object, columns) = match &statement.object {
            Object::Table => (format!("TABLE {}", self.quote_table(table)), String::new()),
            Object::Columns(columns) => (
                format!("TABLE {}", self.quote_table(table)),
                format!(
                    " ({})",
                    columns
                        .iter()
                        .map(|column| self.provider.quote_identifier(column))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ),
            Object::Sequence(name) => (
                format!(
                    "SEQUENCE {}",
                    self.quote_table(&TableName::with_schema(table.schema(), name.as_str()))
                ),
                String::new(),
            ),
        };
        let privileges = if statement.kind == StatementKind::Reset {
            "ALL".to_string()
        } else {
            statement
                .privileges
                .iter()
                .map(|privilege| format!("{}{columns}", privilege.sql_keyword()))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let roles = self.roles_sql(&statement.roles);
        match statement.kind {
            StatementKind::Reset | StatementKind::Revoke => {
                format!("REVOKE {privileges} ON {object} FROM {roles}")
            }
            StatementKind::RevokeGrantOption => {
                format!("REVOKE GRANT OPTION FOR {privileges} ON {object} FROM {roles}")
            }
            StatementKind::Grant => format!("GRANT {privileges} ON {object} TO {roles}"),
            StatementKind::GrantWithOption => {
                format!("GRANT {privileges} ON {object} TO {roles} WITH GRANT OPTION")
            }
        }
    }

    /// `GRANT USAGE ON SCHEMA`.
    pub(crate) fn grant_schema_usage_sql(&self, schema: &str, roles: &[String]) -> String {
        format!(
            "GRANT USAGE ON SCHEMA {} TO {}",
            self.provider.quote_identifier(schema),
            self.roles_sql(roles)
        )
    }

    /// `REVOKE USAGE ON SCHEMA`, which undoes [`Self::grant_schema_usage_sql`].
    pub(crate) fn revoke_schema_usage_sql(&self, schema: &str, roles: &[String]) -> String {
        format!(
            "REVOKE USAGE ON SCHEMA {} FROM {}",
            self.provider.quote_identifier(schema),
            self.roles_sql(roles)
        )
    }

    /// `ALTER DEFAULT PRIVILEGES … REVOKE ALL` from every role of `defaults`,
    /// for the role the statement runs as.
    pub(crate) fn revoke_default_privileges_sql(&self, defaults: &DefaultPrivileges) -> String {
        let roles: Vec<String> = defaults.roles.keys().cloned().collect();
        format!(
            "ALTER DEFAULT PRIVILEGES IN SCHEMA {} REVOKE ALL ON {} FROM {}",
            self.provider.quote_identifier(&defaults.schema),
            defaults.objects,
            self.roles_sql(&roles)
        )
    }

    /// The `ALTER DEFAULT PRIVILEGES … GRANT` statements that give `defaults`
    /// back, which undo [`Self::revoke_default_privileges_sql`].
    pub(crate) fn grant_default_privileges_sql(&self, defaults: &DefaultPrivileges) -> Vec<String> {
        defaults
            .roles
            .iter()
            .map(|(role, privileges)| {
                format!(
                    "ALTER DEFAULT PRIVILEGES IN SCHEMA {} GRANT {} ON {} TO {}",
                    self.provider.quote_identifier(&defaults.schema),
                    privileges.iter().cloned().collect::<Vec<_>>().join(", "),
                    defaults.objects,
                    self.roles_sql(std::slice::from_ref(role))
                )
            })
            .collect()
    }

    /// Role names for `TO`/`FROM`: `public` is the `PUBLIC` keyword.
    fn roles_sql(&self, roles: &[String]) -> String {
        roles
            .iter()
            .map(|role| {
                if role == PUBLIC_ROLE {
                    "PUBLIC".to_string()
                } else {
                    self.provider.quote_identifier(role)
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}
