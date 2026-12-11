//! `routines.js` and `routines.d.ts`: the `Functions` and `Procedures` the
//! client calls the schema's PostgreSQL routines through.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::Result;
use nautilus_schema::ir::{
    ClientProvider, FieldIr, ResolvedFieldType, RoutineKind, ScalarType, SchemaIr,
};
use serde::Serialize;
use tera::Context;

use super::templates::render;
use super::types::{input_base_ts_type, output_base_ts_type};
use crate::backend::LanguageBackend;
use crate::extension_types::ExtensionRegistry;
use crate::js::JsBackend;
use crate::routines::{ClientRoutine, ClientRoutines, RoutineMethod, RoutineReturn};

/// Names a class member cannot take: the constructor, and the property that
/// holds the client.
const RESERVED_METHODS: &[&str] = &["constructor", "client"];

#[derive(Serialize)]
struct ArgContext {
    /// The key the argument object takes: the argument name in the database.
    key: String,
    ts_type: String,
    required: bool,
    /// The JavaScript that writes `value` to the wire.
    serialize: String,
}

#[derive(Serialize)]
struct OverloadContext {
    /// The module function that runs this overload.
    function: String,
    rpc_method: &'static str,
    sql_name: String,
    schema: Option<String>,
    /// The PostgreSQL types of the arguments, as a JavaScript array.
    arg_types: String,
    args: Vec<ArgContext>,
    /// Whether the argument object may be left out: no argument is required.
    args_optional: bool,
    return_type: String,
    /// The JavaScript that reads the result from `result`, empty for none.
    decode: String,
    doc: Vec<String>,
    /// The keys a call must pass, and those it may, as JavaScript arrays.
    required_keys: String,
    all_keys: String,
    /// The model type a function returning rows is the source of reads of.
    source: Option<String>,
    /// The doc of the overload's `args`, which builds that source.
    source_doc: Vec<String>,
}

#[derive(Serialize)]
struct MethodContext {
    name: String,
    doc: Vec<String>,
    overloads: Vec<OverloadContext>,
    /// Whether an overload returns a model's rows, so the method takes `args`.
    has_sources: bool,
}

#[derive(Serialize)]
struct ModelImport {
    module: String,
    model: String,
}

#[derive(Serialize)]
struct ExtensionImport {
    module: String,
    types: Vec<String>,
}

#[derive(Default)]
struct Imports {
    models: BTreeMap<String, String>,
    enums: BTreeSet<String>,
    composites: BTreeSet<String>,
    extensions: BTreeMap<String, BTreeSet<String>>,
    /// The runtime helpers the decoders call.
    helpers: BTreeSet<&'static str>,
    shared_types: BTreeSet<&'static str>,
    interval: bool,
}

/// `routines.js` and `routines.d.ts`, or `None` when the schema has no
/// routine the client calls.
pub(crate) fn generate_js_routines(
    ir: &SchemaIr,
    routines: &ClientRoutines<'_>,
    registry: &ExtensionRegistry,
) -> Result<Option<(String, String)>> {
    if routines.is_empty() {
        return Ok(None);
    }
    let modules = crate::names::snake_model_names(ir.models.keys().map(String::as_str));
    let mut imports = Imports::default();
    let mut methods = |list: &[RoutineMethod<'_>], kind: RoutineKind| -> Vec<MethodContext> {
        let prefix = match kind {
            RoutineKind::Function => "_function",
            RoutineKind::Procedure => "_procedure",
        };
        list.iter()
            .map(|method| {
                let name = if RESERVED_METHODS.contains(&method.name.as_str()) {
                    format!("{}_", method.name)
                } else {
                    method.name.clone()
                };
                MethodContext {
                    doc: method_doc(method, kind),
                    has_sources: kind == RoutineKind::Function && method.has_sources(),
                    overloads: method
                        .overloads
                        .iter()
                        .enumerate()
                        .map(|(index, routine)| {
                            overload_context(
                                ir,
                                routine,
                                format!("{prefix}_{name}_{index}"),
                                &modules,
                                registry,
                                &mut imports,
                            )
                        })
                        .collect(),
                    name,
                }
            })
            .collect()
    };
    let functions = methods(&routines.functions, RoutineKind::Function);
    let procedures = methods(&routines.procedures, RoutineKind::Procedure);
    let overloaded = functions
        .iter()
        .chain(&procedures)
        .any(|method| method.overloads.len() > 1);
    if overloaded {
        imports.helpers.insert("dispatch");
    }
    let has_sources = functions.iter().any(|method| method.has_sources);

    let mut context = Context::new();
    crate::template::insert_protocol_version(&mut context);
    context.insert("functions", &functions);
    context.insert("has_sources", &has_sources);
    context.insert("procedures", &procedures);
    context.insert("helpers", &imports.helpers);
    context.insert("shared_types", &imports.shared_types);
    context.insert("has_interval", &imports.interval);
    context.insert(
        "has_type_imports",
        &(imports.interval
            || !imports.enums.is_empty()
            || !imports.composites.is_empty()
            || !imports.shared_types.is_empty()
            || !imports.extensions.is_empty()
            || !imports.models.is_empty()),
    );
    context.insert(
        "model_imports",
        &imports
            .models
            .into_iter()
            .map(|(model, module)| ModelImport { module, model })
            .collect::<Vec<_>>(),
    );
    context.insert("enum_imports", &imports.enums);
    context.insert("composite_imports", &imports.composites);
    context.insert(
        "extension_imports",
        &imports
            .extensions
            .into_iter()
            .map(|(module, types)| ExtensionImport {
                module,
                types: types.into_iter().collect(),
            })
            .collect::<Vec<_>>(),
    );
    let js = render("routines.js.tera", &context)?;
    let dts = render("routines.d.ts.tera", &context)?;
    Ok(Some((js, dts)))
}

