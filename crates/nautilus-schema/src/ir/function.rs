//! PostgreSQL functions and procedures, from `function` and `procedure`
//! blocks.

pub use crate::ast::{RoutineKind, Security, Volatility};
use crate::span::Span;

use super::{ClientProvider, ScalarType};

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

impl FunctionTypeIr {
    /// The PostgreSQL type as a signature spells it: `integer`, `"mood"[]`,
    /// `"app"."posts"`; a model's rows are the row type of its table.
    pub fn postgres_type(&self) -> String {
        let (base, array) = match self {
            FunctionTypeIr::Scalar { scalar, array } => {
                (scalar.postgres_signature_name().to_string(), *array)
            }
            FunctionTypeIr::Enum { db_name, array }
            | FunctionTypeIr::Composite { db_name, array } => (quote_identifier(db_name), *array),
            FunctionTypeIr::Rows {
                table,
                schema,
                array,
                ..
            } => (
                match schema {
                    Some(schema) => {
                        format!("{}.{}", quote_identifier(schema), quote_identifier(table))
                    }
                    None => quote_identifier(table),
                },
                *array,
            ),
            FunctionTypeIr::Sql(sql) => (sql.clone(), false),
            FunctionTypeIr::Trigger => ("trigger".to_string(), false),
            FunctionTypeIr::Void => ("void".to_string(), false),
        };
        if array { format!("{base}[]") } else { base }
    }

    /// Whether the type is a list: `[]`, or for a returned model a set of
    /// rows.
    pub fn is_array(&self) -> bool {
        match self {
            FunctionTypeIr::Scalar { array, .. }
            | FunctionTypeIr::Enum { array, .. }
            | FunctionTypeIr::Composite { array, .. }
            | FunctionTypeIr::Rows { array, .. } => *array,
            FunctionTypeIr::Sql(_) | FunctionTypeIr::Trigger | FunctionTypeIr::Void => false,
        }
    }

    /// The class the Java client passes the type as, after erasure: two
    /// overloads whose required arguments have the same classes cannot both
    /// be Java methods of one name.
    #[doc(hidden)]
    pub fn java_erasure(&self) -> String {
        if self.is_array() {
            return "List".to_string();
        }
        match self {
            FunctionTypeIr::Scalar { scalar, .. } => match scalar {
                ScalarType::String
                | ScalarType::Citext
                | ScalarType::Ltree
                | ScalarType::Geometry
                | ScalarType::Geography
                | ScalarType::Xml
                | ScalarType::Inet
                | ScalarType::Cidr
                | ScalarType::Char { .. }
                | ScalarType::VarChar { .. } => "String",
                ScalarType::Hstore => "JsonSupport.Hstore",
                ScalarType::Vector { .. } => "List",
                ScalarType::Boolean => "Boolean",
                ScalarType::Int => "Integer",
                ScalarType::BigInt => "Long",
                ScalarType::SmallInt => "Short",
                ScalarType::Float => "Double",
                ScalarType::Float4 => "Float",
                ScalarType::Decimal { .. } => "BigDecimal",
                ScalarType::DateTime | ScalarType::DateTimeTz => "OffsetDateTime",
                ScalarType::Date => "LocalDate",
                ScalarType::Time => "LocalTime",
                ScalarType::Interval => "JsonSupport.Interval",
                ScalarType::Bytes => "byte[]",
                ScalarType::Json | ScalarType::Jsonb => "JsonNode",
                ScalarType::Uuid => "UUID",
            }
            .to_string(),
            FunctionTypeIr::Enum { db_name, .. } => format!("enum {db_name}"),
            FunctionTypeIr::Composite { db_name, .. } => format!("type {db_name}"),
            FunctionTypeIr::Rows { model, .. } => format!("model {model}"),
            FunctionTypeIr::Sql(_) => "Object".to_string(),
            FunctionTypeIr::Trigger | FunctionTypeIr::Void => "void".to_string(),
        }
    }
}

fn quote_identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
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
    /// `#[client_name(...)]`: the routine's name in the generated clients.
    pub client_name: Option<String>,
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

    /// Whether the generated clients have a method for the routine: all but
    /// trigger functions, which only a trigger runs.
    pub fn is_client_callable(&self) -> bool {
        !matches!(self.returns, Some(FunctionTypeIr::Trigger))
    }

    /// The name of the routine's method in the clients of `provider`: the
    /// `#[client_name(...)]`, or else the routine's own name, in snake_case
    /// for Python and Rust and in lowerCamelCase for JavaScript and Java.
    pub fn client_method_name(&self, provider: ClientProvider) -> String {
        let name = self.client_name.as_deref().unwrap_or(&self.name);
        let words = name_words(name);
        match provider {
            ClientProvider::Python | ClientProvider::Rust => words.join("_"),
            ClientProvider::JavaScript | ClientProvider::Java => {
                let mut camel = String::with_capacity(name.len());
                for (index, word) in words.iter().enumerate() {
                    if index == 0 {
                        camel.push_str(word);
                    } else {
                        let mut chars = word.chars();
                        if let Some(first) = chars.next() {
                            camel.extend(first.to_uppercase());
                            camel.push_str(chars.as_str());
                        }
                    }
                }
                camel
            }
        }
    }

    /// The arguments a call must pass: those without a default.
    pub fn required_args(&self) -> impl Iterator<Item = &FunctionArgIr> {
        self.args.iter().filter(|arg| arg.default.is_none())
    }
}

/// The lower-case words of an identifier, split at underscores and where the
/// case changes: `getUserByID` and `get_user_by_id` both give `get user by id`.
fn name_words(name: &str) -> Vec<String> {
    let chars: Vec<char> = name.chars().collect();
    let mut words = Vec::new();
    let mut word = String::new();
    for (index, &ch) in chars.iter().enumerate() {
        if ch == '_' {
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
            continue;
        }
        if ch.is_uppercase() && !word.is_empty() {
            let previous = chars[index - 1];
            let next_is_lower = chars.get(index + 1).is_some_and(|next| next.is_lowercase());
            if previous.is_lowercase()
                || previous.is_ascii_digit()
                || (previous.is_uppercase() && next_is_lower)
            {
                words.push(std::mem::take(&mut word));
            }
        }
        word.extend(ch.to_lowercase());
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}
