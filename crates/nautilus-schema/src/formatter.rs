//! Formatter: converts a `Schema` AST back to canonical `.nautilus` source text.
//!
//! - 2-space indentation
//! - Blank lines between top-level blocks
//! - Column spacing of 1 (padding = max_width - len + 1)
//! - Field name column always padded (even for fields with no attributes)
//! - Field type column padded only for fields that have attributes
//! - Single space between attributes on the same field
//! - Key-value pairs in datasource/generator blocks are aligned
//! - Blank lines between field groups are preserved (detected via spans)
//! - Blank line inserted before model-level `@@` attributes
//! - Comments are preserved (both inline trailing comments and standalone comment lines)

use crate::ast::{
    ComputedKind, ConfigField, Declaration, Expr, FieldAttribute, FieldDecl, FieldModifier,
    FieldType, FunctionDecl, Ident, JobDecl, Literal, ModelAttribute, ReferentialAction, Schema,
    StorageStrategy, format_index_fields, format_rls,
};
use crate::lexer::{Lexer, quote_schema_string};
use crate::span::Span;

/// Format a [`Schema`] AST back to canonical `.nautilus` source text.
///
/// The original source provides comment positions and the blank lines between
/// items. Formatting the result again produces the same text.
pub fn format_schema(schema: &Schema, source: &str) -> String {
    let comments = Comments {
        source,
        spans: Lexer::comment_spans(source),
    };
    let mut out = String::new();
    let mut previous_end = 0;
    for (index, declaration) in schema.declarations.iter().enumerate() {
        let span = declaration.span();
        let gap = comments.comment_lines(previous_end, span.start);
        if index > 0 {
            let adjacent_imports = gap.is_empty()
                && matches!(
                    (&schema.declarations[index - 1], declaration),
                    (Declaration::Import(_), Declaration::Import(_))
                );
            out.push_str(if adjacent_imports { "\n" } else { "\n\n" });
        }
        if !gap.is_empty() {
            out.push_str(&gap.join("\n"));
            out.push('\n');
            if comments
                .within(previous_end, span.start)
                .last()
                .is_some_and(|last| comments.has_blank_line(last.end, span.start))
            {
                out.push('\n');
            }
        }
        match declaration {
            Declaration::Import(import) => {
                out.push_str(&format!(
                    "import {}",
                    quote_schema_string(&import.path, '"')
                ));
            }
            Declaration::Datasource(ds) => {
                let items = config_items(&ds.fields);
                out.push_str(&comments.format_block("datasource", &ds.name, span, &items));
            }
            Declaration::Generator(generator) => {
                let items = config_items(&generator.fields);
                out.push_str(&comments.format_block("generator", &generator.name, span, &items));
            }
            Declaration::Enum(en) => {
                let mut items = en
                    .variants
                    .iter()
                    .map(|variant| {
                        let mut text = variant.name.value.clone();
                        if let Some(label) = &variant.mapped_name {
                            text.push_str(&format!(" @map({})", quote_schema_string(label, '"')));
                        }
                        BlockItem::new(text, variant.span)
                    })
                    .collect::<Vec<_>>();
                if let Some((name, span)) = &en.mapped_name {
                    items.push(BlockItem::new(
                        format!("@@map({})", quote_schema_string(name, '"')),
                        *span,
                    ));
                    items.sort_by_key(|item| item.span.start);
                }
                out.push_str(&comments.format_block("enum", &en.name, span, &items));
            }
            Declaration::Model(model) => {
                let items = field_items(
                    &model.fields,
                    &model.attributes,
                    &model.attribute_spans,
                    span.end.saturating_sub(1),
                );
                out.push_str(&comments.format_block(model.keyword(), &model.name, span, &items));
            }
            Declaration::Type(composite) => {
                let items = field_items(
                    &composite.fields,
                    &composite.attributes,
                    &composite.attribute_spans,
                    span.end.saturating_sub(1),
                );
                out.push_str(&comments.format_block("type", &composite.name, span, &items));
            }
            Declaration::Function(function) => {
                out.push_str(&comments.format_function(function));
            }
            Declaration::Job(job) => {
                out.push_str(&comments.format_job(job));
            }
        }
        previous_end = span.end;
    }
    let trailing = comments.comment_lines(previous_end, source.len());
    if !trailing.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&trailing.join("\n"));
    }
    out.push('\n');
    out
}

