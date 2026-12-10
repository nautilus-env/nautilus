//! Rendering of `function` and `procedure` blocks for the live routines.

use std::collections::HashMap;

use nautilus_core::TableName;
use nautilus_schema::ir::{RoutineKind, Security, Volatility};

use super::escape_schema_string;
use super::models::is_schema_identifier;
use super::naming::{TableNamingContext, enum_source_name, to_pascal_case};
use crate::functions::{LiveFunction, normalize_body};
use crate::live::LiveSchema;

/// A block for every live routine a schema can declare, and a comment naming
/// each one it cannot, with the reason.
pub(super) fn render_function_blocks(
    live: &LiveSchema,
    table_naming: &HashMap<TableName, TableNamingContext>,
) -> Vec<String> {
    let mut routines: Vec<&LiveFunction> = live.functions.iter().collect();
    routines.sort_by(|a, b| {
        (&a.schema, &a.name, &a.identity_arguments).cmp(&(
            &b.schema,
            &b.name,
            &b.identity_arguments,
        ))
    });
    let mut skipped = Vec::new();
    let mut blocks = Vec::new();
    for function in routines {
        match render_function_block(live, table_naming, function) {
            Ok(block) => blocks.push(block),
            Err(reason) => skipped.push(format!(
                "// {} {}({}) is not written: {reason}",
                function.kind.keyword(),
                match &function.schema {
                    Some(schema) => format!("{schema}.{}", function.name),
                    None => function.name.clone(),
                },
                function.identity_arguments
            )),
        }
    }
    if !skipped.is_empty() {
        blocks.insert(0, skipped.join("\n"));
    }
    blocks
}

/// Whether `db pull` writes a block for `function`.
pub(super) fn writes_function_block(
    live: &LiveSchema,
    table_naming: &HashMap<TableName, TableNamingContext>,
    function: &LiveFunction,
) -> bool {
    render_function_block(live, table_naming, function).is_ok()
}

fn render_function_block(
    live: &LiveSchema,
    table_naming: &HashMap<TableName, TableNamingContext>,
    function: &LiveFunction,
) -> Result<String, String> {
    if let Some(reason) = &function.unsupported {
        return Err(reason.clone());
    }
    if !is_schema_identifier(&function.name) {
        return Err("its name is not an identifier".to_string());
    }
    if !is_schema_identifier(&function.language) {
        return Err(format!(
            "its language {:?} is not an identifier",
            function.language
        ));
    }

    let mut lines = Vec::new();
    if let Some(schema) = &function.schema {
        lines.push(format!("#[schema(\"{}\")]", escape_schema_string(schema)));
    }
    lines.push(format!("#[language({})]", function.language));
    if function.kind == RoutineKind::Function && function.volatility != Volatility::Volatile {
        lines.push(format!("#[volatility({})]", function.volatility));
    }
    if function.security == Security::Definer {
        lines.push("#[security(Definer)]".to_string());
    }
    if function.strict {
        lines.push("#[strict]".to_string());
    }
    if let Some(path) = &function.search_path {
        let entries = if path.is_empty() {
            "\"\"".to_string()
        } else {
            path.iter()
                .map(|name| name_entry(name))
                .collect::<Vec<_>>()
                .join(", ")
        };
        lines.push(format!("#[search_path({entries})]"));
    }
    if let Some(privileges) = &live.privileges {
        let executors: Vec<String> = function
            .executors
            .iter()
            .filter(|role| privileges.roles.contains(role))
            .map(|role| name_entry(role))
            .collect();
        if !executors.is_empty() {
            lines.push(format!("#[execute(to: [{}])]", executors.join(", ")));
        }
    }

    let mut params = Vec::new();
    for arg in &function.args {
        if !is_schema_identifier(&arg.name) {
            return Err(format!("its argument {:?} is not an identifier", arg.name));
        }
        let mut param = format!(
            "{} {}",
            arg.name,
            signature_type(live, table_naming, &arg.ty)
        );
        if let Some(default) = &arg.default {
            param.push_str(" = ");
            param.push_str(&default_expr(default));
        }
        params.push(param);
    }
    let returns = match function.result.as_deref() {
        None | Some("void") => String::new(),
        Some("trigger") => " Trigger".to_string(),
        Some(result) => match result.strip_prefix("SETOF ") {
            Some(row) => {
                let ty = signature_type(live, table_naming, row);
                if row_table(table_naming, row).is_none() {
                    return Err(format!(
                        "it returns {result}, a set of a type that is not a table"
                    ));
                }
                format!(" {ty}[]")
            }
            None => format!(" {}", signature_type(live, table_naming, result)),
        },
    };
    lines.push(format!(
        "{} {}({}){returns} {{",
        function.kind.keyword(),
        function.name,
        params.join(", ")
    ));
    lines.push(format!(
        "  {}",
        nautilus_schema::schema_string_literal(&normalize_body(&function.body), "  ")
    ));
    lines.push("}".to_string());
    Ok(lines.join("\n"))
}

