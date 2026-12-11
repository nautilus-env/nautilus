//! `Functions.java` and `Procedures.java`: the classes the client calls the
//! schema's PostgreSQL routines through. Required arguments are positional;
//! the ones with a default are set on an `Args` object a `Consumer` fills.

use std::collections::BTreeSet;

use anyhow::Result;
use heck::{ToLowerCamelCase, ToUpperCamelCase};
use nautilus_schema::ir::{ClientProvider, FieldIr, ResolvedFieldType, RoutineKind, SchemaIr};
use serde::Serialize;
use tera::Context;

use super::config::JavaConfig;
use super::java_source_path;
use super::readers::array_element_reader;
use super::templates::render;
use crate::GeneratedFile;
use crate::java::type_mapper::field_base_type;
use crate::routines::{ClientRoutine, ClientRoutines, RoutineMethod, RoutineReturn};

/// Locals of a generated method a positional parameter must not shadow.
const RESERVED_PARAMETERS: &[&str] = &["entry", "extra", "optional", "result", "value", "wire"];

#[derive(Serialize)]
struct ParamContext {
    /// The Java parameter, or the setter of an optional argument.
    name: String,
    java_type: String,
    /// The argument name in the database.
    wire_name: String,
    /// `name type` as the schema writes it, for the setter's doc.
    declaration: String,
}

#[derive(Serialize)]
struct OverloadContext {
    doc: Vec<String>,
    /// The result type, `void` for none.
    return_type: String,
    /// The type the async client returns.
    future_type: String,
    params: Vec<ParamContext>,
    optional: Vec<ParamContext>,
    /// The class of the optional arguments, when there are any.
    args_class: Option<String>,
    rpc_method: &'static str,
    /// Java literals.
    schema: String,
    sql_name: String,
    arg_types: String,
    /// The expression that reads the result from `result`, empty for none.
    decode: String,
    /// The model a function returning rows is the source of reads of.
    source: Option<String>,
    /// The doc of the overload's `args`, which builds that source.
    source_doc: Vec<String>,
}

#[derive(Serialize)]
struct MethodContext {
    name: String,
    overloads: Vec<OverloadContext>,
    /// The field whose `args` builds the sources, for a function an overload
    /// of which returns rows, and the class of that field.
    source_field: Option<String>,
    source_class: String,
    /// The routine's name in the database.
    sql_name: String,
}

/// The source files of the routine classes, none when the schema has no
/// routine the client calls.
pub(super) fn generate_java_routines(
    config: &JavaConfig,
    routines: &ClientRoutines<'_>,
) -> Result<Vec<GeneratedFile>> {
    let mut files = Vec::new();
    for (kind, list, class_name, summary) in [
        (
            RoutineKind::Function,
            &routines.functions,
            "Functions",
            "The schema's PostgreSQL functions, each called in the database.",
        ),
        (
            RoutineKind::Procedure,
            &routines.procedures,
            "Procedures",
            "The schema's PostgreSQL procedures, each run with {@code CALL}.",
        ),
    ] {
        if list.is_empty() {
            continue;
        }
        let mut imports = BTreeSet::from([
            "com.fasterxml.jackson.databind.JsonNode".to_string(),
            "com.fasterxml.jackson.databind.node.ArrayNode".to_string(),
            "com.fasterxml.jackson.databind.node.ObjectNode".to_string(),
            format!("{}.internal.JsonSupport", config.root_package),
            format!("{}.internal.RpcCaller", config.root_package),
            "java.util.List".to_string(),
        ]);
        if config.is_async {
            imports.insert("java.util.concurrent.CompletableFuture".to_string());
        }
        let methods: Vec<MethodContext> = list
            .iter()
            .map(|method| method_context(config, method, kind, &mut imports))
            .collect();
        let has_optional = methods
            .iter()
            .flat_map(|method| &method.overloads)
            .any(|o| o.args_class.is_some());
        if has_optional {
            imports.insert("java.util.LinkedHashMap".to_string());
            imports.insert("java.util.Map".to_string());
            imports.insert("java.util.function.Consumer".to_string());
        }
        let has_sources = methods.iter().any(|method| method.source_field.is_some());
        if has_sources {
            imports.insert(format!("{}.internal.FunctionSource", config.root_package));
        }
        let has_values = methods
            .iter()
            .flat_map(|method| &method.overloads)
            .any(|o| o.decode.contains("Value("));
        if has_values {
            imports.insert("java.util.ArrayList".to_string());
            imports.insert("java.util.Collections".to_string());
            imports.insert("java.util.function.Function".to_string());
        }

        let mut context = Context::new();
        context.insert("package_name", &config.root_package);
        context.insert("imports", &imports);
        context.insert("class_name", class_name);
        context.insert("summary", summary);
        context.insert("methods", &methods);
        context.insert("is_async", &config.is_async);
        context.insert("has_values", &has_values);
        context.insert("has_sources", &has_sources);
        files.push((
            java_source_path(
                &config.root_package,
                "client",
                &format!("{class_name}.java"),
            ),
            render("java_routines.tera", &context)?,
        ));
    }
    Ok(files)
}

