//! Hover inside `function`, `procedure` and `job` blocks.

use super::hover::HoverInfo;
use super::{catalog, span_contains};
use crate::ast::{
    FieldType, FunctionAttribute, FunctionDecl, JobDecl, RoutineKind, Schema, SignatureType,
};
use crate::span::Span;
use crate::token::{Token, TokenKind};

/// What to show for `offset` inside `function`: the attribute, value, type,
/// argument or keyword under it, or the routine's summary.
pub(super) fn routine_hover(
    ast: &Schema,
    function: &FunctionDecl,
    tokens: &[Token],
    offset: usize,
) -> Option<HoverInfo> {
    for attribute in &function.attributes {
        if span_contains(attribute.span(), offset) {
            return Some(attribute_hover(attribute, tokens, offset));
        }
    }
    if span_contains(function.body_span, offset) {
        return None;
    }
    if let Some(keyword) = tokens
        .iter()
        .find(|t| t.span.start == function.header_span.start)
        .filter(|t| span_contains(t.span, offset))
    {
        return catalog::routine_keyword_doc(function.kind.keyword()).map(|doc| HoverInfo {
            content: doc.to_string(),
            span: Some(keyword.span),
        });
    }
    for param in &function.params {
        if span_contains(param.ty.span(), offset) {
            return Some(HoverInfo {
                content: type_hover(ast, &param.ty, false),
                span: Some(param.ty.span()),
            });
        }
        if span_contains(param.span, offset) {
            let mut content = format!("**{}**: `{}`", param.name.value, param.ty);
            if let Some(default) = &param.default {
                content.push_str(&format!(
                    "  \nDefault: `{}`",
                    crate::formatter::format_expr(default)
                ));
            }
            content.push_str(&format!(
                "  \nArgument of {} `{}`",
                function.kind.keyword(),
                function.name.value
            ));
            return Some(HoverInfo {
                content,
                span: Some(param.span),
            });
        }
    }
    if let Some(returns) = &function.returns
        && span_contains(returns.span(), offset)
    {
        return Some(HoverInfo {
            content: type_hover(ast, returns, true),
            span: Some(returns.span()),
        });
    }
    Some(HoverInfo {
        content: summary(ast, function),
        span: Some(function.name.span),
    })
}

/// What to show for `offset` inside `job`: the attribute or keyword under it,
/// or the job's summary.
pub(super) fn job_hover(job: &JobDecl, tokens: &[Token], offset: usize) -> Option<HoverInfo> {
    for attribute in &job.attributes {
        if span_contains(attribute.span(), offset) {
            return Some(HoverInfo {
                content: catalog::job_attribute(attribute.name())
                    .map(|doc| doc.documentation())
                    .unwrap_or_else(|| format!("**#[{}]**", attribute.name())),
                span: Some(attribute.span()),
            });
        }
    }
    if span_contains(job.command_span, offset) {
        return None;
    }
    if let Some(keyword) = tokens
        .iter()
        .find(|t| t.span.start == job.header_span.start)
        .filter(|t| span_contains(t.span, offset))
    {
        return Some(HoverInfo {
            content: catalog::JOB_KEYWORD_DOC.to_string(),
            span: Some(keyword.span),
        });
    }
    let mut lines = vec![format!("**job** `{}`", job.name.name)];
    if let Some((schedule, _)) = job.schedule() {
        lines.push(format!(
            "**Schedule:** `{schedule}`, in GMT unless the server sets `cron.timezone`"
        ));
    }
    if !job.active() {
        lines.push("Paused: pg_cron keeps it but does not run it.".to_string());
    }
    Some(HoverInfo {
        content: lines.join("  \n"),
        span: Some(job.name.span),
    })
}

