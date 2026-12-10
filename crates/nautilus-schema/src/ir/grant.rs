//! PostgreSQL privileges, from `@@grant`.

pub use crate::ast::Privilege;

/// A `@@grant` of a model, in canonical form.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GrantIr {
    /// The privileges, as from [`GrantIr::canonical_privileges`].
    pub privileges: Vec<Privilege>,
    /// The roles that receive them, sorted and without duplicates.
    pub roles: Vec<String>,
    /// The database names of the columns that receive them, sorted and
    /// without duplicates; empty when the grant covers the whole table.
    pub columns: Vec<String>,
}

impl GrantIr {
    /// Sorted, without duplicates, and `All` alone when it is listed.
    pub fn canonical_privileges(privileges: impl IntoIterator<Item = Privilege>) -> Vec<Privilege> {
        let mut privileges: Vec<Privilege> = privileges.into_iter().collect();
        if privileges.contains(&Privilege::All) {
            return vec![Privilege::All];
        }
        privileges.sort();
        privileges.dedup();
        privileges
    }

    /// The table-level privileges `grants` give `role`, in canonical form.
    pub fn table_privileges(grants: &[GrantIr], role: &str) -> Vec<Privilege> {
        Self::canonical_privileges(
            grants
                .iter()
                .filter(|grant| grant.columns.is_empty() && grant.roles.iter().any(|r| r == role))
                .flat_map(|grant| grant.privileges.iter().copied()),
        )
    }

    /// The privileges two canonical lists have in common: what a role gets on
    /// the join table of an implicit many-to-many between two tables.
    pub fn common_privileges(a: &[Privilege], b: &[Privilege]) -> Vec<Privilege> {
        if a == [Privilege::All] {
            return b.to_vec();
        }
        if b == [Privilege::All] {
            return a.to_vec();
        }
        a.iter().copied().filter(|p| b.contains(p)).collect()
    }
}
