//! `@@policy`: a PostgreSQL row-level security policy of a model's table.

use std::fmt;

use crate::lexer::quote_schema_string;
use crate::span::Span;

/// Whether a policy grants rows or restricts them: `as:` in `@@policy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PolicyKind {
    /// `AS PERMISSIVE`: a row is visible when any permissive policy allows it.
    #[default]
    Permissive,
    /// `AS RESTRICTIVE`: a row is visible only when every restrictive policy
    /// allows it too.
    Restrictive,
}

impl PolicyKind {
    /// The spelling the schema language uses.
    pub fn as_str(self) -> &'static str {
        match self {
            PolicyKind::Permissive => "Permissive",
            PolicyKind::Restrictive => "Restrictive",
        }
    }

    /// The SQL keyword.
    pub fn sql_keyword(self) -> &'static str {
        match self {
            PolicyKind::Permissive => "PERMISSIVE",
            PolicyKind::Restrictive => "RESTRICTIVE",
        }
    }

    /// Parses the schema spelling.
    pub fn from_schema_name(name: &str) -> Option<Self> {
        match name {
            "Permissive" => Some(PolicyKind::Permissive),
            "Restrictive" => Some(PolicyKind::Restrictive),
            _ => None,
        }
    }
}

impl fmt::Display for PolicyKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The commands a policy applies to: `for:` in `@@policy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PolicyCommand {
    /// `FOR ALL`.
    #[default]
    All,
    /// `FOR SELECT`.
    Select,
    /// `FOR INSERT`.
    Insert,
    /// `FOR UPDATE`.
    Update,
    /// `FOR DELETE`.
    Delete,
}

impl PolicyCommand {
    /// Every command, in the order completion offers them.
    pub const ALL: [PolicyCommand; 5] = [
        PolicyCommand::All,
        PolicyCommand::Select,
        PolicyCommand::Insert,
        PolicyCommand::Update,
        PolicyCommand::Delete,
    ];

    /// The spelling the schema language uses.
    pub fn as_str(self) -> &'static str {
        match self {
            PolicyCommand::All => "All",
            PolicyCommand::Select => "Select",
            PolicyCommand::Insert => "Insert",
            PolicyCommand::Update => "Update",
            PolicyCommand::Delete => "Delete",
        }
    }

    /// The SQL keyword.
    pub fn sql_keyword(self) -> &'static str {
        match self {
            PolicyCommand::All => "ALL",
            PolicyCommand::Select => "SELECT",
            PolicyCommand::Insert => "INSERT",
            PolicyCommand::Update => "UPDATE",
            PolicyCommand::Delete => "DELETE",
        }
    }

    /// Parses the schema spelling.
    pub fn from_schema_name(name: &str) -> Option<Self> {
        PolicyCommand::ALL
            .into_iter()
            .find(|command| command.as_str() == name)
    }

    /// Whether PostgreSQL accepts a `USING` expression for this command
    /// (everything but `INSERT`).
    pub fn accepts_using(self) -> bool {
        self != PolicyCommand::Insert
    }

    /// Whether PostgreSQL accepts a `WITH CHECK` expression for this command
    /// (everything but `SELECT` and `DELETE`).
    pub fn accepts_check(self) -> bool {
        !matches!(self, PolicyCommand::Select | PolicyCommand::Delete)
    }
}

impl fmt::Display for PolicyCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A role named in `to:`, as written: `authenticated` or `"my-role"`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyRole {
    /// The role name; `public` stands for every role.
    pub name: String,
    /// Whether it was written as a string.
    pub quoted: bool,
    /// Span of the name.
    pub span: Span,
}

impl fmt::Display for PolicyRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.quoted {
            f.write_str(&quote_schema_string(&self.name, '"'))
        } else {
            f.write_str(&self.name)
        }
    }
}

/// A SQL expression written as a string argument of `@@policy`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyExpr {
    /// The SQL text, with database column names.
    pub sql: String,
    /// Span of the string.
    pub span: Span,
}

/// `@@policy("name", as: …, for: …, to: […], using: "…", check: "…")`, as
/// written: an argument left out stays `None`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyAttribute {
    /// The policy name, unique within the table.
    pub name: String,
    /// Span of the name.
    pub name_span: Span,
    /// `as:` argument.
    pub kind: Option<PolicyKind>,
    /// `for:` argument.
    pub command: Option<PolicyCommand>,
    /// `to:` argument.
    pub roles: Option<Vec<PolicyRole>>,
    /// `using:` argument: the rows the policy lets a role see or change.
    pub using: Option<PolicyExpr>,
    /// `check:` argument: the rows a role may write.
    pub check: Option<PolicyExpr>,
    /// Span of the whole attribute.
    pub span: Span,
}

impl fmt::Display for PolicyAttribute {
    /// Renders the attribute with its arguments in a fixed order.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "@@policy({}", quote_schema_string(&self.name, '"'))?;
        if let Some(kind) = self.kind {
            write!(f, ", as: {kind}")?;
        }
        if let Some(command) = self.command {
            write!(f, ", for: {command}")?;
        }
        if let Some(roles) = &self.roles {
            let roles: Vec<String> = roles.iter().map(ToString::to_string).collect();
            write!(f, ", to: [{}]", roles.join(", "))?;
        }
        if let Some(using) = &self.using {
            write!(f, ", using: {}", quote_schema_string(&using.sql, '"'))?;
        }
        if let Some(check) = &self.check {
            write!(f, ", check: {}", quote_schema_string(&check.sql, '"'))?;
        }
        f.write_str(")")
    }
}
