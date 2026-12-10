//! `@@grant`: PostgreSQL privileges on a model's table, or on some of its
//! columns, for the roles the datasource's `roles` lists.

use std::fmt;

use crate::span::Span;

use super::{Ident, RoleName};

/// A privilege of `@@grant`, spelled as the schema language writes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Privilege {
    /// `SELECT`.
    Select,
    /// `INSERT`.
    Insert,
    /// `UPDATE`.
    Update,
    /// `DELETE`.
    Delete,
    /// `TRUNCATE`.
    Truncate,
    /// `REFERENCES`.
    References,
    /// `TRIGGER`.
    Trigger,
    /// `MAINTAIN` (PostgreSQL 17 and later).
    Maintain,
    /// `ALL`: every privilege the table, or the column, takes.
    All,
}

impl Privilege {
    /// Every spelling, in the order completion offers them.
    pub const ALL: [Privilege; 9] = [
        Privilege::Select,
        Privilege::Insert,
        Privilege::Update,
        Privilege::Delete,
        Privilege::Truncate,
        Privilege::References,
        Privilege::Trigger,
        Privilege::Maintain,
        Privilege::All,
    ];

    /// The privileges `All` stands for on a table.
    pub const TABLE: [Privilege; 8] = [
        Privilege::Select,
        Privilege::Insert,
        Privilege::Update,
        Privilege::Delete,
        Privilege::Truncate,
        Privilege::References,
        Privilege::Trigger,
        Privilege::Maintain,
    ];

    /// The privileges a column takes, which `All` stands for with `fields:`.
    pub const COLUMN: [Privilege; 4] = [
        Privilege::Select,
        Privilege::Insert,
        Privilege::Update,
        Privilege::References,
    ];

    /// The spelling the schema language uses.
    pub fn as_str(self) -> &'static str {
        match self {
            Privilege::Select => "Select",
            Privilege::Insert => "Insert",
            Privilege::Update => "Update",
            Privilege::Delete => "Delete",
            Privilege::Truncate => "Truncate",
            Privilege::References => "References",
            Privilege::Trigger => "Trigger",
            Privilege::Maintain => "Maintain",
            Privilege::All => "All",
        }
    }

    /// The SQL keyword.
    pub fn sql_keyword(self) -> &'static str {
        match self {
            Privilege::Select => "SELECT",
            Privilege::Insert => "INSERT",
            Privilege::Update => "UPDATE",
            Privilege::Delete => "DELETE",
            Privilege::Truncate => "TRUNCATE",
            Privilege::References => "REFERENCES",
            Privilege::Trigger => "TRIGGER",
            Privilege::Maintain => "MAINTAIN",
            Privilege::All => "ALL",
        }
    }

    /// Parses the schema spelling.
    pub fn from_schema_name(name: &str) -> Option<Self> {
        Privilege::ALL
            .into_iter()
            .find(|privilege| privilege.as_str() == name)
    }

    /// Parses the keyword PostgreSQL reports (`privilege_type` of
    /// `aclexplode`).
    pub fn from_sql_keyword(keyword: &str) -> Option<Self> {
        Privilege::ALL
            .into_iter()
            .find(|privilege| privilege.sql_keyword().eq_ignore_ascii_case(keyword))
    }

    /// Whether the privilege can be granted on columns.
    pub fn applies_to_columns(self) -> bool {
        self == Privilege::All || Privilege::COLUMN.contains(&self)
    }
}

impl fmt::Display for Privilege {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A privilege as written in the list of `@@grant`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GrantPrivilege {
    /// The privilege.
    pub privilege: Privilege,
    /// Span of its name.
    pub span: Span,
}

/// `@@grant([Select, Insert], to: [anon], fields: [title])`, as written.
#[derive(Debug, Clone, PartialEq)]
pub struct GrantAttribute {
    /// The privileges.
    pub privileges: Vec<GrantPrivilege>,
    /// `to:` argument: the roles that receive them.
    pub roles: Vec<RoleName>,
    /// `fields:` argument: the fields whose columns receive them; `None` for
    /// the whole table.
    pub fields: Option<Vec<Ident>>,
    /// Span of the whole attribute.
    pub span: Span,
}

impl fmt::Display for GrantAttribute {
    /// Renders the attribute with its arguments in a fixed order.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let privileges: Vec<&str> = self
            .privileges
            .iter()
            .map(|privilege| privilege.privilege.as_str())
            .collect();
        let roles: Vec<String> = self.roles.iter().map(ToString::to_string).collect();
        write!(
            f,
            "@@grant([{}], to: [{}]",
            privileges.join(", "),
            roles.join(", ")
        )?;
        if let Some(fields) = &self.fields {
            let fields: Vec<&str> = fields.iter().map(|field| field.value.as_str()).collect();
            write!(f, ", fields: [{}]", fields.join(", "))?;
        }
        f.write_str(")")
    }
}
