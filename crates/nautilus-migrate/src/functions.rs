//! PostgreSQL functions and procedures: what the database holds, how a
//! declared routine is spelled in SQL and compared with a live one, and the
//! statements that create, replace, drop and grant them.

use std::collections::BTreeSet;

use nautilus_core::TableName;
use nautilus_schema::ir::{
    DefaultValue, FieldIr, FunctionIr, FunctionTypeIr, ModelIr, PUBLIC_ROLE, RoutineKind,
    ScalarType, Security, Volatility,
};

use crate::ddl::DatabaseProvider;

/// A function or procedure in the live database, outside any extension.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveFunction {
    /// Function or procedure.
    pub kind: RoutineKind,
    /// Its schema, when the datasource lists schemas; `None` otherwise, like
    /// an unqualified [`TableName`].
    pub schema: Option<String>,
    /// The routine name.
    pub name: String,
    /// The arguments, as `pg_get_function_identity_arguments` prints them,
    /// which is how `DROP` and `GRANT` address the routine.
    pub identity_arguments: String,
    /// The input arguments.
    pub args: Vec<LiveFunctionArg>,
    /// The return type as PostgreSQL prints it, `SETOF ` included; `None`
    /// for a procedure.
    pub result: Option<String>,
    /// The language name.
    pub language: String,
    /// The volatility.
    pub volatility: Volatility,
    /// Whose privileges it runs with.
    pub security: Security,
    /// Whether it returns NULL on NULL input.
    pub strict: bool,
    /// The `search_path` it sets, `Some(vec![])` for the empty path.
    pub search_path: Option<Vec<String>>,
    /// The body as stored (`prosrc`).
    pub body: String,
    /// The statement that creates it again (`pg_get_functiondef`).
    pub definition: String,
    /// The roles other than its owner that may call it, `public` for every
    /// role, sorted.
    pub executors: Vec<String>,
    /// Why a schema cannot declare it as it is, when it cannot.
    pub unsupported: Option<String>,
}

/// An input argument of a routine, its type and default as PostgreSQL prints
/// them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveFunctionArg {
    /// The name; empty for an unnamed argument.
    pub name: String,
    /// The type, as `format_type` prints it.
    pub ty: String,
    /// The default, as `pg_get_function_arg_default` prints it.
    pub default: Option<String>,
}

/// A declared signature as PostgreSQL spells it, read back from a temporary
/// copy of the routine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbedSignature {
    /// The arguments.
    pub args: Vec<LiveFunctionArg>,
    /// The return type, `SETOF ` included; `None` for a procedure.
    pub result: Option<String>,
}

/// A routine as `DROP` and `GRANT` address it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RoutineRef {
    /// Function or procedure.
    pub kind: RoutineKind,
    /// Its schema, when qualified.
    pub schema: Option<String>,
    /// The routine name.
    pub name: String,
    /// The argument list inside the parentheses.
    pub arguments: String,
}

impl RoutineRef {
    /// The routine `function` declares.
    pub fn declared(function: &FunctionIr) -> Self {
        Self {
            kind: function.kind,
            schema: function.schema.clone(),
            name: function.name.clone(),
            arguments: function
                .args
                .iter()
                .map(|arg| declared_type_sql(&arg.ty))
                .collect::<Vec<_>>()
                .join(", "),
        }
    }

    /// The live routine `function`.
    pub fn live(function: &LiveFunction) -> Self {
        Self {
            kind: function.kind,
            schema: function.schema.clone(),
            name: function.name.clone(),
            arguments: function
                .args
                .iter()
                .map(|arg| arg.ty.clone())
                .collect::<Vec<_>>()
                .join(", "),
        }
    }

    /// `"schema"."name"(arguments)`.
    pub fn sql(&self) -> String {
        format!(
            "{}({})",
            qualified_name(self.schema.as_deref(), &self.name),
            self.arguments
        )
    }
}

impl std::fmt::Display for RoutineRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:", self.kind.keyword())?;
        if let Some(schema) = &self.schema {
            write!(f, "{schema}.")?;
        }
        write!(f, "{}({})", self.name, self.arguments)
    }
}

