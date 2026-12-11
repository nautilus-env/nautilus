//! A function a SELECT reads its rows from in place of its table.

use crate::error::{Error, Result};
use crate::expr::LiteralSql;
use crate::value::Value;

/// A PostgreSQL function that a SELECT reads from in place of its table:
/// `FROM "schema"."name"("arg" => $1::type, ...) AS "table"`.
///
/// The function returns rows of the table's type, so the columns the statement
/// qualifies with the table's name read the function's rows. The parameters
/// name one overload; only the arguments passed are written, by name and cast
/// to their parameter's type, so the others take their defaults.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct FunctionSource {
    /// The function's schema, or `None` to resolve it through the search path.
    pub schema: Option<String>,
    /// The function's name.
    pub name: String,
    /// Every parameter of the function, in order.
    pub params: Vec<FunctionParam>,
    /// The arguments passed, each with the name of its parameter.
    pub args: Vec<(String, Value)>,
}

/// One parameter of a [`FunctionSource`].
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct FunctionParam {
    /// The parameter's name.
    pub name: String,
    /// The parameter's PostgreSQL type as a signature spells it (`integer`,
    /// `"mood"[]`), written into the statement as it is.
    pub sql_type: LiteralSql,
}

impl FunctionSource {
    /// A call of the function `name`, with no parameter yet.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            schema: None,
            name: name.into(),
            params: Vec::new(),
            args: Vec::new(),
        }
    }

    /// Sets the function's schema.
    #[must_use]
    pub fn in_schema(mut self, schema: impl Into<String>) -> Self {
        self.schema = Some(schema.into());
        self
    }

    /// Adds the function's next parameter.
    #[must_use]
    pub fn param(mut self, name: impl Into<String>, sql_type: LiteralSql) -> Self {
        self.params.push(FunctionParam {
            name: name.into(),
            sql_type,
        });
        self
    }

    /// Passes `value` to the parameter `name`.
    #[must_use]
    pub fn arg(mut self, name: impl Into<String>, value: Value) -> Self {
        self.args.push((name.into(), value));
        self
    }

    /// The PostgreSQL types of all the parameters, in order: the signature
    /// that names the overload.
    pub fn arg_types(&self) -> impl Iterator<Item = &str> {
        self.params.iter().map(|param| param.sql_type.as_str())
    }

    /// The value passed to the parameter `name`, if any.
    pub fn arg_value(&self, name: &str) -> Option<&Value> {
        self.args
            .iter()
            .find(|(arg, _)| arg == name)
            .map(|(_, value)| value)
    }

    /// Checks that every argument names a parameter, and none twice.
    pub fn validate(&self) -> Result<()> {
        for (index, (name, _)) in self.args.iter().enumerate() {
            if !self.params.iter().any(|param| param.name == *name) {
                return Err(Error::InvalidQuery(format!(
                    "function '{}' has no parameter '{name}'",
                    self.name
                )));
            }
            if self.args[..index]
                .iter()
                .any(|(earlier, _)| earlier == name)
            {
                return Err(Error::InvalidQuery(format!(
                    "argument '{name}' of function '{}' is passed twice",
                    self.name
                )));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source() -> FunctionSource {
        FunctionSource::new("posts_by_mood")
            .param("wanted", LiteralSql::from_static("\"mood\""))
            .param("max_rows", LiteralSql::from_static("integer"))
    }

    #[test]
    fn arguments_name_parameters() {
        let source = source().arg("wanted", Value::String("happy".into()));
        assert!(source.validate().is_ok());
        assert_eq!(
            source.arg_types().collect::<Vec<_>>(),
            ["\"mood\"", "integer"]
        );
        assert_eq!(
            source.arg_value("wanted"),
            Some(&Value::String("happy".into()))
        );
        assert_eq!(source.arg_value("max_rows"), None);
    }

    #[test]
    fn an_unknown_or_repeated_argument_is_refused() {
        let unknown = source().arg("limit", Value::I32(1));
        assert!(
            unknown
                .validate()
                .unwrap_err()
                .to_string()
                .contains("no parameter 'limit'")
        );
        let twice = source()
            .arg("max_rows", Value::I32(1))
            .arg("max_rows", Value::I32(2));
        assert!(
            twice
                .validate()
                .unwrap_err()
                .to_string()
                .contains("passed twice")
        );
    }
}
