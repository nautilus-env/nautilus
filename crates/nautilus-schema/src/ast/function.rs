//! `function` and `procedure` blocks: PostgreSQL routines with a signature,
//! the options written as `#[...]` attributes above them, and a body that is a
//! string of SQL.

use std::fmt;

use crate::span::Span;

use super::{Expr, FieldType, Ident, RoleName};

/// Whether a block declares a function or a procedure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RoutineKind {
    /// `function`: returns a value, called in an expression.
    Function,
    /// `procedure`: returns nothing, run with `CALL`, may commit.
    Procedure,
}

impl RoutineKind {
    /// The keyword that opens the block.
    pub fn keyword(self) -> &'static str {
        match self {
            RoutineKind::Function => "function",
            RoutineKind::Procedure => "procedure",
        }
    }

    /// The SQL keyword of `CREATE FUNCTION` / `CREATE PROCEDURE`.
    pub fn sql_keyword(self) -> &'static str {
        match self {
            RoutineKind::Function => "FUNCTION",
            RoutineKind::Procedure => "PROCEDURE",
        }
    }
}

/// `#[volatility(...)]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Volatility {
    /// May change anything and return anything (PostgreSQL's default).
    #[default]
    Volatile,
    /// Returns the same result for the same arguments within one statement.
    Stable,
    /// Returns the same result for the same arguments forever.
    Immutable,
}

impl Volatility {
    /// Every value, in the order completion offers them.
    pub const ALL: [Volatility; 3] = [
        Volatility::Volatile,
        Volatility::Stable,
        Volatility::Immutable,
    ];

    /// The schema-language spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Volatility::Volatile => "Volatile",
            Volatility::Stable => "Stable",
            Volatility::Immutable => "Immutable",
        }
    }

    /// Parses the schema-language spelling.
    pub fn from_schema_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|value| value.as_str() == name)
    }

    /// The SQL keyword.
    pub fn sql_keyword(self) -> &'static str {
        match self {
            Volatility::Volatile => "VOLATILE",
            Volatility::Stable => "STABLE",
            Volatility::Immutable => "IMMUTABLE",
        }
    }
}

impl fmt::Display for Volatility {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// `#[security(...)]`: whose privileges the routine runs with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Security {
    /// The caller's (PostgreSQL's default).
    #[default]
    Invoker,
    /// The owner's: `SECURITY DEFINER`.
    Definer,
}

impl Security {
    /// Every value, in the order completion offers them.
    pub const ALL: [Security; 2] = [Security::Invoker, Security::Definer];

    /// The schema-language spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Security::Invoker => "Invoker",
            Security::Definer => "Definer",
        }
    }

    /// Parses the schema-language spelling.
    pub fn from_schema_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|value| value.as_str() == name)
    }
}

impl fmt::Display for Security {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A type in a routine's signature, as written.
#[derive(Debug, Clone, PartialEq)]
pub enum SignatureType {
    /// A type of the field language: a scalar, an enum, a composite type, or a
    /// model or view for its rows; `array` when written with `[]`.
    Field {
        /// The type.
        ty: FieldType,
        /// Written with `[]`: a list, or for a model returned, a set of rows.
        array: bool,
        /// Span of the type, `[]` included.
        span: Span,
    },
    /// A SQL type written as a string, e.g. `"tsvector"`.
    Sql {
        /// The SQL text.
        sql: String,
        /// Span of the string.
        span: Span,
    },
    /// `Trigger`: the routine is a trigger function.
    Trigger(Span),
    /// `Void`: the function returns nothing.
    Void(Span),
}

impl SignatureType {
    /// Span of the type.
    pub fn span(&self) -> Span {
        match self {
            SignatureType::Field { span, .. }
            | SignatureType::Sql { span, .. }
            | SignatureType::Trigger(span)
            | SignatureType::Void(span) => *span,
        }
    }
}

impl fmt::Display for SignatureType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SignatureType::Field { ty, array, .. } => {
                write!(f, "{ty}{}", if *array { "[]" } else { "" })
            }
            SignatureType::Sql { sql, .. } => {
                f.write_str(&crate::lexer::quote_schema_string(sql, '"'))
            }
            SignatureType::Trigger(_) => f.write_str("Trigger"),
            SignatureType::Void(_) => f.write_str("Void"),
        }
    }
}

/// An argument of a routine: `post_id BigInt`, `lim Int = 20`.
#[derive(Debug, Clone, PartialEq)]
pub struct FunctionParam {
    /// The argument name.
    pub name: Ident,
    /// Its type.
    pub ty: SignatureType,
    /// Its default, written after `=`.
    pub default: Option<Expr>,
    /// Span of the whole argument.
    pub span: Span,
}

impl fmt::Display for FunctionParam {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.name.value, self.ty)?;
        if let Some(default) = &self.default {
            write!(f, " = {}", crate::formatter::format_expr(default))?;
        }
        Ok(())
    }
}

/// A `#[...]` attribute of a routine.
#[derive(Debug, Clone, PartialEq)]
pub enum FunctionAttribute {
    /// `#[language(plpgsql)]`.
    Language {
        /// The language name.
        name: Ident,
        /// Span of the attribute.
        span: Span,
    },
    /// `#[volatility(Stable)]`.
    Volatility {
        /// The value.
        value: Volatility,
        /// Span of the attribute.
        span: Span,
    },
    /// `#[security(Definer)]`.
    Security {
        /// The value.
        value: Security,
        /// Span of the attribute.
        span: Span,
    },
    /// `#[strict]`: the function returns NULL when an argument is NULL,
    /// without running.
    Strict {
        /// Span of the attribute.
        span: Span,
    },
    /// `#[search_path("")]` or `#[search_path(public, extensions)]`.
    SearchPath {
        /// The schemas, as written; `""` alone is the empty path.
        schemas: Vec<RoleName>,
        /// Span of the attribute.
        span: Span,
    },
    /// `#[schema("app")]`.
    Schema {
        /// The schema name.
        name: String,
        /// Span of the attribute.
        span: Span,
    },
    /// `#[execute(to: [authenticated])]`.
    Execute {
        /// The roles that may call the routine.
        roles: Vec<RoleName>,
        /// Span of the attribute.
        span: Span,
    },
    /// `#[client_name(search_limited)]`: the routine's name in the generated
    /// clients, which each client spells in its own convention.
    ClientName {
        /// The name, in snake_case.
        name: Ident,
        /// Span of the attribute.
        span: Span,
    },
}