fn method_context(
    config: &JavaConfig,
    method: &RoutineMethod<'_>,
    kind: RoutineKind,
    imports: &mut BTreeSet<String>,
) -> MethodContext {
    let name = crate::names::java_ident(&method.name);
    let overloaded = method.overloads.len() > 1;
    let source_field = (kind == RoutineKind::Function && method.has_sources()).then(|| {
        if name == "client" {
            format!("{name}_")
        } else {
            name.clone()
        }
    });
    MethodContext {
        source_field,
        source_class: format!("{}Function", method.name.to_upper_camel_case()),
        sql_name: method.overloads[0].ir.name.clone(),
        overloads: method
            .overloads
            .iter()
            .enumerate()
            .map(|(index, routine)| {
                let args_class = routine.optional_args().next().map(|_| {
                    let stem = format!("{}Args", method.name.to_upper_camel_case());
                    if overloaded {
                        format!("{stem}{}", index + 1)
                    } else {
                        stem
                    }
                });
                overload_context(config, routine, kind, args_class, imports)
            })
            .collect(),
        name,
    }
}

fn overload_context(
    config: &JavaConfig,
    routine: &ClientRoutine<'_>,
    kind: RoutineKind,
    args_class: Option<String>,
    imports: &mut BTreeSet<String>,
) -> OverloadContext {
    let mut param = |arg: &crate::routines::RoutineArg<'_>| -> ParamContext {
        let mut name = crate::names::java_ident(&arg.name.to_lower_camel_case());
        if arg.required && RESERVED_PARAMETERS.contains(&name.as_str()) {
            name.push('_');
        }
        ParamContext {
            name,
            java_type: java_type(config, &arg.field, imports),
            wire_name: arg.name.to_string(),
            declaration: routine
                .ir
                .args
                .iter()
                .find(|declared| declared.name == arg.name)
                .map(|declared| format!("{} {}", declared.name, declared.ty.postgres_type()))
                .unwrap_or_default(),
        }
    };
    let params: Vec<ParamContext> = routine.required_args().map(&mut param).collect();
    let optional: Vec<ParamContext> = routine.optional_args().map(&mut param).collect();

    let (return_type, decode) = match &routine.returns {
        RoutineReturn::Nothing => ("void".to_string(), String::new()),
        RoutineReturn::Rows { model, many } => {
            imports.insert(format!("{}.model.{model}", config.root_package));
            if *many {
                (
                    format!("List<{model}>"),
                    format!("JsonSupport.dataList(result, {model}::fromJsonNode)"),
                )
            } else {
                (
                    model.clone(),
                    format!(
                        "JsonSupport.asObject(JsonSupport.firstDataRow(result), {model}::fromJsonNode)"
                    ),
                )
            }
        }
        RoutineReturn::Value(field) => {
            let element = element_type(config, field, imports);
            let reader = element_reader(config, field, &element, &routine.ir.name);
            if field.is_array {
                (
                    format!("List<{element}>"),
                    format!("listValue(result, {reader})"),
                )
            } else {
                (element, format!("singleValue(result, {reader})"))
            }
        }
    };

    let mut doc = vec![format!(
        "Calls {} {{@code {}}}.",
        match kind {
            RoutineKind::Function => "function",
            RoutineKind::Procedure => "procedure",
        },
        signature(routine)
    )];
    if kind == RoutineKind::Procedure {
        doc.extend([
            String::new(),
            "<p>A procedure that runs {@code COMMIT} or {@code ROLLBACK} fails inside a"
                .to_string(),
            "transaction: PostgreSQL ends a transaction only from a {@code CALL} made outside one."
                .to_string(),
        ]);
    }
    if !routine.args.is_empty() {
        doc.extend([
            String::new(),
            if optional.is_empty() {
                "<p>{@code null} passes NULL.".to_string()
            } else {
                "<p>An optional argument left unset takes its default; {@code null} passes NULL."
                    .to_string()
            },
        ]);
    }

    let source = match kind {
        RoutineKind::Function => routine.source_model().map(str::to_string),
        RoutineKind::Procedure => None,
    };
    let source_doc = source
        .as_ref()
        .map(|model| {
            vec![
                format!("The call of {{@code {}}}, not run: the", signature(routine)),
                format!(
                    "{{@code source}} of a {{@code {model}}} read, which takes its rows from the"
                ),
                "function; {@code where}, ordering, pagination, {@code include} and".to_string(),
                "{@code select} apply to them.".to_string(),
            ]
        })
        .unwrap_or_default();
    let future_type = match return_type.as_str() {
        "void" => "CompletableFuture<Void>".to_string(),
        other => format!("CompletableFuture<{other}>"),
    };
    OverloadContext {
        doc,
        return_type,
        future_type,
        params,
        optional,
        args_class,
        rpc_method: match routine.ir.kind {
            RoutineKind::Function => "query.callFunction",
            RoutineKind::Procedure => "query.callProcedure",
        },
        schema: routine
            .ir
            .schema
            .as_ref()
            .map_or_else(|| "null".to_string(), |schema| format!("{schema:?}")),
        sql_name: format!("{:?}", routine.ir.name),
        arg_types: format!(
            "List.of({})",
            routine
                .arg_types
                .iter()
                .map(|ty| format!("{ty:?}"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        decode,
        source,
        source_doc,
    }
}

/// The Java type of a parameter: the element type, in a `List` for an array.
fn java_type(config: &JavaConfig, field: &FieldIr, imports: &mut BTreeSet<String>) -> String {
    let element = element_type(config, field, imports);
    if field.is_array {
        format!("List<{element}>")
    } else {
        element
    }
}

fn element_type(config: &JavaConfig, field: &FieldIr, imports: &mut BTreeSet<String>) -> String {
    let (ty, type_imports) = field_base_type(field, &config.root_package, "", &config.extensions);
    imports.extend(type_imports);
    ty
}

/// The `Function<JsonNode, T>` that reads one element of a value result.
fn element_reader(config: &JavaConfig, field: &FieldIr, element: &str, routine: &str) -> String {
    if config.extensions.type_for_field(field).is_some() {
        return format!("{element}::fromJsonNode");
    }
    match &field.field_type {
        ResolvedFieldType::Scalar(scalar) => array_element_reader(scalar, routine),
        ResolvedFieldType::Enum { enum_name, .. } => {
            format!("value -> JsonSupport.asEnum(value, {enum_name}.class)")
        }
        ResolvedFieldType::CompositeType { type_name, .. } => {
            format!("value -> JsonSupport.asObject(value, {type_name}::fromJsonNode)")
        }
        ResolvedFieldType::Relation(_) => "JsonSupport::asJsonNode".to_string(),
    }
}

/// The header as the schema writes it.
fn signature(routine: &ClientRoutine<'_>) -> String {
    format!(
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
    )
}

/// The routines a Java client calls.
pub(super) fn java_routines(ir: &SchemaIr) -> ClientRoutines<'_> {
    crate::routines::client_routines(ir, ClientProvider::Java)
}
