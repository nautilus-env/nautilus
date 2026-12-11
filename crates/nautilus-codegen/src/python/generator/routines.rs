//! `routines.py`: the `Functions` and `Procedures` the client calls the
//! schema's PostgreSQL routines through.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::Result;
use heck::ToUpperCamelCase;
use nautilus_schema::ir::{ClientProvider, FieldIr, ResolvedFieldType, RoutineKind, SchemaIr};
use serde::Serialize;
use tera::Context;

use super::fields::wire_coercer;
use super::templates::render;
use super::types::{input_base_python_type, output_base_python_type};
use crate::extension_types::ExtensionRegistry;
use crate::routines::{ClientRoutine, ClientRoutines, RoutineMethod, RoutineReturn};

/// The names a signature may use that `routines.py` imports, with the line
/// that imports each.
const TYPE_IMPORTS: &[(&str, &str)] = &[
    ("Date", "from datetime import date as Date"),
    ("datetime", "from datetime import datetime"),
    ("Time", "from datetime import time as Time"),
    ("timedelta", "from datetime import timedelta"),
    ("Decimal", "from decimal import Decimal"),
    ("UUID", "from uuid import UUID"),
    ("IPvAnyInterface", "from pydantic import IPvAnyInterface"),
    ("IPvAnyNetwork", "from pydantic import IPvAnyNetwork"),
];

/// The names of `_internal.codec` a signature may use.
const CODEC_TYPES: &[&str] = &["HstoreValue", "Interval", "JsonValue"];

#[derive(Clone, Serialize)]
struct ArgContext {
    /// The keyword the method takes.
    name: String,
    /// The argument name in the database.
    wire_name: String,
    python_type: String,
    required: bool,
    /// The expression that writes the value of `name` to the wire.
    serialize: String,
}

#[derive(Clone, Serialize)]
struct OverloadContext {
    /// The method that runs this overload: the public one, or a private one
    /// the public one picks.
    impl_name: String,
    rpc_method: &'static str,
    sql_name: String,
    schema: Option<String>,
    /// The PostgreSQL types of the arguments, as a Python list.
    arg_types: String,
    args: Vec<ArgContext>,
    return_type: String,
    returns_nothing: bool,
    /// Whether `decode` reads `_value`, the one value of the result, rather
    /// than `_result`.
    reads_value: bool,
    decode: String,
    signature: String,
    /// The sets of argument names a call must pass, and those it may.
    required_set: String,
    all_set: String,
    all_names: Vec<String>,
}

#[derive(Serialize)]
struct MethodContext {
    name: String,
    /// The public method's docstring, quotes included.
    docstring: String,
    overloads: Vec<OverloadContext>,
    /// Whether an overload returns a model's rows: the method is then an
    /// object of class `class_name` that is called, and whose `args` builds
    /// the `source` of a read.
    has_sources: bool,
    class_name: String,
    class_docstring: String,
    source_docstring: String,
    /// The overloads that return a model's rows, as `args` builds them.
    sources: Vec<OverloadContext>,
}

#[derive(Serialize)]
struct ModelImport {
    module: String,
    model: String,
}

#[derive(Serialize)]
struct ExtensionImport {
    module: String,
    symbols: Vec<String>,
}

/// What the signatures and decoders use.
#[derive(Default)]
struct Imports {
    models: BTreeMap<String, String>,
    enums: BTreeSet<String>,
    composites: BTreeSet<String>,
    extensions: BTreeMap<String, BTreeSet<String>>,
    /// Every identifier in a type or an expression the file writes.
    names: BTreeSet<String>,
}

impl Imports {
    fn note(&mut self, code: &str) {
        self.names.extend(
            code.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .filter(|token| !token.is_empty())
                .map(str::to_string),
        );
    }
}

