//! `function` and `procedure` blocks: their `#[...]` attributes, the values
//! those take, and the types only a signature knows.

use super::AttributeDoc;

/// One value an attribute or a signature position takes, with its hover text.
#[derive(Clone, Copy)]
pub(in crate::analysis) struct ValueDoc {
    /// The value as written.
    pub value: &'static str,
    /// The one-line detail shown next to a completion item.
    pub detail: &'static str,
    /// The documentation shown on hover.
    pub documentation: &'static str,
}

/// Every `#[...]` attribute of a routine, in the order `format` writes them.
pub(in crate::analysis) const FUNCTION_ATTRIBUTES: &[AttributeDoc] = &[
    AttributeDoc {
        name: "schema",
        label: "schema(\"\")",
        snippet: Some("schema(\"${1:public}\")"),
        detail: "The PostgreSQL schema the routine lives in",
        documentation: &[
            "**#[schema(\"name\")]**  \n",
            "The schema the routine is created in. Required when the datasource lists `schemas`, ",
            "and then one of them; not allowed without that list.",
        ],
    },
    AttributeDoc {
        name: "language",
        label: "language()",
        snippet: Some("language(${1|plpgsql,sql|})"),
        detail: "The language the body is written in (required)",
        documentation: &[
            "**#[language(name)]**  \n",
            "The language of the body: `sql`, `plpgsql`, or a procedural language from an extension ",
            "the datasource declares, such as `plv8`. Required.",
        ],
    },
    AttributeDoc {
        name: "volatility",
        label: "volatility()",
        snippet: Some("volatility(${1|Stable,Immutable,Volatile|})"),
        detail: "What the planner may assume about the result",
        documentation: &[
            "**#[volatility(Volatile | Stable | Immutable)]**  \n",
            "`Volatile` (default): may change the database and return anything.  \n",
            "`Stable`: returns the same result for the same arguments within one statement, and changes nothing.  \n",
            "`Immutable`: returns the same result for the same arguments forever; required to use the function in an index.  \n",
            "Functions only.",
        ],
    },
    AttributeDoc {
        name: "security",
        label: "security()",
        snippet: Some("security(${1|Definer,Invoker|})"),
        detail: "Whose privileges the routine runs with",
        documentation: &[
            "**#[security(Invoker | Definer)]**  \n",
            "`Invoker` (default): runs with the caller's privileges.  \n",
            "`Definer`: runs with the owner's privileges (`SECURITY DEFINER`). Pair it with ",
            "`#[search_path(\"\")]` and schema-qualified names in the body, so a caller cannot ",
            "redirect the names it uses.",
        ],
    },
    AttributeDoc {
        name: "strict",
        label: "strict",
        snippet: None,
        detail: "Return NULL without running when an argument is NULL",
        documentation: &[
            "**#[strict]**  \n",
            "The function returns NULL without running when any argument is NULL ",
            "(`RETURNS NULL ON NULL INPUT`). Functions only.",
        ],
    },
    AttributeDoc {
        name: "search_path",
        label: "search_path()",
        snippet: Some("search_path(\"$1\")"),
        detail: "The search_path the body runs with",
        documentation: &[
            "**#[search_path(\"\")]** or **#[search_path(public, extensions)]**  \n",
            "Sets `search_path` while the routine runs (`SET search_path = ...`). `\"\"` is the ",
            "empty path: every name in the body must then be schema-qualified, which is what a ",
            "`Definer` routine wants.",
        ],
    },
    AttributeDoc {
        name: "execute",
        label: "execute(to: [])",
        snippet: Some("execute(to: [${1:authenticated}])"),
        detail: "The roles that may call the routine",
        documentation: &[
            "**#[execute(to: [roles])]**  \n",
            "Grants `EXECUTE` to the roles, which must be listed in the datasource's `roles`: ",
            "those roles may call the routine only when listed here. `PUBLIC` loses `EXECUTE` when ",
            "the routine is created. Revoking asks for the same confirmation as a change that ",
            "loses data (`--accept-data-loss`).",
        ],
    },
    AttributeDoc {
        name: "client_name",
        label: "client_name()",
        snippet: Some("client_name(${1:name})"),
        detail: "The routine's name in the generated client",
        documentation: &[
            "**#[client_name(name)]**  \n",
            "The name of the routine's method in the generated client, written in snake_case: ",
            "the client spells it in its own convention (`search_by_tag` in Python and Rust, ",
            "`searchByTag` in JavaScript and Java). The SQL name does not change.  \n",
            "Two routines with the same name are overloads. A Rust client has none, so each of ",
            "them but one needs its own `client_name`; a Java client needs one when the required ",
            "arguments have the same Java types, and a Python or JavaScript client when a call ",
            "with the same argument names could run either.",
        ],
    },
];

