//! `src/routines.rs` of the Rust client: `client.functions()` and
//! `client.procedures()`, which run the schema's PostgreSQL routines on the
//! client's own connection. Required arguments are positional; a routine with
//! defaults returns a call to set them on before it is awaited, and so does a
//! function that returns rows, whose call is also the `source` of a read.

use std::collections::BTreeSet;

use anyhow::Result;
use heck::{ToPascalCase, ToSnakeCase};
use nautilus_schema::ir::{
    ClientProvider, FieldIr, FunctionTypeIr, ResolvedFieldType, RoutineKind, ScalarType, SchemaIr,
};
use serde::Serialize;
use tera::Context;

use super::TEMPLATES;
use super::fields::field_read_hint_expr;
use crate::extension_types::ExtensionRegistry;
use crate::names::rust_ident;
use crate::routines::{ClientRoutine, ClientRoutines, RoutineArg, RoutineReturn};
use crate::type_helpers::scalar_to_rust_type;

#[derive(Serialize)]
struct ArgContext {
    /// The parameter, or the setter of an argument with a default.
    name: String,
    /// What the parameter takes: `impl IntoArg<T>`.
    param_type: String,
    /// The `Option` the parameter converts into.
    option_type: String,
    /// The expression that turns the parameter, already an `Option`, into a
    /// `Value`.
    to_value: String,
    wire_name: String,
    sql_type: String,
    /// `name type` as the schema writes it.
    declaration: String,
}

#[derive(Serialize)]
struct RoutineContext {
    method: String,
    doc: Vec<String>,
    /// The call a routine with defaults returns; empty for one without.
    call_struct: String,
    is_procedure: bool,
    target: String,
    required: Vec<ArgContext>,
    optional: Vec<ArgContext>,
    return_type: String,
    /// `rows`, `row`, `value`, `list` or `nothing`: how the result is read.
    result_kind: &'static str,
    /// The model of `rows` and `row`.
    model: String,
    /// The value hint of `value` and `list`.
    hint: String,
    /// The element type of `list`, the value type of `value`.
    value_type: String,
    /// How `value` and `list` select the result: `call`, `call::text` or
    /// `to_jsonb(call)`.
    select: &'static str,
    /// The model of a function that returns rows, whose call is the `source`
    /// of that model's reads; empty for another routine.
    source_model: String,
    /// The function's schema, name and parameters as Rust literals, for its
    /// `source`.
    sql_schema: String,
    sql_name: String,
    params: String,
}

#[derive(Serialize)]
struct CompositeContext {
    function: String,
    type_name: String,
    db_name: String,
    fields: Vec<String>,
}

/// `src/routines.rs`, or `None` when the schema has no routine the client
/// calls.
pub(crate) fn generate_rust_routines(
    ir: &SchemaIr,
    routines: &ClientRoutines<'_>,
    is_async: bool,
    extensions: &ExtensionRegistry,
) -> Result<Option<String>> {
    if routines.is_empty() {
        return Ok(None);
    }
    let mut composites = BTreeSet::new();
    let mut contexts = |list: &[crate::routines::RoutineMethod<'_>]| -> Vec<RoutineContext> {
        list.iter()
            .flat_map(|method| &method.overloads)
            .map(|routine| routine_context(routine, extensions, &mut composites))
            .collect()
    };
    let functions = contexts(&routines.functions);
    let procedures = contexts(&routines.procedures);

    let composite_contexts: Vec<CompositeContext> = composites
        .into_iter()
        .filter_map(|name: String| ir.composite_types.get(&name))
        .map(|composite| CompositeContext {
            function: format!("{}_value", composite.logical_name.to_snake_case()),
            type_name: composite.logical_name.clone(),
            db_name: composite.db_name.clone(),
            fields: composite
                .fields
                .iter()
                .map(|field| rust_ident(&field.logical_name.to_snake_case()))
                .collect(),
        })
        .collect();

    let mut context = Context::new();
    context.insert("is_async", &is_async);
    context.insert("functions", &functions);
    context.insert("procedures", &procedures);
    context.insert("composites", &composite_contexts);
    context.insert(
        "uses_list",
        &functions.iter().any(|f| f.result_kind == "list"),
    );
    context.insert(
        "uses_value",
        &functions
            .iter()
            .any(|f| matches!(f.result_kind, "value" | "list")),
    );
    context.insert(
        "uses_rows",
        &functions
            .iter()
            .any(|f| matches!(f.result_kind, "rows" | "row")),
    );
    context.insert(
        "uses_sources",
        &functions.iter().any(|f| !f.source_model.is_empty()),
    );
    TEMPLATES
        .render("routines.tera", &context)
        .map(Some)
        .map_err(|error| anyhow::anyhow!("Failed to render routines.rs: {error:?}"))
}

