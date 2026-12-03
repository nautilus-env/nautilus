use heck::{ToLowerCamelCase, ToSnakeCase};
use std::collections::{HashMap, HashSet};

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
    if PYTHON_KEYWORDS.contains(&name) {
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
    if JAVA_KEYWORDS.contains(&name) {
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