/// The values of `#[volatility(...)]`.
pub(in crate::analysis) const VOLATILITY_VALUES: &[ValueDoc] = &[
    ValueDoc {
        value: "Stable",
        detail: "Same result within one statement; changes nothing",
        documentation: "**Stable**  \nReturns the same result for the same arguments within one statement, and changes nothing in the database. The usual choice for a function that reads tables.",
    },
    ValueDoc {
        value: "Immutable",
        detail: "Same result forever; usable in indexes",
        documentation: "**Immutable**  \nReturns the same result for the same arguments forever, and reads nothing but its arguments. Required to call the function in an index or a generated column.",
    },
    ValueDoc {
        value: "Volatile",
        detail: "May change anything (default)",
        documentation: "**Volatile** (default)  \nMay change the database and return a different result on every call.",
    },
];

/// The values of `#[security(...)]`.
pub(in crate::analysis) const SECURITY_VALUES: &[ValueDoc] = &[
    ValueDoc {
        value: "Definer",
        detail: "Run with the owner's privileges",
        documentation: "**Definer**  \nRuns with the privileges of the routine's owner (`SECURITY DEFINER`). Pair it with `#[search_path(\"\")]`.",
    },
    ValueDoc {
        value: "Invoker",
        detail: "Run with the caller's privileges (default)",
        documentation: "**Invoker** (default)  \nRuns with the privileges of the role that calls it.",
    },
];

/// The languages every PostgreSQL has; the others come from extensions.
pub(in crate::analysis) const BUILTIN_LANGUAGES: &[ValueDoc] = &[
    ValueDoc {
        value: "plpgsql",
        detail: "PL/pgSQL: variables, IF, loops, RAISE",
        documentation: "**plpgsql**  \nPL/pgSQL, PostgreSQL's procedural language: `DECLARE`, `BEGIN ... END`, `IF`, loops and `RAISE`. The body is checked when the routine is created, the queries in it when it first runs.",
    },
    ValueDoc {
        value: "sql",
        detail: "Plain SQL statements",
        documentation: "**sql**  \nOne or more SQL statements; the function returns the result of the last one. The body is checked when the routine is created, so the tables it reads must exist by then.",
    },
];

/// The types only a return position takes.
pub(in crate::analysis) const SPECIAL_RETURN_TYPES: &[ValueDoc] = &[
    ValueDoc {
        value: "Trigger",
        detail: "A trigger function",
        documentation: "**Trigger**  \nThe function is a trigger function (`RETURNS trigger`): it takes no arguments, reads the row in `NEW` and `OLD`, and is written in a procedural language such as `plpgsql`.",
    },
    ValueDoc {
        value: "Void",
        detail: "Returns nothing",
        documentation: "**Void**  \nThe function returns nothing (`RETURNS void`). The same as writing no return type.",
    },
];

/// The keyword that opens a routine block, and what it declares.
pub(in crate::analysis) fn routine_keyword_doc(keyword: &str) -> Option<&'static str> {
    match keyword {
        "function" => Some(
            "**function**  \nA PostgreSQL function (`CREATE FUNCTION`): `function name(arg Type, arg2 Type = default) ReturnType { \"\"\"body\"\"\" }`. With no return type it returns `Void`; a model returns one row of its table, `Model[]` a set of them. `db push` creates and updates the functions the schema declares, and leaves the others unless the datasource sets `manage_functions = true`.",
        ),
        "procedure" => Some(
            "**procedure**  \nA PostgreSQL procedure (`CREATE PROCEDURE`), run with `CALL`: it returns nothing and may commit. `procedure name(arg Type) { \"\"\"body\"\"\" }`.",
        ),
        _ => None,
    }
}

/// The `#[...]` attribute named `name`.
pub(in crate::analysis) fn function_attribute(name: &str) -> Option<&'static AttributeDoc> {
    FUNCTION_ATTRIBUTES.iter().find(|doc| doc.name == name)
}

/// The documentation of `value` written inside `#[attribute(...)]`.
pub(in crate::analysis) fn function_attribute_value(
    attribute: &str,
    value: &str,
) -> Option<&'static ValueDoc> {
    let values = match attribute {
        "volatility" => VOLATILITY_VALUES,
        "security" => SECURITY_VALUES,
        "language" => BUILTIN_LANGUAGES,
        _ => return None,
    };
    values.iter().find(|doc| doc.value == value)
}

/// The documentation of `Trigger` or `Void`.
pub(in crate::analysis) fn special_return_type(name: &str) -> Option<&'static ValueDoc> {
    SPECIAL_RETURN_TYPES.iter().find(|doc| doc.value == name)
}
