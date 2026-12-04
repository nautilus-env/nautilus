use heck::{ToLowerCamelCase, ToSnakeCase};
use nautilus_schema::ir::ModelIr;
use std::collections::{HashMap, HashSet};

/// Stop generation before two logical fields can share one client identifier.
pub(crate) fn check_field_names(
    model: &ModelIr,
    language: &str,
    normalize: impl Fn(&str) -> String,
) -> anyhow::Result<()> {
    let mut names = HashMap::new();
    for field in model.fields.iter().filter(|field| !field.is_ignored) {
        let logical = field.logical_name.as_str();
        let generated = normalize(logical);
        if let Some(other) = names.insert(generated.clone(), logical) {
            anyhow::bail!(
                "Cannot generate the {language} client: fields '{}.{other}' and '{}.{logical}' \
                 both use the identifier '{generated}'. Rename one field and use @map to keep its column name.",
                model.logical_name,
                model.logical_name,
            );
        }
    }
    Ok(())
}

pub(crate) fn check_model_name(
    model: &ModelIr,
    language: &str,
    reserved: &[&str],
) -> anyhow::Result<()> {
    let name = model.logical_name.as_str();
    if reserved.contains(&name) {
        anyhow::bail!(
            "Cannot generate the {language} client: model '{name}' conflicts with a name used by \
             the generated code. Rename the model and use @@map to keep its table name."
        );
    }
    Ok(())
}

pub(crate) fn snake_model_names<'a>(
    names: impl Iterator<Item = &'a str>,
) -> HashMap<&'a str, String> {
    distinct_names(names, str::to_snake_case, "_")
}

pub(crate) fn camel_model_names<'a>(
    names: impl Iterator<Item = &'a str>,
) -> HashMap<&'a str, String> {
    distinct_names(names, str::to_lower_camel_case, "")
}

fn distinct_names<'a>(
    names: impl Iterator<Item = &'a str>,
    normalize: impl Fn(&str) -> String,
    separator: &str,
) -> HashMap<&'a str, String> {
    let mut names: Vec<_> = names.map(|name| (name, normalize(name))).collect();
    names.sort_unstable_by_key(|(name, _)| *name);
    let mut occupied: HashSet<_> = names.iter().map(|(_, stem)| stem.clone()).collect();
    let mut seen = HashSet::new();
    names
        .into_iter()
        .map(|(name, stem)| {
            if seen.insert(stem.clone()) {
                return (name, stem);
            }
            let mut index = 2;
            loop {
                let candidate = format!("{stem}{separator}{index}");
                if occupied.insert(candidate.clone()) {
                    return (name, candidate);
                }
                index += 1;
            }
        })
        .collect()
}

const RUST_KEYWORDS: &[&str] = &[
    "abstract", "as", "async", "await", "become", "box", "break", "const", "continue", "crate",
    "do", "dyn", "else", "enum", "extern", "false", "final", "fn", "for", "gen", "if", "impl",
    "in", "let", "loop", "macro", "match", "mod", "move", "mut", "override", "priv", "pub", "ref",
    "return", "self", "Self", "static", "struct", "super", "trait", "true", "try", "type",
    "typeof", "unsafe", "unsized", "use", "virtual", "where", "while", "yield",
];

/// Keywords that cannot be written as raw identifiers.
const RUST_UNRAWABLE: &[&str] = &["crate", "self", "Self", "super"];

const PYTHON_KEYWORDS: &[&str] = &[
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue",
    "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import",
    "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while",
    "with", "yield",
];

const PYDANTIC_MODEL_MEMBERS: &[&str] = &[
    "model_computed_fields",
    "model_config",
    "model_construct",
    "model_copy",
    "model_dump",
    "model_dump_json",
    "model_extra",
    "model_fields",
    "model_fields_set",
    "model_json_schema",
    "model_parametrized_name",
    "model_post_init",
    "model_rebuild",
    "model_validate",
    "model_validate_json",
    "model_validate_strings",
];

const JAVA_KEYWORDS: &[&str] = &[
    "_",
    "abstract",
    "assert",
    "boolean",
    "break",
    "byte",
    "case",
    "catch",
    "char",
    "class",
    "const",
    "continue",
    "default",
    "do",
    "double",
    "else",
    "enum",
    "extends",
    "false",
    "final",
    "finally",
    "float",
    "for",
    "goto",
    "if",
    "implements",
    "import",
    "instanceof",
    "int",
    "interface",
    "long",
    "native",
    "new",
    "null",
    "package",
    "private",
    "protected",
    "public",
    "return",
    "short",
    "static",
    "strictfp",
    "super",
    "switch",
    "synchronized",
    "this",
    "throw",
    "throws",
    "transient",
    "true",
    "try",
    "void",
    "volatile",
    "while",
];

const JAVA_ACCESSOR_NAMES: &[&str] = &[
    "clone",
    "finalize",
    "getClass",
    "hashCode",
    "notify",
    "notifyAll",
    "toString",
    "wait",
    "nautilus",
    "node",
    "raw",
    "toJsonNode",
];

/// How Rust code spells `name`: a raw identifier for a keyword, or `name_`
/// for the keywords a raw identifier cannot spell.
pub(crate) fn rust_ident(name: &str) -> String {
    if RUST_UNRAWABLE.contains(&name) {
        format!("{name}_")
    } else if RUST_KEYWORDS.contains(&name) {
        format!("r#{name}")
    } else {
        name.to_string()
    }
}

/// How Python code spells `name`: `name_` for a keyword, as PEP 8 suggests.
pub(crate) fn python_ident(name: &str) -> String {
    if PYDANTIC_MODEL_MEMBERS.contains(&name) {
        format!("field_{name}")
    } else if PYTHON_KEYWORDS.contains(&name) {
        format!("{name}_")
    } else {
        name.to_string()
    }
}

/// Whether `name` cannot be a Python identifier, so a `TypedDict` keyed by it
/// needs the functional syntax.
pub(crate) fn is_python_keyword(name: &str) -> bool {
    PYTHON_KEYWORDS.contains(&name)
}

/// How Java code spells `name`: `name_` for a keyword or reserved literal.
pub(crate) fn java_ident(name: &str) -> String {
    if JAVA_KEYWORDS.contains(&name) || JAVA_ACCESSOR_NAMES.contains(&name) {
        format!("{name}_")
    } else {
        name.to_string()
    }
}

pub(crate) fn delegate_property(
    name: String,
    reserved: &[&str],
    suffix: &str,
    other_names: impl Iterator<Item = String>,
) -> String {
    if !reserved.contains(&name.as_str()) {
        return name;
    }

    let occupied: HashSet<_> = other_names.collect();
    let stem = format!("{name}{suffix}");
    let mut candidate = stem.clone();
    let mut index = 2;
    while reserved.contains(&candidate.as_str()) || occupied.contains(&candidate) {
        candidate = format!("{stem}{index}");
        index += 1;
    }
    candidate
}