fn overload_context(
    ir: &SchemaIr,
    routine: &ClientRoutine<'_>,
    function: String,
    modules: &HashMap<&str, String>,
    registry: &ExtensionRegistry,
    imports: &mut Imports,
) -> OverloadContext {
    let args: Vec<ArgContext> = routine
        .args
        .iter()
        .map(|arg| {
            note_types(&arg.field, registry, imports);
            let base = input_base_ts_type(&arg.field, registry);
            let serialize = match registry.type_for_field(&arg.field) {
                Some(ty) if arg.field.is_array => format!(
                    "value == null ? value : value.map(item => (item == null ? item : {}.toWireInput(item)))",
                    ty.type_name
                ),
                Some(ty) => format!("value == null ? value : {}.toWireInput(value)", ty.type_name),
                None => "_toWireValue(value)".to_string(),
            };
            imports.helpers.insert("toWireValue");
            ArgContext {
                key: arg.name.to_string(),
                ts_type: nullable(list_of(&arg.field, base)),
                required: arg.required,
                serialize,
            }
        })
        .collect();

    let (return_type, decode) = match &routine.returns {
        RoutineReturn::Nothing => ("void".to_string(), String::new()),
        RoutineReturn::Rows { model, many } => {
            let module = modules
                .get(model.as_str())
                .cloned()
                .unwrap_or_else(|| model.to_lowercase());
            imports.models.insert(model.clone(), module);
            if *many {
                (
                    format!("{model}Model[]"),
                    format!("(result?.data ?? []).map(row => _coerce{model}(row))"),
                )
            } else {
                imports.helpers.insert("firstRow");
                (
                    format!("{model}Model | null"),
                    format!("_firstRow(result, _coerce{model})"),
                )
            }
        }
        RoutineReturn::Value(field) => {
            note_types(field, registry, imports);
            imports.helpers.insert("valueOf");
            let base = output_base_ts_type(field, &ir.enums, registry);
            let return_type = nullable(list_of(field, base));
            let decode = match element_decoder(field, registry, &routine.ir.name, imports) {
                Some(element) => {
                    imports.helpers.insert("decode");
                    format!("_decode(_valueOf(result), {element}, {})", field.is_array)
                }
                None => "_valueOf(result)".to_string(),
            };
            (return_type, decode)
        }
    };

    let keys = |required_only: bool| -> String {
        js_list(
            routine
                .args
                .iter()
                .filter(|arg| !required_only || arg.required)
                .map(|arg| arg.name),
        )
    };
    let mut doc = vec![format!(
        "Call {} `{}`.",
        kind_name(routine.ir.kind),
        signature(routine)
    )];
    doc.extend(notes(routine.ir.kind, !routine.args.is_empty()));
    let source = match routine.ir.kind {
        RoutineKind::Function => routine.source_model(),
        RoutineKind::Procedure => None,
    };
    let source_doc = source
        .map(|model| {
            vec![
                format!(
                    "The call of `{}`, not run, to pass as the `source` of a `{model}` read.",
                    signature(routine)
                ),
                String::new(),
                "The read takes its rows from the function: `where`, ordering, pagination,"
                    .to_string(),
                "`include` and `select` apply to them.".to_string(),
            ]
        })
        .unwrap_or_default();
    OverloadContext {
        function,
        rpc_method: match routine.ir.kind {
            RoutineKind::Function => "query.callFunction",
            RoutineKind::Procedure => "query.callProcedure",
        },
        sql_name: routine.ir.name.clone(),
        schema: routine.ir.schema.clone(),
        arg_types: js_list(routine.arg_types.iter().map(String::as_str)),
        args_optional: routine.required_args().next().is_none(),
        args,
        return_type,
        decode,
        doc,
        required_keys: keys(true),
        all_keys: keys(false),
        source: source.map(|model| format!("{model}Model")),
        source_doc,
    }
}