impl LiveFunction {
    /// The argument types, which with the name tell routines apart.
    pub fn identity(&self) -> Vec<&str> {
        self.args.iter().map(|arg| arg.ty.as_str()).collect()
    }
}

/// `"schema"."name"`, or `"name"`.
fn qualified_name(schema: Option<&str>, name: &str) -> String {
    nautilus_core::ident::quote_table_name(&TableName::with_schema(schema, name), '"')
}

/// The PostgreSQL name `format_type` gives a scalar, which is also how a
/// signature spells it: a signature ignores lengths and precisions.
pub(crate) fn scalar_sql(scalar: &ScalarType) -> &'static str {
    match scalar {
        ScalarType::String => "text",
        ScalarType::Boolean => "boolean",
        ScalarType::Int => "integer",
        ScalarType::BigInt => "bigint",
        ScalarType::SmallInt => "smallint",
        ScalarType::Float => "double precision",
        ScalarType::Float4 => "real",
        ScalarType::Decimal { .. } => "numeric",
        ScalarType::DateTime => "timestamp without time zone",
        ScalarType::DateTimeTz => "timestamp with time zone",
        ScalarType::Date => "date",
        ScalarType::Time => "time without time zone",
        ScalarType::Interval => "interval",
        ScalarType::Inet => "inet",
        ScalarType::Cidr => "cidr",
        ScalarType::Bytes => "bytea",
        ScalarType::Json | ScalarType::Jsonb => "jsonb",
        ScalarType::Uuid => "uuid",
        ScalarType::Citext => "citext",
        ScalarType::Hstore => "hstore",
        ScalarType::Ltree => "ltree",
        ScalarType::Geometry => "geometry",
        ScalarType::Geography => "geography",
        ScalarType::Vector { .. } => "vector",
        ScalarType::Xml => "xml",
        ScalarType::Char { .. } => "character",
        ScalarType::VarChar { .. } => "character varying",
    }
}

/// A declared type as the SQL of a signature.
pub(crate) fn declared_type_sql(ty: &FunctionTypeIr) -> String {
    let quote = |name: &str| DatabaseProvider::Postgres.quote_identifier(name);
    let (base, array) = match ty {
        FunctionTypeIr::Scalar { scalar, array } => (scalar_sql(scalar).to_string(), *array),
        FunctionTypeIr::Enum { db_name, array } | FunctionTypeIr::Composite { db_name, array } => {
            (quote(db_name), *array)
        }
        FunctionTypeIr::Rows {
            table,
            schema,
            array,
            ..
        } => (qualified_name(schema.as_deref(), table), *array),
        FunctionTypeIr::Sql(sql) => (sql.clone(), false),
        FunctionTypeIr::Trigger => ("trigger".to_string(), false),
        FunctionTypeIr::Void => ("void".to_string(), false),
    };
    if array { format!("{base}[]") } else { base }
}

/// The return type as the SQL after `RETURNS`: a model's rows are a set.
pub(crate) fn declared_result_sql(ty: &FunctionTypeIr) -> String {
    match ty {
        FunctionTypeIr::Rows { array: true, .. } => {
            let row = declared_type_sql(ty);
            format!("SETOF {}", row.strip_suffix("[]").unwrap_or(&row))
        }
        _ => declared_type_sql(ty),
    }
}