struct BlockItem {
    text: String,
    span: Span,
    is_attribute: bool,
}

impl BlockItem {
    fn new(text: String, span: Span) -> Self {
        Self {
            text,
            span,
            is_attribute: false,
        }
    }
}

fn config_items(fields: &[ConfigField]) -> Vec<BlockItem> {
    let max_key = fields
        .iter()
        .map(|field| field.name.value.len())
        .max()
        .unwrap_or(0);
    fields
        .iter()
        .map(|field| {
            let padding = " ".repeat(max_key - field.name.value.len() + 1);
            let text = format!(
                "{}{padding}= {}",
                field.name.value,
                format_expr(&field.value)
            );
            BlockItem::new(text, field.span)
        })
        .collect()
}

fn field_items(
    fields: &[FieldDecl],
    attributes: &[ModelAttribute],
    attribute_spans: &[Span],
    end: usize,
) -> Vec<BlockItem> {
    let max_name = fields
        .iter()
        .map(|field| field.name.value.len())
        .max()
        .unwrap_or(0);
    let types = fields
        .iter()
        .map(|field| format_field_type_with_modifier(&field.field_type, field.modifier))
        .collect::<Vec<_>>();
    let max_type = types.iter().map(String::len).max().unwrap_or(0);
    let mut items = Vec::with_capacity(fields.len() + attributes.len());
    for (field, field_type) in fields.iter().zip(types) {
        let name_padding = " ".repeat(max_name - field.name.value.len() + 1);
        let mut text = format!("{}{name_padding}{field_type}", field.name.value);
        if !field.attributes.is_empty() {
            text.push_str(&" ".repeat(max_type - field_type.len() + 1));
            let attributes = field
                .attributes
                .iter()
                .map(format_field_attr)
                .collect::<Vec<_>>();
            text.push_str(&attributes.join(" "));
        }
        items.push(BlockItem::new(text, field.span));
    }
    for (index, attr) in attributes.iter().enumerate() {
        items.push(BlockItem {
            text: format_model_attr(attr),
            span: attribute_spans
                .get(index)
                .copied()
                .unwrap_or_else(|| Span::new(end, end)),
            is_attribute: true,
        });
    }
    items.sort_by_key(|item| item.span.start);
    items
}

struct Comments<'a> {
    source: &'a str,
    spans: Vec<Span>,
}

