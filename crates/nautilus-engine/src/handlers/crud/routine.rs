//! The `callFunction` and `callProcedure` methods: a routine the schema
//! declares, called with its arguments by name.

use std::sync::Arc;

use nautilus_connector::Row;
use nautilus_core::Value;
use nautilus_dialect::Sql;
use nautilus_migrate::DatabaseProvider;
use nautilus_protocol::{
    CallRoutineParams, ProtocolError, ResultJson, RowFormat, RpcRequest, check_protocol_version,
};
use nautilus_schema::ir::{
    FunctionArgIr, FunctionIr, FunctionTypeIr, ModelIr, ResolvedFieldType, RoutineKind,
};
use serde_json::Value as JsonValue;

use crate::conversion::{
    CompositeSite, ValueHint, data_result, json_to_value, json_to_value_composite,
    json_to_value_field, normalize_rows_with_hints,
};
use crate::handlers::parse_params;
use crate::metadata::type_value_hint;
use crate::state::EngineState;

/// The column a function's result other than a model's rows comes back in.
const VALUE_COLUMN: &str = "value";

/// Handle `query.callFunction`.
pub(in crate::handlers) async fn handle_call_function(
    state: &EngineState,
    request: RpcRequest,
) -> Result<ResultJson, ProtocolError> {
    call_routine(state, request, RoutineKind::Function).await
}

/// Handle `query.callProcedure`.
pub(in crate::handlers) async fn handle_call_procedure(
    state: &EngineState,
    request: RpcRequest,
) -> Result<ResultJson, ProtocolError> {
    call_routine(state, request, RoutineKind::Procedure).await
}

async fn call_routine(
    state: &EngineState,
    request: RpcRequest,
    kind: RoutineKind,
) -> Result<ResultJson, ProtocolError> {
    let context = match kind {
        RoutineKind::Function => "callFunction",
        RoutineKind::Procedure => "callProcedure",
    };
    let params: CallRoutineParams = parse_params(&request, context)?;
    check_protocol_version(params.protocol_version)?;
    let format = RowFormat::for_version(params.protocol_version);
    if state.provider() != DatabaseProvider::Postgres {
        return Err(ProtocolError::InvalidParams(
            "Functions and procedures are PostgreSQL only".to_string(),
        ));
    }
    let routine = find_routine(
        state,
        kind,
        params.schema.as_deref(),
        &params.name,
        &params.arg_types,
    )?;
    let (call, values) = routine_call(state, routine, &params.args)?;
    let tx_id = params.transaction_id.as_deref();

    let returns = routine.returns.as_ref().unwrap_or(&FunctionTypeIr::Void);
    if kind == RoutineKind::Procedure || matches!(returns, FunctionTypeIr::Void) {
        let keyword = match kind {
            RoutineKind::Function => "SELECT FROM",
            RoutineKind::Procedure => "CALL",
        };
        let sql = Sql::raw(format!("{keyword} {call}"), values);
        state
            .execute_direct_affected_on(&sql, context, tx_id)
            .await?;
        return data_result(&Vec::<Row>::new(), format);
    }

    if let FunctionTypeIr::Rows { model, array, .. } = returns {
        let model = state.models().get(model).ok_or_else(|| {
            ProtocolError::InvalidParams(format!(
                "Function '{}' returns rows of '{model}', which the schema does not declare",
                routine.name
            ))
        })?;
        let ModelRowSelect {
            sql,
            aliases,
            hints,
        } = model_row_select(state, model, &call);
        let sql = Sql::raw(sql, values);
        let rows = state
            .execute_direct_query_on(&sql, context, tx_id)
            .await?
            .into_iter()
            .map(|row| row.restore_result_names(&aliases))
            .filter(|row| *array || row.iter().any(|(_, value)| !matches!(value, Value::Null)))
            .collect();
        let rows = normalize_rows_with_hints(rows, &hints)?;
        return data_result(&rows, format);
    }

    // A SQL type the schema cannot name may have no decoder: its text is
    // what every client can read.
    let cast = if matches!(returns, FunctionTypeIr::Sql(_)) {
        "::text"
    } else {
        ""
    };
    let sql = Sql::raw(format!("SELECT {call}{cast} AS \"{VALUE_COLUMN}\""), values);
    let rows = state.execute_direct_query_on(&sql, context, tx_id).await?;
    let rows = normalize_rows_with_hints(rows, &[value_hint(state, returns)])?;
    data_result(&rows, format)
}