/// `routines.py`, or `None` when the schema has no routine the client calls.
pub(crate) fn generate_python_routines(
    ir: &SchemaIr,
    routines: &ClientRoutines<'_>,
    is_async: bool,
    registry: &ExtensionRegistry,
) -> Result<Option<String>> {
    if routines.is_empty() {
        return Ok(None);
    }
    let modules = crate::names::snake_model_names(ir.models.keys().map(String::as_str));
    let mut imports = Imports::default();
    let mut methods = |list: &[RoutineMethod<'_>], kind: RoutineKind| -> Vec<MethodContext> {
        list.iter()
            .map(|method| {
                let name = routine_ident(&method.name);
                let overloaded = method.overloads.len() > 1;
                let overloads: Vec<OverloadContext> = method
                    .overloads
                    .iter()
                    .enumerate()
                    .map(|(index, routine)| {
                        let impl_name = if overloaded {
                            format!("_{}_{index}", method.name)
                        } else {
                            name.clone()
                        };
                        overload_context(ir, routine, impl_name, &modules, registry, &mut imports)
                    })
                    .collect();
                let sources: Vec<OverloadContext> = method
                    .overloads
                    .iter()
                    .zip(&overloads)
                    .enumerate()
                    .filter_map(|(index, (routine, context))| {
                        routine.source_model().map(|model| OverloadContext {
                            impl_name: format!("_args_{index}"),
                            return_type: format!("FunctionSource[{model}]"),
                            ..context.clone()
                        })
                    })
                    .collect();
                let models: BTreeSet<&str> = method
                    .overloads
                    .iter()
                    .filter_map(ClientRoutine::source_model)
                    .collect();
                MethodContext {
                    docstring: docstring(method, kind),
                    has_sources: !sources.is_empty(),
                    class_name: format!("_{}Function", method.name.to_upper_camel_case()),
                    class_docstring: format!(
                        "\"\"\"Function ``{}``: call it, or pass ``.args(...)`` as the ``source`` of a read.\"\"\"",
                        method.overloads[0].ir.name
                    ),
                    source_docstring: source_docstring(&models),
                    sources,
                    overloads,
                    name,
                }
            })
            .collect()
    };
    let mut functions = methods(&routines.functions, RoutineKind::Function);
    let procedures = methods(&routines.procedures, RoutineKind::Procedure);
    let mut class_names = BTreeSet::new();
    for method in functions.iter_mut().filter(|method| method.has_sources) {
        if !class_names.insert(method.class_name.clone()) {
            method.class_name = format!("_Function_{}", method.name);
            class_names.insert(method.class_name.clone());
        }
    }

    let mut context = Context::new();
    context.insert("is_async", &is_async);
    context.insert(
        "has_sources",
        &functions.iter().any(|method| method.has_sources),
    );
    context.insert("uses_cast", &imports.names.contains("cast"));
    context.insert(
        "has_overloads",
        &functions
            .iter()
            .chain(&procedures)
            .any(|method| method.overloads.len() > 1),
    );
    context.insert("functions", &functions);
    context.insert("procedures", &procedures);
    context.insert(
        "type_imports",
        &TYPE_IMPORTS
            .iter()
            .filter(|(name, _)| imports.names.contains(*name))
            .map(|(_, line)| *line)
            .collect::<Vec<_>>(),
    );
    let mut codec: Vec<String> = CODEC_TYPES
        .iter()
        .filter(|name| imports.names.contains(**name))
        .map(|name| name.to_string())
        .collect();
    codec.extend(
        imports
            .names
            .iter()
            .filter_map(|name| name.strip_prefix('_'))
            .filter(|name| {
                name.starts_with("coerce_")
                    || matches!(
                        *name,
                        "named_decoder" | "list_input_serializer" | "serialize_wire_value"
                    )
            })
            .map(|name| format!("{name} as _{name}")),
    );
    context.insert("codec_imports", &codec);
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
            .map(|(module, symbols)| ExtensionImport {
                module,
                symbols: symbols.into_iter().collect(),
            })
            .collect::<Vec<_>>(),
    );
    render("routines.py.tera", &context).map(Some)
}

