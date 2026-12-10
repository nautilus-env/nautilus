//! PostgreSQL role names, as `@@policy`, `@@grant` and the datasource's `roles`
//! write them; the same spelling names the schemas of `#[search_path]` and a
//! `job`.

use std::fmt;

use crate::lexer::quote_schema_string;
use crate::span::Span;

/// A role, as written: `authenticated` or `"my-role"`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleName {
    /// The role name; `public` stands for every role.
    pub name: String,
    /// Whether it was written as a string.
    pub quoted: bool,
    /// Span of the name.
    pub span: Span,
}

impl fmt::Display for RoleName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.quoted {
            f.write_str(&quote_schema_string(&self.name, '"'))
        } else {
            f.write_str(&self.name)
        }
    }
}