/// A role or schema name inside an attribute: bare when it can be.
fn name_entry(name: &str) -> String {
    if is_schema_identifier(name) {
        name.to_string()
    } else {
        format!("\"{}\"", escape_schema_string(name))
    }
}

/// A default as PostgreSQL prints it: a number or a boolean as such, anything
/// else as `dbgenerated(...)`.
fn default_expr(default: &str) -> String {
    let digits = |text: &str| !text.is_empty() && text.chars().all(|c| c.is_ascii_digit());
    let (whole, fraction) = default.split_once('.').unwrap_or((default, "0"));
    if (digits(whole) && digits(fraction)) || default == "true" || default == "false" {
        return default.to_string();
    }
    format!("dbgenerated(\"{}\")", escape_schema_string(default))
}

/// The table a row type names, if it names one.
fn row_table<'a>(
    table_naming: &'a HashMap<TableName, TableNamingContext>,
    sql: &str,
) -> Option<&'a TableNamingContext> {
    let name = unquote(sql);
    if let Some((schema, table)) = name.split_once('.') {
        return table_naming.get(&TableName::qualified(unquote(schema), unquote(table)));
    }
    table_naming.get(&TableName::new(name.clone())).or_else(|| {
        let mut matches = table_naming.iter().filter(|(table, _)| table.name == name);
        let first = matches.next()?;
        matches.next().is_none().then_some(first.1)
    })
}

/// A type as PostgreSQL prints it, as the schema writes it: a scalar, an enum,
/// a composite type or a model, or else the SQL as a string.
fn signature_type(
    live: &LiveSchema,
    table_naming: &HashMap<TableName, TableNamingContext>,
    sql: &str,
) -> String {
    if let Some(element) = sql.strip_suffix("[]") {
        let inner = signature_type(live, table_naming, element);
        if !inner.starts_with('"') {
            return format!("{inner}[]");
        }
        return format!("\"{}\"", escape_schema_string(sql));
    }
    let scalar = match sql {
        "text" => Some("String"),
        "boolean" => Some("Boolean"),
        "integer" => Some("Int"),
        "bigint" => Some("BigInt"),
        "smallint" => Some("SmallInt"),
        "double precision" => Some("Float"),
        "real" => Some("Float4"),
        "timestamp without time zone" => Some("DateTime"),
        "timestamp with time zone" => Some("DateTimeTz"),
        "date" => Some("Date"),
        "time without time zone" => Some("Time"),
        "interval" => Some("Interval"),
        "inet" => Some("Inet"),
        "cidr" => Some("Cidr"),
        "bytea" => Some("Bytes"),
        "jsonb" => Some("Jsonb"),
        "uuid" => Some("Uuid"),
        "citext" => Some("Citext"),
        "hstore" => Some("Hstore"),
        "ltree" => Some("Ltree"),
        "geometry" => Some("Geometry"),
        "geography" => Some("Geography"),
        "xml" => Some("Xml"),
        _ => None,
    };
    if let Some(scalar) = scalar {
        return scalar.to_string();
    }
    let name = unquote(sql);
    if live.enums.contains_key(&name) {
        return enum_source_name(&name, &live.enums, &live.composite_types);
    }
    if live.composite_types.contains_key(&name) {
        return to_pascal_case(&name);
    }
    if let Some(naming) = row_table(table_naming, sql) {
        return naming.model_name.clone();
    }
    format!("\"{}\"", escape_schema_string(sql))
}

/// A name `format_type` printed, without the quotes it adds.
fn unquote(name: &str) -> String {
    match name
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
    {
        Some(inner) => inner.replace("\"\"", "\""),
        None => name.to_string(),
    }
}