/// The routine a request names by kind, schema, name and argument types.
pub(super) fn find_routine<'s>(
    state: &'s EngineState,
    kind: RoutineKind,
    schema: Option<&str>,
    name: &str,
    arg_types: &[String],
) -> Result<&'s FunctionIr, ProtocolError> {
    state
        .schema()
        .functions
        .iter()
        .find(|routine| {
            routine.kind == kind
                && routine.schema.as_deref() == schema
                && routine.name == name
                && routine.args.len() == arg_types.len()
                && routine
                    .args
                    .iter()
                    .zip(arg_types)
                    .all(|(arg, ty)| arg.ty.postgres_type() == *ty)
        })
        .filter(|routine| routine.is_client_callable())
        .ok_or_else(|| {
            let qualified = match schema {
                Some(schema) => format!("{schema}.{name}"),
                None => name.to_string(),
            };
            ProtocolError::InvalidParams(format!(
                "The schema declares no {} {qualified}({}) a client can call",
                kind.keyword(),
                arg_types.join(", ")
            ))
        })
}

/// Checks that the arguments `passed` names are the routine's, and that it
/// passes every argument that has no default.
pub(super) fn check_argument_names<'a>(
    routine: &FunctionIr,
    passed: impl Iterator<Item = &'a str> + Clone,
) -> Result<(), ProtocolError> {
    if let Some(unknown) = passed
        .clone()
        .find(|name| !routine.args.iter().any(|arg| arg.name == *name))
    {
        return Err(ProtocolError::InvalidParams(format!(
            "{} '{}' has no argument '{unknown}'",
            capitalized(routine.kind.keyword()),
            routine.name
        )));
    }
    if let Some(missing) = routine
        .args
        .iter()
        .find(|arg| arg.default.is_none() && !passed.clone().any(|name| name == arg.name))
    {
        return Err(ProtocolError::InvalidParams(format!(
            "Argument '{}' of {} '{}' has no default: pass it",
            missing.name,
            routine.kind.keyword(),
            routine.name
        )));
    }
    Ok(())
}

/// The arguments `args` passes, in declaration order, each converted as a
/// field of its type is.
pub(super) fn routine_arguments<'r>(
    state: &EngineState,
    routine: &'r FunctionIr,
    args: &serde_json::Map<String, JsonValue>,
) -> Result<Vec<(&'r FunctionArgIr, Value)>, ProtocolError> {
    check_argument_names(routine, args.keys().map(String::as_str))?;
    routine
        .args
        .iter()
        .filter_map(|arg| args.get(&arg.name).map(|json| (arg, json)))
        .map(|(arg, json)| {
            argument_value(state, arg, json)
                .map(|value| (arg, value))
                .map_err(|error| match error {
                    ProtocolError::InvalidParams(message) => {
                        ProtocolError::InvalidParams(format!("argument '{}': {message}", arg.name))
                    }
                    other => other,
                })
        })
        .collect()
}

/// The call `"schema"."name"("arg" => $1::type, ...)` with the arguments
/// `args` names, in declaration order, and the values to bind.
fn routine_call(
    state: &EngineState,
    routine: &FunctionIr,
    args: &serde_json::Map<String, JsonValue>,
) -> Result<(String, Vec<Value>), ProtocolError> {
    let arguments = routine_arguments(state, routine, args)?;
    let mut passed = Vec::with_capacity(arguments.len());
    let mut values = Vec::with_capacity(arguments.len());
    for (arg, value) in arguments {
        values.push(value);
        passed.push(format!(
            "{} => ${}::{}",
            quote(&arg.name),
            values.len(),
            arg.ty.postgres_type()
        ));
    }
    let name = match &routine.schema {
        Some(schema) => format!("{}.{}", quote(schema), quote(&routine.name)),
        None => quote(&routine.name),
    };
    Ok((format!("{name}({})", passed.join(", ")), values))
}