/// How the signature of `function` probably reads back from PostgreSQL, for
/// when it could not be probed: the names `format_type` gives, the declared
/// defaults as written.
pub(crate) fn static_signature(function: &FunctionIr) -> ProbedSignature {
    let spelled = |ty: &FunctionTypeIr| -> String {
        let (base, array) = match ty {
            FunctionTypeIr::Scalar { scalar, array } => (scalar_sql(scalar).to_string(), *array),
            FunctionTypeIr::Enum { db_name, array }
            | FunctionTypeIr::Composite { db_name, array } => (db_name.clone(), *array),
            FunctionTypeIr::Rows {
                table,
                schema,
                array,
                ..
            } => (
                match schema.as_deref() {
                    Some(schema) if schema != "public" => format!("{schema}.{table}"),
                    _ => table.clone(),
                },
                *array,
            ),
            FunctionTypeIr::Sql(sql) => (sql.to_lowercase(), false),
            FunctionTypeIr::Trigger => ("trigger".to_string(), false),
            FunctionTypeIr::Void => ("void".to_string(), false),
        };
        if array { format!("{base}[]") } else { base }
    };
    ProbedSignature {
        args: function
            .args
            .iter()
            .map(|arg| LiveFunctionArg {
                name: arg.name.clone(),
                ty: spelled(&arg.ty),
                default: arg.default.clone(),
            })
            .collect(),
        result: function.returns.as_ref().map(|ty| match ty {
            FunctionTypeIr::Rows { array: true, .. } => {
                let row = spelled(ty);
                format!("SETOF {}", row.strip_suffix("[]").unwrap_or(&row))
            }
            _ => spelled(ty),
        }),
    }
}

/// The key a probed signature is stored under: the declared header.
pub(crate) fn signature_key(function: &FunctionIr) -> String {
    header_sql(function, false)
}

/// `CREATE [OR REPLACE] FUNCTION "name"("arg" type DEFAULT expr) RETURNS type`.
fn header_sql(function: &FunctionIr, replace: bool) -> String {
    let args = function
        .args
        .iter()
        .map(|arg| {
            let mut sql = format!(
                "{} {}",
                DatabaseProvider::Postgres.quote_identifier(&arg.name),
                declared_type_sql(&arg.ty)
            );
            if let Some(default) = &arg.default {
                sql.push_str(" DEFAULT ");
                sql.push_str(default);
            }
            sql
        })
        .collect::<Vec<_>>()
        .join(", ");
    let mut sql = format!(
        "CREATE {}{} {}({args})",
        if replace { "OR REPLACE " } else { "" },
        function.kind.sql_keyword(),
        qualified_name(function.schema.as_deref(), &function.name),
    );
    if let Some(returns) = &function.returns {
        sql.push_str(" RETURNS ");
        sql.push_str(&declared_result_sql(returns));
    }
    sql
}

/// The header of a temporary routine with the signature of `function`, whose
/// catalog entry says how PostgreSQL spells it.
pub(crate) fn probe_sql(function: &FunctionIr) -> String {
    let declared = header_sql(function, false);
    let name = qualified_name(function.schema.as_deref(), &function.name);
    let header = declared.replacen(&name, "pg_temp.nautilus_probe", 1);
    format!("{header} LANGUAGE plpgsql AS $nautilus$BEGIN END$nautilus$")
}

/// The statement that creates `function`, or with `replace` updates it in
/// place.
pub(crate) fn create_sql(function: &FunctionIr, replace: bool) -> String {
    let mut sql = header_sql(function, replace);
    sql.push_str("\n LANGUAGE ");
    sql.push_str(&function.language);
    if function.volatility != Volatility::Volatile {
        sql.push_str(&format!("\n {}", function.volatility.sql_keyword()));
    }
    if function.strict {
        sql.push_str("\n STRICT");
    }
    if function.security == Security::Definer {
        sql.push_str("\n SECURITY DEFINER");
    }
    if let Some(path) = &function.search_path {
        sql.push_str("\n SET search_path = ");
        sql.push_str(&search_path_sql(path));
    }
    let tag = dollar_tag(&function.body);
    sql.push_str(&format!("\nAS {tag}\n{}\n{tag}", function.body));
    sql
}