impl<'a> Comments<'a> {
    fn within(&self, from: usize, to: usize) -> impl Iterator<Item = Span> + '_ {
        let first = self.spans.partition_point(|span| span.start < from);
        self.spans[first..]
            .iter()
            .copied()
            .take_while(move |span| span.end <= to)
    }

    fn text(&self, span: Span) -> &'a str {
        self.source[span.start..span.end].trim_end()
    }

    fn has_blank_line(&self, from: usize, to: usize) -> bool {
        self.source
            .get(from..to)
            .is_some_and(|gap| gap.bytes().filter(|byte| *byte == b'\n').nth(1).is_some())
    }

    fn comment_lines(&self, from: usize, to: usize) -> Vec<&'a str> {
        let mut lines = Vec::new();
        let mut previous = from;
        for span in self.within(from, to) {
            if !lines.is_empty() && self.has_blank_line(previous, span.start) {
                lines.push("");
            }
            lines.push(self.text(span));
            previous = span.end;
        }
        lines
    }

    fn format_block(
        &self,
        keyword: &str,
        name: &Ident,
        block: Span,
        items: &[BlockItem],
    ) -> String {
        let end = block.end.saturating_sub(1);
        let mut header = format!("{keyword} {} {{", name.value);
        let mut previous_end = name.span.end;
        if let Some(after_name) = self.source.get(previous_end..end)
            && after_name.trim_start().starts_with('{')
            && let Some(brace) = after_name.find('{')
        {
            let first = items.first().map_or(end, |item| item.span.start);
            previous_end = self.push_inline(&mut header, previous_end + brace + 1, first);
        }
        let mut lines = vec![header];
        for (index, item) in items.iter().enumerate() {
            let gap = self.comment_lines(previous_end, item.span.start);
            let gap_end = self
                .within(previous_end, item.span.start)
                .next()
                .map_or(item.span.start, |span| span.start);
            if index > 0
                && (self.has_blank_line(previous_end, gap_end)
                    || item.is_attribute && !items[index - 1].is_attribute)
            {
                lines.push(String::new());
            }
            lines.extend(gap.into_iter().map(indent_comment));
            for span in self.within(item.span.start, item.span.end) {
                lines.push(indent_comment(self.text(span)));
            }

            let next = items.get(index + 1).map_or(end, |item| item.span.start);
            let mut line = format!("  {}", item.text);
            previous_end = self.push_inline(&mut line, item.span.end, next);
            lines.push(line);
        }
        lines.extend(
            self.comment_lines(previous_end, end)
                .into_iter()
                .map(indent_comment),
        );
        lines.push("}".to_string());
        lines.join("\n")
    }

    /// The `#[...]` attributes of a routine or a job in their fixed order,
    /// each with the comments written above it, then the comments of the
    /// block. Each attribute is its span, its text and its position in the
    /// order.
    fn attribute_lines(
        &self,
        attributes: &[(Span, String, usize)],
        start: usize,
        header_start: usize,
        end: usize,
    ) -> Vec<String> {
        let mut collected: Vec<(usize, Vec<String>)> = Vec::new();
        let mut previous_end = start;
        for (span, text, order) in attributes {
            let mut lines: Vec<String> = self
                .comment_lines(previous_end, span.start)
                .into_iter()
                .filter(|line| !line.is_empty())
                .map(str::to_string)
                .collect();
            let mut line = text.clone();
            let next = attributes
                .iter()
                .map(|(next, _, _)| *next)
                .find(|next| next.start > span.start)
                .map_or(header_start, |next| next.start);
            previous_end = self.push_inline(&mut line, span.end, next);
            lines.push(line);
            collected.push((*order, lines));
        }
        collected.sort_by_key(|(order, _)| *order);

        let mut lines: Vec<String> = collected.into_iter().flat_map(|(_, l)| l).collect();
        lines.extend(
            self.comment_lines(previous_end, end)
                .into_iter()
                .filter(|line| !line.is_empty())
                .map(str::to_string),
        );
        lines
    }

    /// A `function` or `procedure`: its attributes, the header, and the body
    /// as a `"""` string.
    fn format_function(&self, function: &FunctionDecl) -> String {
        let attributes: Vec<(Span, String, usize)> = function
            .attributes
            .iter()
            .map(|attribute| (attribute.span(), attribute.to_string(), attribute.order()))
            .collect();
        let mut lines = self.attribute_lines(
            &attributes,
            function.span.start,
            function.header_span.start,
            function.span.end,
        );

        let returns = function
            .returns
            .as_ref()
            .map(|returns| format!(" {returns}"))
            .unwrap_or_default();
        let params: Vec<String> = function.params.iter().map(ToString::to_string).collect();
        let header = format!(
            "{} {}({}){returns} {{",
            function.kind.keyword(),
            function.name.value,
            params.join(", ")
        );
        if header.len() <= MAX_HEADER_WIDTH || params.is_empty() {
            lines.push(header);
        } else {
            lines.push(format!(
                "{} {}(",
                function.kind.keyword(),
                function.name.value
            ));
            lines.extend(params.iter().map(|param| format!("  {param},")));
            lines.push(format!("){returns} {{"));
        }

        lines.push(format!(
            "  {}",
            crate::lexer::schema_string_literal(&function.body, "  ")
        ));
        lines.push("}".to_string());
        lines.join("\n")
    }

    /// A `job`: its attributes, the name, and the command as a string.
    fn format_job(&self, job: &JobDecl) -> String {
        let attributes: Vec<(Span, String, usize)> = job
            .attributes
            .iter()
            .map(|attribute| (attribute.span(), attribute.to_string(), attribute.order()))
            .collect();
        let mut lines = self.attribute_lines(
            &attributes,
            job.span.start,
            job.header_span.start,
            job.span.end,
        );
        lines.push(format!("job {} {{", job.name));
        lines.push(format!(
            "  {}",
            crate::lexer::schema_string_literal(&job.command, "  ")
        ));
        lines.push("}".to_string());
        lines.join("\n")
    }

    fn push_inline(&self, line: &mut String, from: usize, to: usize) -> usize {
        let mut end = from;
        for span in self.within(from, to) {
            let Some(gap) = self.source.get(end..span.start) else {
                break;
            };
            if gap.contains('\n') || !gap.trim().is_empty() {
                break;
            }
            line.push_str("  ");
            line.push_str(self.text(span));
            end = span.end;
        }
        end
    }
}