/// The header, the options and what the routine returns.
fn summary(ast: &Schema, function: &FunctionDecl) -> String {
    let header = function.header();
    let signature = header
        .split_once(' ')
        .map_or(header.as_str(), |(_, rest)| rest);
    let mut lines = vec![format!("**{}** `{signature}`", function.kind.keyword())];
    let mut options = Vec::new();
    let mut placement = Vec::new();
    let mut execute = None;
    for attribute in &function.attributes {
        match attribute {
            FunctionAttribute::Language { name, .. } => {
                options.insert(0, format!("`{}`", name.value));
            }
            FunctionAttribute::Volatility { value, .. } => options.push(format!("`{value}`")),
            FunctionAttribute::Security { value, .. } => options.push(format!("`{value}`")),
            FunctionAttribute::Strict { .. } => options.push("`strict`".to_string()),
            FunctionAttribute::Schema { name, .. } => {
                placement.insert(0, format!("**Schema:** `{name}`"));
            }
            FunctionAttribute::SearchPath { schemas, .. } => placement.push(format!(
                "**search_path:** `{}`",
                schemas
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
            FunctionAttribute::ClientName { name, .. } => {
                placement.push(format!("**Client name:** `{}`", name.value));
            }
            FunctionAttribute::Execute { roles, .. } => {
                execute = Some(
                    roles
                        .iter()
                        .map(|role| format!("`{role}`"))
                        .collect::<Vec<_>>()
                        .join(", "),
                );
            }
        }
    }
    if !options.is_empty() {
        lines.push(format!("**Language:** {}", options.join(" · ")));
    }
    if !placement.is_empty() {
        lines.push(placement.join(" · "));
    }
    if let Some(roles) = execute {
        lines.push(format!("**EXECUTE:** {roles}"));
    }
    match (function.kind, &function.returns) {
        (RoutineKind::Procedure, _) => lines.push("Run with `CALL`; returns nothing.".to_string()),
        (RoutineKind::Function, None) => lines.push("Returns nothing (`void`).".to_string()),
        (RoutineKind::Function, Some(returns)) => {
            lines.push(format!("Returns {}.", returns_phrase(ast, returns)));
        }
    }
    lines.join("  \n")
}

fn returns_phrase(ast: &Schema, returns: &SignatureType) -> String {
    match returns {
        SignatureType::Trigger(_) => "a trigger (`trigger`)".to_string(),
        SignatureType::Void(_) => "nothing (`void`)".to_string(),
        SignatureType::Sql { sql, .. } => format!("`{sql}`"),
        SignatureType::Field { ty, array, .. } => match model_table(ast, ty) {
            Some(table) if *array => format!("a set of rows of `{table}` (`SETOF {table}`)"),
            Some(table) => format!("one row of `{table}`"),
            None => format!("`{ty}{}`", if *array { "[]" } else { "" }),
        },
    }
}

/// The table of the model or view `ty` names.
fn model_table(ast: &Schema, ty: &FieldType) -> Option<String> {
    let FieldType::UserType(name) = ty else {
        return None;
    };
    ast.models()
        .find(|model| &model.name.value == name)
        .map(|model| match model.schema_name() {
            Some(schema) => format!("{schema}.{}", model.table_name()),
            None => model.table_name().to_string(),
        })
}

fn type_hover(ast: &Schema, ty: &SignatureType, returns: bool) -> String {
    match ty {
        SignatureType::Trigger(_) | SignatureType::Void(_) => {
            let name = ty.to_string();
            catalog::special_return_type(&name)
                .map(|doc| doc.documentation.to_string())
                .unwrap_or(name)
        }
        SignatureType::Sql { sql, .. } => format!(
            "**SQL type** `{sql}`  \nWritten as PostgreSQL spells it; `db push` compares it as PostgreSQL resolves it."
        ),
        SignatureType::Field {
            ty: field_type,
            array,
            ..
        } => {
            if let Some(doc) = catalog::scalar_doc(field_type) {
                let mut text = format!("**{}**  \n{}", ty, doc.documentation());
                if matches!(
                    field_type,
                    FieldType::Decimal { .. }
                        | FieldType::VarChar { .. }
                        | FieldType::Char { .. }
                        | FieldType::Vector { .. }
                ) {
                    text.push_str(
                        "  \nPostgreSQL ignores the length or precision of a type in a signature.",
                    );
                }
                return text;
            }
            let FieldType::UserType(name) = field_type else {
                return format!("**{ty}**");
            };
            if let Some(decl) = ast.enums().find(|e| &e.name.value == name) {
                return format!(
                    "**enum** `{name}`{}  \nPostgreSQL type `{}`",
                    if *array { "[]" } else { "" },
                    decl.db_type_name()
                );
            }
            if let Some(decl) = ast.types().find(|t| &t.name.value == name) {
                return format!(
                    "**type** `{name}`{}  \nComposite type `{}`",
                    if *array { "[]" } else { "" },
                    decl.db_type_name()
                );
            }
            match model_table(ast, field_type) {
                Some(table) if *array && returns => format!(
                    "**{name}[]**  \nA set of rows of `{table}` (`SETOF {table}`): the function returns any number of them."
                ),
                Some(table) if *array => {
                    format!("**{name}[]**  \nAn array of rows of `{table}` (`{table}[]`).")
                }
                Some(table) => format!("**{name}**  \nOne row of `{table}`, as its row type."),
                None => format!("**{name}**"),
            }
        }
    }
}

fn attribute_hover(attribute: &FunctionAttribute, tokens: &[Token], offset: usize) -> HoverInfo {
    let span = attribute.span();
    let name = attribute.name();
    let value = tokens
        .iter()
        .filter(|t| t.span.start >= span.start && t.span.end <= span.end)
        .skip_while(|t| t.kind != TokenKind::LParen)
        .find(|t| span_contains(t.span, offset));
    if let Some(token) = value {
        let text = match &token.kind {
            TokenKind::Ident(text) | TokenKind::String(text) => Some(text.as_str()),
            _ => None,
        };
        if let Some(text) = text {
            let content = match (name, catalog::function_attribute_value(name, text)) {
                (_, Some(doc)) => Some(doc.documentation.to_string()),
                ("language", None) => Some(format!(
                    "**{text}**  \nA procedural language; its extension must be in the datasource's `extensions`."
                )),
                ("execute", None) if text != "to" => Some(format!(
                    "**{text}**  \nA role of the datasource's `roles`: it may call this routine."
                )),
                ("search_path", None) if text.is_empty() => Some(
                    "**\"\"**  \nThe empty path: every name in the body must be schema-qualified."
                        .to_string(),
                ),
                _ => None,
            };
            if let Some(content) = content {
                return HoverInfo {
                    content,
                    span: Some(token.span),
                };
            }
        }
    }
    HoverInfo {
        content: catalog::function_attribute(name)
            .map(|doc| doc.documentation())
            .unwrap_or_else(|| format!("**#[{name}]**")),
        span: Some(Span::new(span.start, span.end)),
    }
}
