/// Best-effort down SQL and whether it was produced automatically.
/// This describes schema reconstruction, never recovery of dropped row data.
#[derive(Debug, Clone)]
pub struct ReversalPlan {
    statements: Vec<String>,
    automatic: bool,
    deferred_foreign_keys: usize,
}

impl ReversalPlan {
    /// SQL and any manual-reversal placeholders, in execution order.
    pub fn statements(&self) -> &[String] {
        &self.statements
    }

    /// False when manual work is needed or an object is deliberately retained.
    /// Automatic reversals retain the existing best-effort reconstruction rules.
    pub fn is_automatic(&self) -> bool {
        self.automatic
    }

    pub(crate) fn manual(statements: Vec<String>) -> Self {
        Self {
            statements,
            automatic: false,
            deferred_foreign_keys: 0,
        }
    }

    pub(crate) fn prepend(&mut self, sql: String) {
        self.statements.insert(0, sql);
    }

    pub(crate) fn append(&mut self, sql: String) {
        self.statements
            .insert(self.statements.len() - self.deferred_foreign_keys, sql);
    }

    pub(crate) fn with_deferred_foreign_keys(
        mut self,
        statements: impl Iterator<Item = String>,
    ) -> Self {
        let start = self.statements.len();
        self.statements.extend(statements);
        self.deferred_foreign_keys = self.statements.len() - start;
        self
    }

    pub(crate) fn into_statement_groups(mut self) -> (Vec<String>, Vec<String>) {
        let foreign_keys = self
            .statements
            .split_off(self.statements.len() - self.deferred_foreign_keys);
        (self.statements, foreign_keys)
    }
}

impl From<Vec<String>> for ReversalPlan {
    fn from(statements: Vec<String>) -> Self {
        Self {
            statements,
            automatic: true,
            deferred_foreign_keys: 0,
        }
    }
}