fn overload_context(
    ir: &SchemaIr,
    routine: &ClientRoutine<'_>,
    impl_name: String,
    modules: &HashMap<&str, String>,
    registry: &ExtensionRegistry,
    imports: &mut Imports,
) -> OverloadContext {
    let args: Vec<ArgContext> = routine
        .args
        .iter()
        .map(|arg| {
            let name = routine_ident(arg.name);
            let base = input_base_python_type(&arg.field, &ir.enums, registry);
            note_types(&arg.field, registry, imports);
            let serialize = match registry.type_for_field(&arg.field) {
                Some(ty) if arg.field.is_array => format!(
                    "None if {name} is None else _list_input_serializer({}.to_wire_input)({name})",
                    ty.type_name
                ),
                Some(ty) => format!(
                    "None if {name} is None else {}.to_wire_input({name})",
                    ty.type_name
                ),
                None => format!("_serialize_wire_value({name})"),
            };
            let python_type = optional(list_of(&arg.field, base));
            imports.note(&python_type);
            imports.note(&serialize);
            ArgContext {
                python_type,
                serialize,
                name,
                wire_name: arg.name.to_string(),
                required: arg.required,
            }
        })
        .collect();

    let (return_type, decode, reads_value) = match &routine.returns {
        RoutineReturn::Nothing => ("None".to_string(), String::new(), false),
        RoutineReturn::Rows { model, many } => {
            let module = modules
                .get(model.as_str())
                .cloned()
                .unwrap_or_else(|| model.to_lowercase());
            imports.models.insert(model.clone(), module.clone());
            if *many {
                (
                    format!("List[{model}]"),
                    format!("_{module}_models(_result)"),
                    false,
                )
            } else {
                (
                    format!("Optional[{model}]"),
                    format!("_{module}_first(_result)"),
                    false,
                )
            }
        }
        RoutineReturn::Value(field) => {
            note_types(field, registry, imports);
            let base = output_base_python_type(field, &ir.enums, registry);
            let return_type = optional(list_of(field, base.clone()));
            let decode = value_decoder(
                field,
                &base,
                &return_type,
                registry,
                routine.ir.name.as_str(),
            );
            imports.note(&return_type);
            imports.note(&decode);
            (return_type, decode, true)
        }
    };

    let names = |required_only: bool| -> Vec<String> {
        routine
            .args
            .iter()
            .filter(|arg| !required_only || arg.required)
            .map(|arg| routine_ident(arg.name))
            .collect()
    };
    OverloadContext {
        impl_name,
        rpc_method: match routine.ir.kind {
            RoutineKind::Function => "query.callFunction",
            RoutineKind::Procedure => "query.callProcedure",
        },
        sql_name: routine.ir.name.clone(),
        schema: routine.ir.schema.clone(),
        arg_types: format!(
            "[{}]",
            routine
                .arg_types
                .iter()
                .map(|ty| format!("{ty:?}"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        args,
        returns_nothing: matches!(routine.returns, RoutineReturn::Nothing),
        return_type,
        reads_value,
        decode,
        signature: schema_signature(routine),
        required_set: python_set(&names(true)),
        all_set: python_set(&names(false)),
        all_names: names(false),
    }
}

/// The expression that reads a value result from `_value`, typed as
/// `return_type`.
fn value_decoder(
    field: &FieldIr,
    base: &str,
    return_type: &str,
    registry: &ExtensionRegistry,
    routine: &str,
) -> String {
    let element = if let ResolvedFieldType::Enum { .. } = field.field_type {
        Some(format!("{base}(_item)"))
    } else {
        registry
            .type_for_field(field)
            .map(|ty| format!("{}.from_wire(_item)", ty.type_name))
    };
    if let Some(element) = element {
        return if field.is_array {
            format!(
                "None if _value is None else [None if _item is None else {element} for _item in _value]"
            )
        } else {
            format!(
                "None if _value is None else {}",
                element.replace("_item", "_value")
            )
        };
    }
    let decoded = match wire_coercer(false, field.is_array, base, "", routine).as_str() {
        "" => "_value".to_string(),
        coercer => format!("{coercer}(_value)"),
    };
    format!("cast({return_type:?}, {decoded})")
}

fn note_types(field: &FieldIr, registry: &ExtensionRegistry, imports: &mut Imports) {
    match &field.field_type {
        ResolvedFieldType::Enum { enum_name, .. } => {
            imports.enums.insert(enum_name.clone());
        }
        ResolvedFieldType::CompositeType { type_name, .. } => {
            imports.composites.insert(type_name.clone());
        }
        _ => {}
    }
    if let Some(ty) = registry.type_for_field(field) {
        let symbols = imports
            .extensions
            .entry(ty.extension.to_string())
            .or_default();
        symbols.insert(ty.type_name.to_string());
        symbols.insert(ty.input_alias());
    }
}

/// How the client spells a routine or an argument name: a Python keyword, or
/// `self`, takes a trailing `_`.
fn routine_ident(name: &str) -> String {
    if crate::names::is_python_keyword(name) || name == "self" {
        format!("{name}_")
    } else {
        name.to_string()
    }
}

fn python_set(names: &[String]) -> String {
    if names.is_empty() {
        "set()".to_string()
    } else {
        format!(
            "{{{}}}",
            names
                .iter()
                .map(|name| format!("{name:?}"))
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

/// An array's elements may be NULL.
fn list_of(field: &FieldIr, base: String) -> String {
    if field.is_array {
        format!("List[Optional[{base}]]")
    } else {
        base
    }
}

fn optional(python_type: String) -> String {
    format!("Optional[{python_type}]")
}

/// The docstring of a method, indented as its body.
fn docstring(method: &RoutineMethod<'_>, kind: RoutineKind) -> String {
    let kind_name = match kind {
        RoutineKind::Function => "function",
        RoutineKind::Procedure => "procedure",
    };
    let mut lines = match method.overloads.as_slice() {
        [routine] => vec![format!(
            "Call {kind_name} ``{}``.",
            schema_signature(routine)
        )],
        overloads => {
            let mut lines = vec![
                format!(
                    "Call {kind_name} ``{}``: the overload whose arguments the call names.",
                    overloads[0].ir.name
                ),
                String::new(),
            ];
            lines.extend(
                overloads
                    .iter()
                    .map(|routine| format!("- ``{}``", schema_signature(routine))),
            );
            lines
        }
    };
    if kind == RoutineKind::Procedure {
        lines.extend([
            String::new(),
            "A procedure that runs ``COMMIT`` or ``ROLLBACK`` fails inside a".to_string(),
            "transaction: PostgreSQL ends a transaction only from a ``CALL`` made".to_string(),
            "outside one.".to_string(),
        ]);
    }
    if method
        .overloads
        .iter()
        .any(|routine| !routine.args.is_empty())
    {
        lines.extend([
            String::new(),
            "An argument left out takes its default; ``None`` passes NULL.".to_string(),
        ]);
    }
    if lines.len() == 1 {
        return format!("\"\"\"{}\"\"\"", lines[0]);
    }
    let mut text = format!("\"\"\"{}\n", lines[0]);
    for line in &lines[1..] {
        if !line.is_empty() {
            text.push_str("        ");
            text.push_str(line);
        }
        text.push('\n');
    }
    text.push_str("        \"\"\"");
    text
}

/// The docstring of `args`, which builds the `source` of a read of `models`.
fn source_docstring(models: &BTreeSet<&str>) -> String {
    let reads = match models.iter().collect::<Vec<_>>().as_slice() {
        [model] => format!("a ``{model}`` read"),
        _ => "a read of the model it returns".to_string(),
    };
    format!(
        "\"\"\"The call, not run, to pass as the ``source`` of {reads}.\n\n        The read takes its rows from the function: ``where``, ordering,\n        pagination, ``include`` and ``select`` apply to them.\n        \"\"\""
    )
}

/// The header as the schema writes it, for the docstring.
fn schema_signature(routine: &ClientRoutine<'_>) -> String {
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

/// The routines a Python client calls.
pub(crate) fn python_routines(ir: &SchemaIr) -> ClientRoutines<'_> {
    crate::routines::client_routines(ir, ClientProvider::Python)
}