/// `''` for the empty path, otherwise the schemas, quoted where they need it.
fn search_path_sql(path: &[String]) -> String {
    if path.is_empty() {
        return "''".to_string();
    }
    path.iter()
        .map(|schema| {
            if is_plain_identifier(schema) {
                schema.clone()
            } else {
                DatabaseProvider::Postgres.quote_identifier(schema)
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn is_plain_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '$')
}

/// A dollar-quote tag the body does not contain.
pub(crate) fn dollar_tag(body: &str) -> String {
    let mut tag = "$nautilus$".to_string();
    let mut n = 1;
    while body.contains(&tag) {
        tag = format!("$nautilus{n}$");
        n += 1;
    }
    tag
}

/// `DROP FUNCTION "name"(types)`.
pub(crate) fn drop_sql(routine: &RoutineRef) -> String {
    format!("DROP {} {}", routine.kind.sql_keyword(), routine.sql())
}

fn roles_sql(roles: impl IntoIterator<Item = impl AsRef<str>>) -> String {
    roles
        .into_iter()
        .map(|role| {
            let role = role.as_ref();
            if role == PUBLIC_ROLE {
                "PUBLIC".to_string()
            } else {
                DatabaseProvider::Postgres.quote_identifier(role)
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The privileges a routine gets when it is created: `PUBLIC` and the
/// managed roles lose `EXECUTE`, the declared roles get it back, and so do the
/// other roles in `restore`.
pub(crate) fn creation_privileges_sql(
    routine: &RoutineRef,
    managed: &[String],
    execute: &[String],
    restore: &[String],
) -> Vec<String> {
    let target = format!("{} {}", routine.kind.sql_keyword(), routine.sql());
    let revoked: BTreeSet<&str> = std::iter::once(PUBLIC_ROLE)
        .chain(managed.iter().map(String::as_str))
        .collect();
    let mut statements = vec![format!(
        "REVOKE ALL ON {target} FROM {}",
        roles_sql(&revoked)
    )];
    let granted: BTreeSet<&str> = execute
        .iter()
        .chain(restore.iter().filter(|role| !managed.contains(role)))
        .map(String::as_str)
        .collect();
    if !granted.is_empty() {
        statements.push(format!(
            "GRANT EXECUTE ON {target} TO {}",
            roles_sql(&granted)
        ));
    }
    statements
}

/// The statements that take the managed roles that may call `routine` from
/// `from` to `to`.
pub(crate) fn execute_privileges_sql(
    routine: &RoutineRef,
    from: &[String],
    to: &[String],
) -> Vec<String> {
    let target = format!("{} {}", routine.kind.sql_keyword(), routine.sql());
    let revoked: Vec<&String> = from.iter().filter(|role| !to.contains(role)).collect();
    let granted: Vec<&String> = to.iter().filter(|role| !from.contains(role)).collect();
    let mut statements = Vec::new();
    if !revoked.is_empty() {
        statements.push(format!(
            "REVOKE EXECUTE ON {target} FROM {}",
            roles_sql(&revoked)
        ));
    }
    if !granted.is_empty() {
        statements.push(format!(
            "GRANT EXECUTE ON {target} TO {}",
            roles_sql(&granted)
        ));
    }
    statements
}

/// The statements that bring a dropped `function` back with the privileges it
/// had.
pub(crate) fn restore_sql(function: &LiveFunction) -> Vec<String> {
    let routine = RoutineRef::live(function);
    let mut statements = vec![function.definition.trim_end().to_string()];
    statements.extend(creation_privileges_sql(
        &routine,
        &[],
        &[],
        &function.executors,
    ));
    statements
}

/// A body in the form two bodies are compared in and `db pull` writes:
/// `\n` line breaks, no trailing whitespace, no blank first or last lines and
/// no indentation all lines share.
pub fn normalize_body(body: &str) -> String {
    let body = body.replace("\r\n", "\n");
    let lines: Vec<&str> = body
        .split('\n')
        .map(|line| line.trim_end_matches([' ', '\t']))
        .collect();
    let first = lines.iter().position(|line| !line.is_empty());
    let last = lines.iter().rposition(|line| !line.is_empty());
    let (Some(first), Some(last)) = (first, last) else {
        return String::new();
    };
    let lines = &lines[first..=last];
    let indentation = |line: &str| line.len() - line.trim_start_matches([' ', '\t']).len();
    let shared = lines
        .iter()
        .filter(|line| !line.is_empty())
        .map(|line| indentation(line))
        .min()
        .unwrap_or(0);
    lines
        .iter()
        .map(|line| if line.is_empty() { "" } else { &line[shared..] })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Parses the `search_path` setting of `proconfig`, and names the first other
/// setting.
pub(crate) fn parse_config(config: &[String]) -> (Option<Vec<String>>, Option<String>) {
    let mut search_path = None;
    let mut other = None;
    for entry in config {
        let Some((key, value)) = entry.split_once('=') else {
            continue;
        };
        if key != "search_path" {
            other.get_or_insert_with(|| key.to_string());
            continue;
        }
        search_path = Some(
            split_search_path(value)
                .into_iter()
                .filter(|schema| !schema.is_empty())
                .collect(),
        );
    }
    (search_path, other)
}

fn split_search_path(value: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut chars = value.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                current.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => names.push(std::mem::take(&mut current).trim().to_string()),
            _ => current.push(c),
        }
    }
    names.push(current.trim().to_string());
    names
}

/// The SQL expressions of a field that may call a routine: a
/// `dbgenerated(...)` default, a computed expression and a check.
pub(crate) fn field_expressions(field: &FieldIr) -> Vec<&str> {
    let mut expressions = Vec::new();
    if let Some(DefaultValue::Function(call)) = &field.default_value
        && call.name == "dbgenerated"
    {
        expressions.extend(call.args.iter().map(String::as_str));
    }
    if let Some((expr, _)) = &field.computed {
        expressions.push(expr);
    }
    expressions.extend(field.check.as_deref());
    expressions
}

/// The SQL expressions of a model that may call a routine: those of its
/// fields, its checks, its index predicates and its policies.
pub(crate) fn model_expressions(model: &ModelIr) -> Vec<&str> {
    let mut expressions: Vec<&str> = model.fields.iter().flat_map(field_expressions).collect();
    expressions.extend(model.check_constraints.iter().map(String::as_str));
    expressions.extend(
        model
            .indexes
            .iter()
            .filter_map(|index| index.predicate.as_deref()),
    );
    expressions.extend(
        model
            .policies
            .iter()
            .flat_map(|policy| [policy.using.as_deref(), policy.check.as_deref()])
            .flatten(),
    );
    expressions
}

/// Whether `text` names `name` as a whole word, the way a SQL body or
/// expression calls a function.
pub(crate) fn mentions(text: &str, name: &str) -> bool {
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '$';
    let lower = text.to_ascii_lowercase();
    let name = name.to_ascii_lowercase();
    let mut start = 0;
    while let Some(found) = lower[start..].find(&name) {
        let at = start + found;
        let end = at + name.len();
        let before = lower[..at].chars().next_back();
        let after = lower[end..].chars().next();
        if !before.is_some_and(is_word) && !after.is_some_and(is_word) {
            return true;
        }
        start = at + name.len().max(1);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bodies_compare_without_layout() {
        assert_eq!(
            normalize_body("\r\n    BEGIN  \r\n      RETURN 1;\n\n    END;\n  "),
            "BEGIN\n  RETURN 1;\n\nEND;"
        );
        assert_eq!(normalize_body("SELECT 1"), "SELECT 1");
        assert_eq!(normalize_body("\n \n"), "");
    }

    #[test]
    fn config_yields_the_search_path() {
        let config = |entries: &[&str]| {
            parse_config(&entries.iter().map(|e| e.to_string()).collect::<Vec<_>>())
        };
        assert_eq!(config(&["search_path=\"\""]), (Some(vec![]), None));
        assert_eq!(
            config(&["search_path=public, \"My \"\"Schema\"\"\""]),
            (
                Some(vec!["public".to_string(), "My \"Schema\"".to_string()]),
                None
            )
        );
        assert_eq!(
            config(&["statement_timeout=5s"]),
            (None, Some("statement_timeout".to_string()))
        );
    }

    #[test]
    fn a_name_is_mentioned_as_a_whole_word() {
        assert!(mentions("SELECT is_admin(auth.uid())", "is_admin"));
        assert!(mentions("x = IS_ADMIN()", "is_admin"));
        assert!(!mentions("SELECT is_admin_v2()", "is_admin"));
        assert!(!mentions("SELECT not_is_admin()", "is_admin"));
    }

    #[test]
    fn the_dollar_tag_avoids_the_body() {
        assert_eq!(dollar_tag("SELECT 1"), "$nautilus$");
        assert_eq!(dollar_tag("SELECT '$nautilus$'"), "$nautilus1$");
    }
}