/// The value of one argument, converted as a field of its type is.
fn argument_value(
    state: &EngineState,
    arg: &FunctionArgIr,
    json: &JsonValue,
) -> Result<Value, ProtocolError> {
    if json.is_null() {
        return Ok(Value::Null);
    }
    let one = |json: &JsonValue, index: Option<usize>| -> Result<Value, ProtocolError> {
        match &arg.ty {
            FunctionTypeIr::Composite { db_name, .. } => {
                let composite = composite_type(state, db_name)?;
                json_to_value_composite(
                    json,
                    composite,
                    CompositeSite {
                        field: &arg.name,
                        index,
                    },
                )
            }
            FunctionTypeIr::Sql(_) => json_to_value(json),
            ty => match resolved_type(state, ty)? {
                Some(resolved) => json_to_value_field(json, &resolved),
                None => Err(ProtocolError::InvalidParams(format!(
                    "a {} cannot be passed from a client",
                    ty.postgres_type()
                ))),
            },
        }
    };
    if !arg.ty.is_array() {
        return one(json, None);
    }
    match json {
        JsonValue::Array(items) => items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                if item.is_null() {
                    Ok(Value::Null)
                } else {
                    one(item, Some(index))
                }
            })
            .collect::<Result<_, _>>()
            .map(Value::Array),
        other => Err(ProtocolError::InvalidParams(format!(
            "{other} is not a list; expected a list or null"
        ))),
    }
}

/// The field type a scalar or enum of a signature reads and writes as.
fn resolved_type(
    state: &EngineState,
    ty: &FunctionTypeIr,
) -> Result<Option<ResolvedFieldType>, ProtocolError> {
    Ok(match ty {
        FunctionTypeIr::Scalar { scalar, .. } => Some(ResolvedFieldType::Scalar(*scalar)),
        FunctionTypeIr::Enum { db_name, .. } => {
            let decl = state
                .schema()
                .enums
                .values()
                .find(|decl| decl.db_name == *db_name)
                .ok_or_else(|| {
                    ProtocolError::Internal(format!("enum type {db_name} is not in the schema"))
                })?;
            Some(ResolvedFieldType::Enum {
                enum_name: decl.logical_name.clone(),
                db_name: decl.db_name.clone(),
                variants: decl.variants.clone(),
                variant_mappings: Arc::clone(&decl.variant_mappings),
            })
        }
        FunctionTypeIr::Composite { db_name, .. } => {
            let composite = composite_type(state, db_name)?;
            Some(ResolvedFieldType::CompositeType {
                type_name: composite.logical_name.clone(),
                db_name: composite.db_name.clone(),
            })
        }
        _ => None,
    })
}

fn composite_type<'s>(
    state: &'s EngineState,
    db_name: &str,
) -> Result<&'s nautilus_schema::ir::CompositeTypeIr, ProtocolError> {
    state
        .schema()
        .composite_types
        .values()
        .find(|composite| composite.db_name == db_name)
        .ok_or_else(|| {
            ProtocolError::Internal(format!("composite type {db_name} is not in the schema"))
        })
}

/// The hint that decodes a function's result of type `ty`.
fn value_hint(state: &EngineState, ty: &FunctionTypeIr) -> Option<ValueHint> {
    let resolved = resolved_type(state, ty).ok().flatten()?;
    type_value_hint(
        &resolved,
        ty.is_array(),
        false,
        &state.schema().composite_types,
        state.uses_native_composite_types(),
    )
}

/// The `SELECT` of a model's columns from a call.
struct ModelRowSelect {
    sql: String,
    /// Each column's short alias and the name of the column of a `findMany`
    /// row it stands for.
    aliases: Vec<(String, Arc<str>)>,
    /// The hints that decode the columns.
    hints: Vec<Option<ValueHint>>,
}

/// `SELECT` of the model's columns from the call, each under a short alias.
fn model_row_select(state: &EngineState, model: &ModelIr, call: &str) -> ModelRowSelect {
    let metadata = state.model_metadata(model);
    let mut items = Vec::new();
    let mut aliases = Vec::new();
    let mut hints = Vec::new();
    for field in metadata.scalar_fields() {
        if field.is_omitted() {
            continue;
        }
        let alias = format!("c{}", items.len());
        items.push(format!(
            "\"t\".{} AS {}",
            quote(field.db_name()),
            quote(&alias)
        ));
        aliases.push((alias, Arc::from(field.marker().alias())));
        hints.push(field.hint());
    }
    ModelRowSelect {
        sql: format!("SELECT {} FROM {call} AS \"t\"", items.join(", ")),
        aliases,
        hints,
    }
}

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}