/// The function that decodes one element of a value result, `None` when the
/// wire value is the client's.
fn element_decoder(
    field: &FieldIr,
    registry: &ExtensionRegistry,
    routine: &str,
    imports: &mut Imports,
) -> Option<String> {
    if let Some(ty) = registry.type_for_field(field) {
        return Some(format!("(item) => {}.from(item)", ty.type_name));
    }
    let ResolvedFieldType::Scalar(scalar) = &field.field_type else {
        return None;
    };
    let (helper, decoder) = match scalar {
        ScalarType::DateTime | ScalarType::DateTimeTz => (
            "coerceDateValue",
            format!("(item) => _coerceDateValue(item, {routine:?})"),
        ),
        ScalarType::Float | ScalarType::Float4 => {
            ("coerceFloatValue", "_coerceFloatValue".to_string())
        }
        ScalarType::Boolean => ("coerceBooleanValue", "_coerceBooleanValue".to_string()),
        ScalarType::Bytes => ("coerceBytesValue", "_coerceBytesValue".to_string()),
        ScalarType::Interval => {
            imports.interval = true;
            ("coerceIntervalValue", "_coerceIntervalValue".to_string())
        }
        _ => return None,
    };
    imports.helpers.insert(helper);
    Some(decoder)
}

fn note_types(field: &FieldIr, registry: &ExtensionRegistry, imports: &mut Imports) {
    if let Some(ty) = registry.type_for_field(field) {
        imports
            .extensions
            .entry(ty.extension.to_string())
            .or_default()
            .insert(ty.type_name.to_string());
        return;
    }
    match &field.field_type {
        ResolvedFieldType::Enum { enum_name, .. } => {
            imports.enums.insert(enum_name.clone());
        }
        ResolvedFieldType::CompositeType { type_name, .. } => {
            imports.composites.insert(type_name.clone());
        }
        ResolvedFieldType::Scalar(ScalarType::Json | ScalarType::Jsonb) => {
            imports.shared_types.insert("JsonValue");
        }
        ResolvedFieldType::Scalar(ScalarType::Hstore) => {
            imports.shared_types.insert("HstoreValue");
        }
        ResolvedFieldType::Scalar(ScalarType::Interval) => {
            imports.interval = true;
        }
        _ => {}
    }
}

fn method_doc(method: &RoutineMethod<'_>, kind: RoutineKind) -> Vec<String> {
    let routine = &method.overloads[0];
    let mut doc = if method.overloads.len() == 1 {
        vec![format!(
            "Call {} `{}`.",
            kind_name(kind),
            signature(routine)
        )]
    } else {
        let mut doc = vec![
            format!(
                "Call {} `{}`: the overload whose arguments the call names.",
                kind_name(kind),
                routine.ir.name
            ),
            String::new(),
        ];
        doc.extend(
            method
                .overloads
                .iter()
                .map(|routine| format!("- `{}`", signature(routine))),
        );
        doc
    };
    doc.extend(notes(
        kind,
        method
            .overloads
            .iter()
            .any(|routine| !routine.args.is_empty()),
    ));
    doc
}

fn notes(kind: RoutineKind, has_args: bool) -> Vec<String> {
    let mut lines = Vec::new();
    if kind == RoutineKind::Procedure {
        lines.extend([
            String::new(),
            "A procedure that runs `COMMIT` or `ROLLBACK` fails inside a transaction:".to_string(),
            "PostgreSQL ends a transaction only from a `CALL` made outside one.".to_string(),
        ]);
    }
    if has_args {
        lines.extend([
            String::new(),
            "An argument left out (or `undefined`) takes its default; `null` passes NULL."
                .to_string(),
        ]);
    }
    lines
}

fn kind_name(kind: RoutineKind) -> &'static str {
    match kind {
        RoutineKind::Function => "function",
        RoutineKind::Procedure => "procedure",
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

fn js_list<'a>(items: impl Iterator<Item = &'a str>) -> String {
    format!(
        "[{}]",
        items
            .map(|item| format!("{item:?}"))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

/// An array's elements may be NULL.
fn list_of(field: &FieldIr, base: String) -> String {
    if field.is_array {
        JsBackend.array_type(&nullable(base))
    } else {
        base
    }
}

fn nullable(ts_type: String) -> String {
    format!("{ts_type} | null")
}

/// The routines a JavaScript client calls.
pub(crate) fn js_routines(ir: &SchemaIr) -> ClientRoutines<'_> {
    crate::routines::client_routines(ir, ClientProvider::JavaScript)
}