/// The widest `function` header kept on one line.
const MAX_HEADER_WIDTH: usize = 100;

/// A routine body as source: a `"""` string unless one cannot hold it.
fn indent_comment(comment: &str) -> String {
    if comment.is_empty() {
        String::new()
    } else {
        format!("  {comment}")
    }
}

fn format_field_type_with_modifier(ft: &FieldType, modifier: FieldModifier) -> String {
    format!("{ft}{}", modifier.suffix())
}

/// Format a field-level attribute (`@id`, `@default(…)`, …).
fn format_field_attr(attr: &FieldAttribute) -> String {
    match attr {
        FieldAttribute::Id => "@id".to_string(),
        FieldAttribute::Unique => "@unique".to_string(),
        FieldAttribute::Ignore { .. } => "@ignore".to_string(),
        FieldAttribute::Omit { .. } => "@omit".to_string(),

        FieldAttribute::Default(expr, _) => format!("@default({})", format_expr(expr)),

        FieldAttribute::Map(name) => format!("@map({})", quote_schema_string(name, '"')),

        FieldAttribute::Store { strategy, .. } => match strategy {
            StorageStrategy::Json => "@store(json)".to_string(),
            StorageStrategy::Native => "@store(native)".to_string(),
        },

        FieldAttribute::Relation {
            name,
            fields,
            references,
            on_delete,
            on_update,
            ..
        } => {
            let mut args: Vec<String> = Vec::new();

            if let Some(n) = name {
                args.push(format!("name: {}", quote_schema_string(n, '"')));
            }
            if let Some(flds) = fields {
                let names: Vec<_> = flds.iter().map(|i| i.value.clone()).collect();
                args.push(format!("fields: [{}]", names.join(", ")));
            }
            if let Some(refs) = references {
                let names: Vec<_> = refs.iter().map(|i| i.value.clone()).collect();
                args.push(format!("references: [{}]", names.join(", ")));
            }
            if let Some(action) = on_delete {
                args.push(format!("onDelete: {}", format_referential_action(action)));
            }
            if let Some(action) = on_update {
                args.push(format!("onUpdate: {}", format_referential_action(action)));
            }

            format!("@relation({})", args.join(", "))
        }

        FieldAttribute::UpdatedAt { .. } => "@updatedAt".to_string(),

        FieldAttribute::Computed { expr, kind, .. } => {
            let kind_str = match kind {
                ComputedKind::Stored => "Stored",
                ComputedKind::Virtual => "Virtual",
            };
            format!("@computed({}, {})", expr, kind_str)
        }

        FieldAttribute::Check { expr, .. } => format!("@check({})", expr),
    }
}

