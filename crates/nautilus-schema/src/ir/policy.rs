//! PostgreSQL row-level security policies, from `@@policy`.

use crate::ast::PolicyAttribute;
pub use crate::ast::{PolicyCommand, PolicyKind};

/// The role name that stands for every role.
pub const PUBLIC_ROLE: &str = "public";

/// A row-level security policy of a table.
///
/// The same type describes a declared policy and one read from the database;
/// only the expressions differ in form, since PostgreSQL rewrites them.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PolicyIr {
    /// Policy name, unique within the table.
    pub name: String,
    /// `AS PERMISSIVE` or `AS RESTRICTIVE`.
    pub kind: PolicyKind,
    /// The command the policy applies to (`FOR …`).
    pub command: PolicyCommand,
    /// The roles it applies to, as from [`PolicyIr::canonical_roles`].
    pub roles: Vec<String>,
    /// `USING` expression, as SQL text.
    pub using: Option<String>,
    /// `WITH CHECK` expression, as SQL text.
    pub check: Option<String>,
}

impl PolicyIr {
    /// Builds the IR of a validated `@@policy`, filling in PostgreSQL's
    /// defaults.
    pub fn from_attribute(policy: &PolicyAttribute) -> Self {
        let roles = match &policy.roles {
            Some(roles) => Self::canonical_roles(roles.iter().map(|role| role.name.clone())),
            None => vec![PUBLIC_ROLE.to_string()],
        };
        PolicyIr {
            name: policy.name.clone(),
            kind: policy.kind.unwrap_or_default(),
            command: policy.command.unwrap_or_default(),
            roles,
            using: policy.using.as_ref().map(|expr| expr.sql.clone()),
            check: policy.check.as_ref().map(|expr| expr.sql.clone()),
        }
    }

    /// Sorted, without duplicates, and `public` alone when it is listed:
    /// PostgreSQL ignores the other roles of such a list.
    pub fn canonical_roles(roles: impl IntoIterator<Item = String>) -> Vec<String> {
        let mut roles: Vec<String> = roles.into_iter().collect();
        if roles.iter().any(|role| role == PUBLIC_ROLE) {
            return vec![PUBLIC_ROLE.to_string()];
        }
        roles.sort();
        roles.dedup();
        roles
    }

    /// Whether the policy applies to every role.
    pub fn is_public(&self) -> bool {
        self.roles.len() == 1 && self.roles[0] == PUBLIC_ROLE
    }
}
