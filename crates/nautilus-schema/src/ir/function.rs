//! PostgreSQL functions and procedures, from `function` and `procedure`
//! blocks.

pub use crate::ast::{RoutineKind, Security, Volatility};
use crate::span::Span;

use super::ScalarType;

/// A type of a routine's signature, resolved.
#[derive(Debug, Clone, PartialEq)]
pub enum FunctionTypeIr {
    /// A scalar of the field language.
    Scalar {
        /// The scalar.
        scalar: ScalarType,
        /// A list of it.
        array: bool,
    },
    /// An enum.
    Enum {
        /// The PostgreSQL type name.
        db_name: String,
        /// A list of it.
        array: bool,
    },
    /// A composite type.
    Composite {
        /// The PostgreSQL type name.
        db_name: String,
        /// A list of it.
        array: bool,
    },
    /// The row type of a model's or a view's table.
    Rows {
        /// The model's logical name.
        model: String,
        /// The table name.
        table: String,
        /// The table's schema, from `@@schema`.
        schema: Option<String>,
        /// Written with `[]`: a set of rows (`SETOF`) as a return type, a list
        /// of rows as an argument.
        array: bool,
    },
    /// A SQL type written as a string, as written.
    Sql(String),
    /// `Trigger`.
    Trigger,
    /// `Void`.
    Void,
}

/// An argument of a routine.
#[derive(Debug, Clone, PartialEq)]
pub struct FunctionArgIr {
    /// The argument name.
    pub name: String,
    /// Its type.
    pub ty: FunctionTypeIr,
    /// Its default as SQL, from a literal or `dbgenerated("...")`.
    pub default: Option<String>,
}

/// A `function` or `procedure` block.
#[derive(Debug, Clone, PartialEq)]
pub struct FunctionIr {
    /// Function or procedure.
    pub kind: RoutineKind,
    /// The routine name.
    pub name: String,
    /// The schema, from `#[schema(...)]`; `None` for the default one.
    pub schema: Option<String>,
    /// The arguments, in order.
    pub args: Vec<FunctionArgIr>,
    /// The return type: `None` for a procedure, `Void` for a function written
    /// without one.
    pub returns: Option<FunctionTypeIr>,
    /// The language, lower-cased.
    pub language: String,
    /// `#[volatility(...)]`.
    pub volatility: Volatility,
    /// `#[security(...)]`.
    pub security: Security,
    /// `#[strict]`.
    pub strict: bool,
    /// `#[search_path(...)]`: the schemas, empty for `""`; `None` without the
    /// attribute.
    pub search_path: Option<Vec<String>>,
    /// The body.
    pub body: String,
    /// The roles of `#[execute(to: [...])]`, sorted and without duplicates.
    pub execute: Vec<String>,
    /// Span of the declaration.
    pub span: Span,
}

impl FunctionIr {
    /// Whether this routine and `other` have the same identity as the schema
    /// writes it: schema, name and argument types.
    pub fn same_signature(&self, other: &FunctionIr) -> bool {
        self.schema == other.schema
            && self.name == other.name
            && self.args.len() == other.args.len()
            && self.args.iter().zip(&other.args).all(|(a, b)| a.ty == b.ty)
    }
}