/// Format a model-level attribute (`@@map`, `@@id`, `@@unique`, `@@index`).
fn format_model_attr(attr: &ModelAttribute) -> String {
    match attr {
        ModelAttribute::Map(name) => format!("@@map({})", quote_schema_string(name, '"')),
        ModelAttribute::Id(fields) => {
            let names: Vec<_> = fields.iter().map(|i| i.value.clone()).collect();
            format!("@@id([{}])", names.join(", "))
        }
        ModelAttribute::Unique(fields) => {
            let names: Vec<_> = fields.iter().map(|i| i.value.clone()).collect();
            format!("@@unique([{}])", names.join(", "))
        }
        ModelAttribute::Index {
            fields,
            orders,
            index_type,
            opclass,
            m,
            ef_construction,
            lists,
            name,
            map,
            predicate,
            ..
        } => {
            let mut s = format!("@@index([{}])", format_index_fields(fields, orders));
            if index_type.is_some()
                || opclass.is_some()
                || m.is_some()
                || ef_construction.is_some()
                || lists.is_some()
                || name.is_some()
                || map.is_some()
                || predicate.is_some()
            {
                s.pop();
                if let Some(t) = index_type {
                    s.push_str(&format!(", type: {}", t.value));
                }
                if let Some(opclass) = opclass {
                    s.push_str(&format!(", opclass: {}", opclass.value));
                }
                if let Some(m) = m {
                    s.push_str(&format!(", m: {}", m));
                }
                if let Some(ef_construction) = ef_construction {
                    s.push_str(&format!(", ef_construction: {}", ef_construction));
                }
                if let Some(lists) = lists {
                    s.push_str(&format!(", lists: {}", lists));
                }
                if let Some(n) = name {
                    s.push_str(&format!(", name: {}", quote_schema_string(n, '"')));
                }
                if let Some(m) = map {
                    s.push_str(&format!(", map: {}", quote_schema_string(m, '"')));
                }
                if let Some(predicate) = predicate {
                    s.push_str(&format!(", where: {}", predicate));
                }
                s.push(')');
            }
            s
        }

        ModelAttribute::Check { expr, .. } => format!("@@check({})", expr),
        ModelAttribute::Ignore { .. } => "@@ignore".to_string(),
        ModelAttribute::External { .. } => "@@external".to_string(),
        ModelAttribute::Rls { enabled, force, .. } => format_rls(*enabled, *force),
        ModelAttribute::Policy(policy) => policy.to_string(),
        ModelAttribute::Grant(grant) => grant.to_string(),
        ModelAttribute::Trigger(trigger) => trigger.to_string(),
        ModelAttribute::Schema { name, .. } => {
            format!("@@schema({})", quote_schema_string(name, '"'))
        }
    }
}

/// Format a [`ReferentialAction`] to the identifier form used in the schema language.
fn format_referential_action(action: &ReferentialAction) -> &'static str {
    match action {
        ReferentialAction::Cascade => "Cascade",
        ReferentialAction::Restrict => "Restrict",
        ReferentialAction::NoAction => "NoAction",
        ReferentialAction::SetNull => "SetNull",
        ReferentialAction::SetDefault => "SetDefault",
    }
}

/// Format an [`Expr`] node to its source representation.
pub(crate) fn format_expr(expr: &Expr) -> String {
    match expr {
        Expr::Literal(lit) => format_literal(lit),

        Expr::FunctionCall { name, args, .. } => {
            if args.is_empty() {
                format!("{}()", name.value)
            } else {
                let formatted: Vec<_> = args.iter().map(format_expr).collect();
                format!("{}({})", name.value, formatted.join(", "))
            }
        }

        Expr::Array { elements, .. } => {
            let formatted: Vec<_> = elements.iter().map(format_expr).collect();
            format!("[{}]", formatted.join(", "))
        }

        Expr::NamedArg { name, value, .. } => {
            format!("{} = {}", name.value, format_expr(value))
        }

        Expr::Ident(ident) => ident.value.clone(),
    }
}

/// Format a [`Literal`] to its source representation.
fn format_literal(lit: &Literal) -> String {
    match lit {
        Literal::String(s, _) => crate::lexer::schema_string_literal(s, "    "),
        Literal::Number(n, _) => n.clone(),
        Literal::Boolean(b, _) => b.to_string(),
    }
}