impl FunctionAttribute {
    /// Every attribute name, in the order `format` writes them.
    pub const NAMES: [&'static str; 8] = [
        "schema",
        "language",
        "volatility",
        "security",
        "strict",
        "search_path",
        "execute",
        "client_name",
    ];

    /// The name written inside `#[...]`.
    pub fn name(&self) -> &'static str {
        match self {
            FunctionAttribute::Language { .. } => "language",
            FunctionAttribute::Volatility { .. } => "volatility",
            FunctionAttribute::Security { .. } => "security",
            FunctionAttribute::Strict { .. } => "strict",
            FunctionAttribute::SearchPath { .. } => "search_path",
            FunctionAttribute::Schema { .. } => "schema",
            FunctionAttribute::Execute { .. } => "execute",
            FunctionAttribute::ClientName { .. } => "client_name",
        }
    }

    /// Span of the attribute, `#[` to `]`.
    pub fn span(&self) -> Span {
        match self {
            FunctionAttribute::Language { span, .. }
            | FunctionAttribute::Volatility { span, .. }
            | FunctionAttribute::Security { span, .. }
            | FunctionAttribute::Strict { span }
            | FunctionAttribute::SearchPath { span, .. }
            | FunctionAttribute::Schema { span, .. }
            | FunctionAttribute::Execute { span, .. }
            | FunctionAttribute::ClientName { span, .. } => *span,
        }
    }

    /// Position in the order `format` writes the attributes.
    pub fn order(&self) -> usize {
        Self::NAMES
            .iter()
            .position(|name| *name == self.name())
            .unwrap_or(Self::NAMES.len())
    }
}

impl fmt::Display for FunctionAttribute {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let list = |names: &[RoleName]| {
            names
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        };
        match self {
            FunctionAttribute::Language { name, .. } => write!(f, "#[language({})]", name.value),
            FunctionAttribute::Volatility { value, .. } => write!(f, "#[volatility({value})]"),
            FunctionAttribute::Security { value, .. } => write!(f, "#[security({value})]"),
            FunctionAttribute::Strict { .. } => f.write_str("#[strict]"),
            FunctionAttribute::SearchPath { schemas, .. } => {
                write!(f, "#[search_path({})]", list(schemas))
            }
            FunctionAttribute::Schema { name, .. } => write!(
                f,
                "#[schema({})]",
                crate::lexer::quote_schema_string(name, '"')
            ),
            FunctionAttribute::Execute { roles, .. } => {
                write!(f, "#[execute(to: [{}])]", list(roles))
            }
            FunctionAttribute::ClientName { name, .. } => {
                write!(f, "#[client_name({})]", name.value)
            }
        }
    }
}

/// A `function` or `procedure` block.
#[derive(Debug, Clone, PartialEq)]
pub struct FunctionDecl {
    /// Function or procedure.
    pub kind: RoutineKind,
    /// The `#[...]` attributes, in source order.
    pub attributes: Vec<FunctionAttribute>,
    /// The routine name.
    pub name: Ident,
    /// The arguments.
    pub params: Vec<FunctionParam>,
    /// The return type; `None` for a procedure and for a function written
    /// without one, which returns `Void`.
    pub returns: Option<SignatureType>,
    /// The body: SQL, or whatever the language reads.
    pub body: String,
    /// Span of the body string.
    pub body_span: Span,
    /// Span of the keyword through the closing brace.
    pub header_span: Span,
    /// Span of the whole declaration, attributes included.
    pub span: Span,
}

impl FunctionDecl {
    /// The `#[language(...)]` name.
    pub fn language(&self) -> Option<&Ident> {
        self.attributes.iter().find_map(|attr| match attr {
            FunctionAttribute::Language { name, .. } => Some(name),
            _ => None,
        })
    }

    /// The `#[schema(...)]` name.
    pub fn schema_name(&self) -> Option<&str> {
        self.attributes.iter().find_map(|attr| match attr {
            FunctionAttribute::Schema { name, .. } => Some(name.as_str()),
            _ => None,
        })
    }

    /// Whether this is a trigger function: a function that returns `Trigger`
    /// and takes no arguments, which `@@trigger` can run.
    pub fn is_trigger(&self) -> bool {
        self.kind == RoutineKind::Function
            && matches!(self.returns, Some(SignatureType::Trigger(_)))
            && self.params.is_empty()
    }

    /// The signature as `name(Type, Type)`, for messages.
    pub fn signature(&self) -> String {
        format!(
            "{}({})",
            self.name.value,
            self.params
                .iter()
                .map(|param| param.ty.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )
    }

    /// The header as written: `function name(arg Type) Return`.
    pub fn header(&self) -> String {
        let mut header = format!(
            "{} {}({})",
            self.kind.keyword(),
            self.name.value,
            self.params
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        );
        if let Some(returns) = &self.returns {
            header.push(' ');
            header.push_str(&returns.to_string());
        }
        header
    }
}