fn routine_context(
    routine: &ClientRoutine<'_>,
    extensions: &ExtensionRegistry,
    composites: &mut BTreeSet<String>,
) -> RoutineContext {
    let is_procedure = routine.ir.kind == RoutineKind::Procedure;
    let method = rust_ident(&routine.ir.client_method_name(ClientProvider::Rust));
    let mut arg = |arg: &RoutineArg<'_>| -> ArgContext {
        let element = element_type(&arg.field, extensions);
        let composite = match &arg.field.field_type {
            ResolvedFieldType::CompositeType { type_name, .. } => {
                composites.insert(type_name.clone());
                Some(format!("{}_value", type_name.to_snake_case()))
            }
            _ => None,
        };
        let element_value = composite.unwrap_or_else(|| "nautilus_core::Value::from".to_string());
        let (param_type, to_value) = if arg.field.is_array {
            (
                format!("impl IntoArg<Vec<{element}>>"),
                format!(
                    "value.map_or(nautilus_core::Value::Null, |items| nautilus_core::Value::Array(items.into_iter().map({element_value}).collect()))"
                ),
            )
        } else {
            (
                format!("impl IntoArg<{element}>"),
                format!("value.map_or(nautilus_core::Value::Null, {element_value})"),
            )
        };
        let mut name = rust_ident(&arg.name.to_snake_case());
        if matches!(name.as_str(), "call" | "source") {
            name.push('_');
        }
        ArgContext {
            name,
            option_type: if arg.field.is_array {
                format!("Option<Vec<{element}>>")
            } else {
                format!("Option<{element}>")
            },
            param_type,
            to_value,
            wire_name: arg.name.to_string(),
            sql_type: arg_sql_type(routine, arg.name),
            declaration: format!("{} {}", arg.name, arg_sql_type(routine, arg.name)),
        }
    };
    let required: Vec<ArgContext> = routine.required_args().map(&mut arg).collect();
    let optional: Vec<ArgContext> = routine.optional_args().map(&mut arg).collect();
    let source_model = if is_procedure {
        None
    } else {
        routine.source_model()
    };

    let mut context = RoutineContext {
        call_struct: if optional.is_empty() && source_model.is_none() {
            String::new()
        } else {
            format!(
                "{}{}Call",
                routine
                    .ir
                    .client_method_name(ClientProvider::Rust)
                    .to_pascal_case(),
                if is_procedure {
                    "Procedure"
                } else {
                    "Function"
                }
            )
        },
        doc: doc(routine, !optional.is_empty(), source_model),
        method,
        is_procedure,
        target: target(routine),
        required,
        optional,
        return_type: "()".to_string(),
        result_kind: "nothing",
        model: String::new(),
        hint: "None".to_string(),
        value_type: String::new(),
        select: "call",
        source_model: source_model.unwrap_or_default().to_string(),
        sql_schema: routine
            .ir
            .schema
            .as_ref()
            .map_or_else(|| "None".to_string(), |schema| format!("Some({schema:?})")),
        sql_name: format!("{:?}", routine.ir.name),
        params: format!(
            "&[{}]",
            routine
                .ir
                .args
                .iter()
                .zip(&routine.arg_types)
                .map(|(arg, ty)| format!("({:?}, {ty:?})", arg.name))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    match &routine.returns {
        RoutineReturn::Nothing => {}
        RoutineReturn::Rows { model, many } => {
            context.model = format!("crate::{model}");
            if *many {
                context.result_kind = "rows";
                context.return_type = format!("Vec<crate::{model}>");
            } else {
                context.result_kind = "row";
                context.return_type = format!("Option<crate::{model}>");
            }
        }
        RoutineReturn::Value(field) => {
            let element = element_type(field, extensions);
            context.value_type = element.clone();
            context.hint = field_read_hint_expr(field);
            if matches!(field.field_type, ResolvedFieldType::CompositeType { .. }) {
                context.select = "to_jsonb";
                context.hint = "None".to_string();
            } else if matches!(routine.ir.returns, Some(FunctionTypeIr::Sql(_))) {
                context.select = "text";
            }
            if field.is_array {
                context.result_kind = "list";
                context.return_type = format!("Option<Vec<Option<{element}>>>");
            } else {
                context.result_kind = "value";
                context.return_type = format!("Option<{element}>");
            }
        }
    }
    context
}

/// The Rust type of one value of `field`.
fn element_type(field: &FieldIr, extensions: &ExtensionRegistry) -> String {
    match &field.field_type {
        ResolvedFieldType::Scalar(scalar) => scalar_to_rust_type(scalar, extensions),
        ResolvedFieldType::Enum { enum_name, .. } => format!("crate::{enum_name}"),
        ResolvedFieldType::CompositeType { type_name, .. } => format!("crate::{type_name}"),
        ResolvedFieldType::Relation(_) => scalar_to_rust_type(&ScalarType::Json, extensions),
    }
}

fn arg_sql_type(routine: &ClientRoutine<'_>, name: &str) -> String {
    routine
        .ir
        .args
        .iter()
        .zip(&routine.arg_types)
        .find(|(arg, _)| arg.name == name)
        .map(|(_, ty)| ty.clone())
        .unwrap_or_default()
}

/// The routine as a call names it: `"schema"."name"`, or `"name"`.
fn target(routine: &ClientRoutine<'_>) -> String {
    let quote = |name: &str| format!("\"{}\"", name.replace('"', "\"\""));
    match &routine.ir.schema {
        Some(schema) => format!("{}.{}", quote(schema), quote(&routine.ir.name)),
        None => quote(&routine.ir.name),
    }
}

fn doc(routine: &ClientRoutine<'_>, has_defaults: bool, source_model: Option<&str>) -> Vec<String> {
    let kind = match routine.ir.kind {
        RoutineKind::Function => "function",
        RoutineKind::Procedure => "procedure",
    };
    let signature = format!(
        "{}({})",
        routine.ir.name,
        routine
            .ir
            .args
            .iter()
            .map(|arg| {
                let default = if arg.default.is_some() { " = ..." } else { "" };
                format!("{} {}{default}", arg.name, arg.ty.postgres_type())
            })
            .collect::<Vec<_>>()
            .join(", ")
    );
    let mut lines = vec![format!("Calls {kind} `{signature}`.")];
    if routine.ir.kind == RoutineKind::Procedure {
        lines.extend([
            String::new(),
            "A procedure that runs `COMMIT` or `ROLLBACK` fails inside a transaction:".to_string(),
            "PostgreSQL ends a transaction only from a `CALL` made outside one.".to_string(),
        ]);
    }
    if has_defaults {
        lines.extend([
            String::new(),
            "The arguments with a default are set on the call it returns; one left".to_string(),
            "unset takes its default.".to_string(),
        ]);
    }
    if let Some(model) = source_model {
        lines.extend([
            String::new(),
            format!("The `source()` of the call it returns is the `source` of a `{model}` read,"),
            "which takes its rows from the function.".to_string(),
        ]);
    }
    if !routine.args.is_empty() {
        lines.extend([String::new(), "`None` passes NULL.".to_string()]);
    }
    lines
}

/// The routines a Rust client calls.
pub(crate) fn rust_routines(ir: &SchemaIr) -> ClientRoutines<'_> {
    crate::routines::client_routines(ir, ClientProvider::Rust)
}

/// Whether a function the Rust client calls returns rows of `model`, so the
/// model needs the decoder of such rows.
pub(super) fn returns_rows_of(ir: &SchemaIr, model: &str) -> bool {
    rust_routines(ir).functions.iter().any(|method| {
        method.overloads.iter().any(|routine| {
            matches!(&routine.returns, RoutineReturn::Rows { model: name, .. } if name == model)
        })
    })
}
