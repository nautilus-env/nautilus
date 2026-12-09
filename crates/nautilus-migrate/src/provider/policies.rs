use super::{DatabaseProvider, ProviderStrategy};
use nautilus_core::TableName;
use nautilus_schema::ir::{PolicyCommand, PolicyIr, PolicyKind};

/// Whether `ALTER POLICY` cannot take a policy from `from` to `to`: it changes
/// only the roles and the expressions, and cannot remove an expression.
pub(crate) fn policy_needs_recreate(from: &PolicyIr, to: &PolicyIr) -> bool {
    from.kind != to.kind
        || from.command != to.command
        || (from.using.is_some() && to.using.is_none())
        || (from.check.is_some() && to.check.is_none())
}

impl ProviderStrategy {
    /// `CREATE POLICY`, with the clauses that differ from PostgreSQL's
    /// defaults.
    pub(crate) fn create_policy_sql(&self, table: &TableName, policy: &PolicyIr) -> String {
        let mut sql = format!(
            "CREATE POLICY {} ON {}",
            self.provider.quote_identifier(&policy.name),
            self.quote_table(table)
        );
        if policy.kind == PolicyKind::Restrictive {
            sql.push_str(" AS RESTRICTIVE");
        }
        if policy.command != PolicyCommand::All {
            sql.push_str(" FOR ");
            sql.push_str(policy.command.sql_keyword());
        }
        if !policy.is_public() {
            sql.push_str(" TO ");
            sql.push_str(&self.policy_roles_sql(policy));
        }
        self.push_policy_expressions(&mut sql, policy);
        sql
    }

    pub(crate) fn drop_policy_sql(&self, table: &TableName, name: &str) -> String {
        format!(
            "DROP POLICY {} ON {}",
            self.provider.quote_identifier(name),
            self.quote_table(table)
        )
    }

    /// The statements that take a table's policy from `from` to `to`: one
    /// `ALTER POLICY` when it can, else a drop and a create.
    pub(crate) fn change_policy_sql(
        &self,
        table: &TableName,
        from: &PolicyIr,
        to: &PolicyIr,
    ) -> Vec<String> {
        if self.provider != DatabaseProvider::Postgres {
            return Vec::new();
        }
        if policy_needs_recreate(from, to) {
            return vec![
                self.drop_policy_sql(table, &from.name),
                self.create_policy_sql(table, to),
            ];
        }
        let mut sql = format!(
            "ALTER POLICY {} ON {} TO {}",
            self.provider.quote_identifier(&to.name),
            self.quote_table(table),
            self.policy_roles_sql(to)
        );
        self.push_policy_expressions(&mut sql, to);
        vec![sql]
    }

    fn policy_roles_sql(&self, policy: &PolicyIr) -> String {
        if policy.is_public() {
            return "PUBLIC".to_string();
        }
        policy
            .roles
            .iter()
            .map(|role| self.provider.quote_identifier(role))
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn push_policy_expressions(&self, sql: &mut String, policy: &PolicyIr) {
        if let Some(using) = &policy.using {
            sql.push_str(&format!(" USING ({using})"));
        }
        if let Some(check) = &policy.check {
            sql.push_str(&format!(" WITH CHECK ({check})"));
        }
    }
}
