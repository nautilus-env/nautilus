//! Calls to the PostgreSQL functions and procedures a schema declares with
//! `function` and `procedure` blocks.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Method name for calling a function.
///
/// The reply is the rows of a [`QueryResult`](crate::QueryResult): for a
/// function that returns a model's rows, those rows in the shape `findMany`
/// gives them, without the ones PostgreSQL returns all NULL for a single row
/// that is NULL; for any other function one row whose one column, `value`,
/// holds the result (for a SQL type, its text); for a function that returns
/// `Void`, no rows.
pub const QUERY_CALL_FUNCTION: &str = "query.callFunction";

/// Method name for calling a procedure. The reply holds no rows.
pub const QUERY_CALL_PROCEDURE: &str = "query.callProcedure";

/// Parameters of [`QUERY_CALL_FUNCTION`] and [`QUERY_CALL_PROCEDURE`].
///
/// The schema, the name and the argument types name one routine of the
/// engine's schema, an overload among those of its name.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CallRoutineParams {
    /// Protocol version (required in all requests).
    pub protocol_version: u32,
    /// The routine's schema, from `#[schema(...)]`; absent for one in the
    /// default schema.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    /// The routine's name in the database.
    pub name: String,
    /// The PostgreSQL types of all the routine's arguments, in order, as a
    /// signature spells them (`integer`, `"mood"[]`).
    #[serde(default)]
    pub arg_types: Vec<String>,
    /// The arguments to pass, by name, each in the shape a field of its type
    /// takes; one left out takes its default.
    #[serde(default)]
    pub args: Map<String, Value>,
    /// Optional transaction ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transaction_id: Option<String>,
}

/// The `source` argument of a read (`findMany`, `findFirst`, `count`,
/// `aggregate`, `groupBy`, `explain`): a function returning the model's rows,
/// which the read takes in place of the model's table.
///
/// The schema, the name and the argument types name one function of the
/// engine's schema, as in [`CallRoutineParams`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FunctionSourceArgs {
    /// The function's schema, from `#[schema(...)]`; absent for one in the
    /// default schema.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    /// The function's name in the database.
    pub name: String,
    /// The PostgreSQL types of all the function's arguments, in order.
    #[serde(default)]
    pub arg_types: Vec<String>,
    /// The arguments to pass, by name, each in the shape a field of its type
    /// takes; one left out takes its default.
    #[serde(default)]
    pub args: Map<String, Value>,
}
