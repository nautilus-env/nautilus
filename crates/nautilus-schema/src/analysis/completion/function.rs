//! Completion inside `function`, `procedure` and `job` blocks and the
//! `#[...]` attributes above them.
//!
//! The position is read from the tokens, like the rest of completion: a
//! routine being typed rarely parses. Each position offers what the grammar
//! takes there and nothing else: attribute names after `#[`, the values of
//! the attribute whose parentheses hold the cursor, types after an argument
//! name and after the closing parenthesis, defaults after `=`, and nothing in
//! the body string. The attributes offered are those of the block the lines
//! below lead to, or of the one the attributes already written belong to.

use super::{CompletionItem, CompletionKind, attribute_item};
use crate::analysis::catalog;
use crate::analysis::references::token_name;
use crate::ast::RoutineKind;
use crate::token::{Token, TokenKind};

/// Completions for a position inside a routine or its attributes; `None`
/// when `offset` is elsewhere.
pub(super) fn routine_completions_at(
    tokens: &[Token],
    offset: usize,
    provider: Option<&str>,
) -> Option<Vec<CompletionItem>> {
    let in_string = tokens.iter().find(|token| {
        matches!(token.kind, TokenKind::String(_))
            && token.span.start < offset
            && offset < token.span.end
    });
    let scan_end = in_string.map_or(offset, |token| token.span.start);
    let mut before: Vec<&Token> = tokens
        .iter()
        .filter(|token| token.span.end <= scan_end && token.kind != TokenKind::Eof)
        .collect();
    if in_string.is_none()
        && before
            .last()
            .is_some_and(|token| token.span.end == offset && is_word(&token.kind))
    {
        before.pop();
    }

    let scan = Scan::run(&before);
    let context = Context::new(tokens, provider);

    if in_string.is_some() {
        return match scan.spot {
            Spot::Outside | Spot::Other(_) => None,
            Spot::AttrArgs { ref name, .. } if name == "schema" || name == "search_path" => {
                Some(context.schema_names(false))
            }
            _ => Some(Vec::new()),
        };
    }

    match scan.spot {
        Spot::Outside if !scan.pending.is_empty() && scan.at_line_start => {
            Some(header_snippets(&scan.pending))
        }
        Spot::Outside | Spot::Other(_) => None,
        Spot::AttrOpen => Some(attribute_name_items(
            &attributes_in_use(&scan.pending, tokens, offset),
            following_block(tokens, offset),
            true,
        )),
        Spot::AttrName => Some(attribute_name_items(
            &attributes_in_use(&scan.pending, tokens, offset),
            following_block(tokens, offset),
            false,
        )),
        Spot::AttrArgs { name, args } => Some(context.attribute_values(&name, &args)),
        Spot::AttrAfterName
        | Spot::AttrClosed
        | Spot::Name
        | Spot::AfterName
        | Spot::JobName
        | Spot::JobAfterName => Some(Vec::new()),
        Spot::Param { depth, .. } if depth > 0 => Some(Vec::new()),
        Spot::Param {
            stage: ParamStage::Type,
            ..
        } => Some(context.signature_types(false)),
        Spot::Param {
            stage: ParamStage::Default,
            ..
        } => Some(default_items()),
        Spot::Param { .. } => Some(Vec::new()),
        Spot::Returns(RoutineKind::Function) => Some(context.signature_types(true)),
        Spot::Returns(RoutineKind::Procedure) | Spot::AfterReturns => Some(Vec::new()),
        Spot::Body { has_string: false } => Some(vec![CompletionItem::with_snippet(
            "\"\"\"",
            "\"\"\"\n$0\n\"\"\"",
            CompletionKind::Keyword,
            Some("The body: a multi-line string".to_string()),
        )]),
        Spot::Body { has_string: true } => Some(Vec::new()),
    }
}

/// The top-level snippets that declare a routine, attribute included.
pub(super) fn routine_snippets() -> Vec<CompletionItem> {
    vec![
        CompletionItem::with_snippet(
            "function",
            "#[language(${1|plpgsql,sql|})]\nfunction ${2:name}($3) ${4:Int} {\n  \"\"\"\n  $0\n  \"\"\"\n}",
            CompletionKind::Keyword,
            Some("Define a PostgreSQL function".to_string()),
        ),
        CompletionItem::with_snippet(
            "procedure",
            "#[language(plpgsql)]\nprocedure ${1:name}($2) {\n  \"\"\"\n  $0\n  \"\"\"\n}",
            CompletionKind::Keyword,
            Some("Define a PostgreSQL procedure".to_string()),
        ),
    ]
}

/// The top-level snippet that declares a job, its schedule included.
pub(super) fn job_snippet() -> CompletionItem {
    CompletionItem::with_snippet(
        "job",
        "#[schedule(\"${1:0 3 * * *}\")]\njob ${2:name} {\n  \"\"\"\n  $0\n  \"\"\"\n}",
        CompletionKind::Keyword,
        Some("Define a pg_cron job".to_string()),
    )
}

/// The block a declaration opened by `word` declares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Block {
    Routine(RoutineKind),
    Job,
}

fn block(word: &str) -> Option<Block> {
    match word {
        "job" => Some(Block::Job),
        _ => routine(word).map(Block::Routine),
    }
}

/// The block the attributes `written` belong to, when one of them says.
fn block_of_attributes(written: &[String]) -> Option<Block> {
    if written
        .iter()
        .any(|name| catalog::job_attribute(name).is_some())
    {
        Some(Block::Job)
    } else if written
        .iter()
        .any(|name| catalog::function_attribute(name).is_some())
    {
        Some(Block::Routine(RoutineKind::Function))
    } else {
        None
    }
}

/// The headers offered on the line after the attributes: a job after job
/// attributes, a function or a procedure after routine ones, a procedure
/// only when no attribute already written rules it out.
fn header_snippets(pending: &[String]) -> Vec<CompletionItem> {
    if block_of_attributes(pending) == Some(Block::Job) {
        return vec![CompletionItem::with_snippet(
            "job",
            "job ${1:name} {\n  \"\"\"\n  $0\n  \"\"\"\n}",
            CompletionKind::Keyword,
            Some("Declare the job these attributes describe".to_string()),
        )];
    }
    let mut items = vec![CompletionItem::with_snippet(
        "function",
        "function ${1:name}($2) ${3:Int} {\n  \"\"\"\n  $0\n  \"\"\"\n}",
        CompletionKind::Keyword,
        Some("Declare the function these attributes describe".to_string()),
    )];
    if !pending
        .iter()
        .any(|name| name == "volatility" || name == "strict")
    {
        items.push(CompletionItem::with_snippet(
            "procedure",
            "procedure ${1:name}($2) {\n  \"\"\"\n  $0\n  \"\"\"\n}",
            CompletionKind::Keyword,
            Some("Declare the procedure these attributes describe".to_string()),
        ));
    }
    items
}

/// The attributes not yet written on this block; after a bare `#`, each
/// inserted with its brackets. The block is the one the lines below declare,
/// or the one the attributes written belong to; when neither says, both
/// kinds are offered.
fn attribute_name_items(
    used: &[String],
    following: Option<Block>,
    with_brackets: bool,
) -> Vec<CompletionItem> {
    let block = following.or_else(|| block_of_attributes(used));
    let docs: Vec<&catalog::AttributeDoc> = match block {
        Some(Block::Job) => catalog::JOB_ATTRIBUTES.iter().collect(),
        Some(Block::Routine(_)) => catalog::FUNCTION_ATTRIBUTES.iter().collect(),
        None => catalog::FUNCTION_ATTRIBUTES
            .iter()
            .chain(catalog::JOB_ATTRIBUTES)
            .collect(),
    };
    docs.into_iter()
        .filter(|doc| !used.iter().any(|name| name == doc.name))
        .filter(|doc| {
            block != Some(Block::Routine(RoutineKind::Procedure))
                || !matches!(doc.name, "volatility" | "strict")
        })
        .map(|doc| {
            let mut item = attribute_item(doc, CompletionKind::FunctionAttribute);
            if with_brackets {
                let inner = item
                    .insert_text
                    .take()
                    .unwrap_or_else(|| doc.name.to_string());
                item.insert_text = Some(format!("[{inner}]"));
                item.is_snippet = doc.snippet.is_some();
            }
            item
        })
        .collect()
}

fn default_items() -> Vec<CompletionItem> {
    vec![
        CompletionItem::with_snippet(
            "dbgenerated(\"\")",
            "dbgenerated(\"${1:sql}\")",
            CompletionKind::Value,
            Some("A SQL expression as the default".to_string()),
        ),
        CompletionItem::new(
            "true",
            CompletionKind::Value,
            Some("Boolean literal".to_string()),
        ),
        CompletionItem::new(
            "false",
            CompletionKind::Value,
            Some("Boolean literal".to_string()),
        ),
    ]
}

/// What the document declares that a routine position can name.
struct Context {
    provider: Option<String>,
    models: Vec<String>,
    views: Vec<String>,
    enums: Vec<String>,
    composite_types: Vec<String>,
    schemas: Vec<String>,
    roles: Vec<String>,
    extensions: Vec<String>,
}

impl Context {
    fn new(tokens: &[Token], provider: Option<&str>) -> Self {
        let mut context = Self {
            provider: provider.map(str::to_string),
            models: Vec::new(),
            views: Vec::new(),
            enums: Vec::new(),
            composite_types: Vec::new(),
            schemas: datasource_list(tokens, "schemas"),
            roles: datasource_list(tokens, "roles"),
            extensions: datasource_list(tokens, "extensions"),
        };
        let mut depth = 0usize;
        let significant: Vec<&Token> = tokens
            .iter()
            .filter(|token| token.kind != TokenKind::Newline)
            .collect();
        for (i, token) in significant.iter().enumerate() {
            match token.kind {
                TokenKind::LBrace => depth += 1,
                TokenKind::RBrace => depth = depth.saturating_sub(1),
                _ if depth > 0 => {}
                TokenKind::Model | TokenKind::View | TokenKind::Enum | TokenKind::Type => {
                    let Some(TokenKind::Ident(name)) = significant.get(i + 1).map(|t| &t.kind)
                    else {
                        continue;
                    };
                    let list = match token.kind {
                        TokenKind::Model => &mut context.models,
                        TokenKind::View => &mut context.views,
                        TokenKind::Enum => &mut context.enums,
                        _ => &mut context.composite_types,
                    };
                    list.push(name.clone());
                }
                _ => {}
            }
        }
        context
    }

    /// The types an argument takes or, with `returns`, a function returns.
    fn signature_types(&self, returns: bool) -> Vec<CompletionItem> {
        let mut items: Vec<CompletionItem> = catalog::SCALAR_TYPES
            .iter()
            .filter(|doc| doc.supported_by(self.provider.as_deref()))
            .filter(|doc| doc.snippet.is_none() && doc.label != "Decimal")
            .map(|doc| CompletionItem::new(doc.label, CompletionKind::Type, Some(doc.detail())))
            .collect();
        items.extend(self.enums.iter().map(|name| {
            CompletionItem::new(
                name.clone(),
                CompletionKind::EnumName,
                Some("Enum".to_string()),
            )
        }));
        items.extend(self.composite_types.iter().map(|name| {
            CompletionItem::new(
                name.clone(),
                CompletionKind::Type,
                Some("Composite type".to_string()),
            )
        }));
        for (names, what) in [(&self.models, "model"), (&self.views, "view")] {
            for name in names {
                items.push(CompletionItem::new(
                    name.clone(),
                    CompletionKind::ModelName,
                    Some(format!("One row of the {what}'s table")),
                ));
                if returns {
                    items.push(CompletionItem::new(
                        format!("{name}[]"),
                        CompletionKind::ModelName,
                        Some(format!("A set of rows of the {what}'s table (SETOF)")),
                    ));
                }
            }
        }
        if returns {
            items.extend(catalog::SPECIAL_RETURN_TYPES.iter().map(|doc| {
                CompletionItem::new(
                    doc.value,
                    CompletionKind::Type,
                    Some(doc.detail.to_string()),
                )
            }));
        }
        items.push(CompletionItem::with_insert(
            "\"numeric\"",
            "\"numeric\"",
            CompletionKind::Type,
            Some("numeric of any precision: Decimal needs (p, s)".to_string()),
        ));
        items.push(CompletionItem::with_snippet(
            "\"sql type\"",
            "\"${1:tsvector}\"",
            CompletionKind::Type,
            Some("A SQL type as PostgreSQL spells it".to_string()),
        ));
        items
    }

    /// The values the attribute `name` takes after the arguments already
    /// written, `args`.
    fn attribute_values(&self, name: &str, args: &[Token]) -> Vec<CompletionItem> {
        let value_items = |values: &[catalog::ValueDoc]| -> Vec<CompletionItem> {
            values
                .iter()
                .map(|doc| {
                    CompletionItem::new(
                        doc.value,
                        CompletionKind::Value,
                        Some(doc.detail.to_string()),
                    )
                })
                .collect()
        };
        match name {
            _ if name != "search_path" && name != "execute" && !args.is_empty() => Vec::new(),
            "volatility" => value_items(catalog::VOLATILITY_VALUES),
            "security" => value_items(catalog::SECURITY_VALUES),
            "language" => {
                let mut items = value_items(catalog::BUILTIN_LANGUAGES);
                items.extend(
                    self.extensions
                        .iter()
                        .filter(|name| name.starts_with("pl") && name.as_str() != "plpgsql")
                        .map(|name| {
                            CompletionItem::new(
                                name.clone(),
                                CompletionKind::Value,
                                Some(format!("Procedural language of the {name} extension")),
                            )
                        }),
                );
                items
            }
            "schema" => self.schema_names(true),
            "search_path" => self.search_path_values(args),
            "execute" => self.execute_values(args),
            "schedule" => catalog::SCHEDULE_EXAMPLES
                .iter()
                .map(|doc| {
                    CompletionItem::with_insert(
                        format!("\"{}\"", doc.value),
                        format!("\"{}\"", doc.value),
                        CompletionKind::Value,
                        Some(doc.detail.to_string()),
                    )
                })
                .collect(),
            "active" => vec![
                CompletionItem::new(
                    "false",
                    CompletionKind::Value,
                    Some("Pause the job".to_string()),
                ),
                CompletionItem::new(
                    "true",
                    CompletionKind::Value,
                    Some("The job runs (the default)".to_string()),
                ),
            ],
            _ => Vec::new(),
        }
    }

    /// The datasource's schemas, as strings or, inside one, bare.
    fn schema_names(&self, quoted: bool) -> Vec<CompletionItem> {
        self.schemas
            .iter()
            .map(|schema| {
                let detail = Some("A schema of the datasource".to_string());
                if quoted {
                    CompletionItem::with_insert(
                        schema.clone(),
                        format!("\"{schema}\""),
                        CompletionKind::Value,
                        detail,
                    )
                } else {
                    CompletionItem::new(schema.clone(), CompletionKind::Value, detail)
                }
            })
            .collect()
    }

    fn search_path_values(&self, args: &[Token]) -> Vec<CompletionItem> {
        let written = written_names(args);
        if written.iter().any(String::is_empty) || ends_with_value(args) {
            return Vec::new();
        }
        let mut items = Vec::new();
        if written.is_empty() {
            items.push(CompletionItem::with_insert(
                "\"\"",
                "\"\"",
                CompletionKind::Value,
                Some("The empty path: qualify every name in the body".to_string()),
            ));
        }
        let mut schemas = self.schemas.clone();
        if !schemas.iter().any(|schema| schema == "public") {
            schemas.push("public".to_string());
        }
        items.extend(
            schemas
                .into_iter()
                .filter(|schema| !written.contains(schema))
                .map(|schema| {
                    let insert = if is_plain_identifier(&schema) {
                        schema.clone()
                    } else {
                        format!("\"{schema}\"")
                    };
                    CompletionItem::with_insert(
                        schema,
                        insert,
                        CompletionKind::Value,
                        Some("Schema searched for unqualified names".to_string()),
                    )
                }),
        );
        items
    }

    fn execute_values(&self, args: &[Token]) -> Vec<CompletionItem> {
        let opened = args.iter().position(|t| t.kind == TokenKind::LBracket);
        let Some(opened) = opened else {
            return if args.is_empty() {
                vec![CompletionItem::with_snippet(
                    "to: []",
                    "to: [$1]",
                    CompletionKind::Keyword,
                    Some("The roles that may call the routine".to_string()),
                )]
            } else {
                Vec::new()
            };
        };
        let inside = &args[opened + 1..];
        if inside.iter().any(|t| t.kind == TokenKind::RBracket) || ends_with_value(inside) {
            return Vec::new();
        }
        let written = written_names(inside);
        self.roles
            .iter()
            .filter(|role| !written.contains(role))
            .map(|role| {
                let insert = if is_plain_identifier(role) {
                    role.clone()
                } else {
                    format!("\"{role}\"")
                };
                CompletionItem::with_insert(
                    role.clone(),
                    insert,
                    CompletionKind::Value,
                    Some("A role of the datasource's roles".to_string()),
                )
            })
            .collect()
    }
}

/// Where the cursor sits, as the scan of the tokens before it left it.
#[derive(Debug, Clone, PartialEq)]
enum Spot {
    /// At the top level, outside any routine.
    Outside,
    /// Inside a block that is not a routine, at this brace depth.
    Other(usize),
    /// After a `#` at the start of a line.
    AttrOpen,
    /// After `#[`.
    AttrName,
    /// After `#[name`.
    AttrAfterName,
    /// Inside `#[name(...)`, after the tokens `args`.
    AttrArgs { name: String, args: Vec<Token> },
    /// After `#[name(...)`.
    AttrClosed,
    /// After `function` or `procedure`.
    Name,
    /// After the routine's name.
    AfterName,
    /// After `job`.
    JobName,
    /// After the job's name.
    JobAfterName,
    /// Inside the argument list.
    Param {
        kind: RoutineKind,
        stage: ParamStage,
        depth: usize,
    },
    /// After the argument list.
    Returns(RoutineKind),
    /// After the return type.
    AfterReturns,
    /// Inside the braces.
    Body { has_string: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParamStage {
    Name,
    Type,
    AfterType,
    Default,
    AfterDefault,
}

struct Scan {
    spot: Spot,
    /// The attributes written since the last declaration.
    pending: Vec<String>,
    at_line_start: bool,
}

impl Scan {
    fn run(tokens: &[&Token]) -> Self {
        let mut scan = Scan {
            spot: Spot::Outside,
            pending: Vec::new(),
            at_line_start: true,
        };
        let mut kind = RoutineKind::Function;
        let mut current_attr = String::new();
        for token in tokens {
            let line_start = scan.at_line_start;
            scan.at_line_start = token.kind == TokenKind::Newline;
            let spot = std::mem::replace(&mut scan.spot, Spot::Outside);
            scan.spot = match (spot, &token.kind) {
                (Spot::Outside, TokenKind::Newline) => Spot::Outside,
                (Spot::Outside, TokenKind::Hash) if line_start => Spot::AttrOpen,
                (Spot::Outside, TokenKind::Ident(word))
                    if line_start && routine(word).is_some() =>
                {
                    kind = routine(word).unwrap_or(RoutineKind::Function);
                    Spot::Name
                }
                (Spot::Outside, TokenKind::Ident(word)) if line_start && word == "job" => {
                    Spot::JobName
                }
                (Spot::Outside, TokenKind::LBrace) => {
                    scan.pending.clear();
                    Spot::Other(1)
                }
                (Spot::Outside, _) => {
                    scan.pending.clear();
                    Spot::Outside
                }
                (Spot::Other(depth), TokenKind::LBrace) => Spot::Other(depth + 1),
                (Spot::Other(1), TokenKind::RBrace) => Spot::Outside,
                (Spot::Other(depth), TokenKind::RBrace) => Spot::Other(depth - 1),
                (Spot::Other(depth), _) => Spot::Other(depth),

                (Spot::AttrOpen, TokenKind::LBracket) => Spot::AttrName,
                (Spot::AttrName, word) if is_word(word) => {
                    current_attr = word_text(word);
                    Spot::AttrAfterName
                }
                (Spot::AttrAfterName, TokenKind::LParen) => Spot::AttrArgs {
                    name: current_attr.clone(),
                    args: Vec::new(),
                },
                (Spot::AttrAfterName | Spot::AttrClosed, TokenKind::RBracket) => {
                    scan.pending.push(current_attr.clone());
                    Spot::Outside
                }
                (Spot::AttrArgs { args, .. }, TokenKind::RParen) if paren_depth(&args) == 0 => {
                    Spot::AttrClosed
                }
                (Spot::AttrArgs { name, args }, TokenKind::Newline) => {
                    Spot::AttrArgs { name, args }
                }
                (Spot::AttrArgs { name, mut args }, _) => {
                    args.push((*token).clone());
                    Spot::AttrArgs { name, args }
                }
                (Spot::AttrOpen | Spot::AttrName | Spot::AttrAfterName | Spot::AttrClosed, _) => {
                    Spot::Outside
                }

                (Spot::Name, word) if is_word(word) => Spot::AfterName,
                (Spot::AfterName, TokenKind::LParen) => Spot::Param {
                    kind,
                    stage: ParamStage::Name,
                    depth: 0,
                },
                (Spot::Name | Spot::AfterName, _) => Spot::Outside,

                (Spot::JobName, TokenKind::String(_)) => Spot::JobAfterName,
                (Spot::JobName, word) if is_word(word) => Spot::JobAfterName,
                (Spot::JobAfterName, TokenKind::Newline) => Spot::JobAfterName,
                (Spot::JobAfterName, TokenKind::LBrace) => Spot::Body { has_string: false },
                (Spot::JobName | Spot::JobAfterName, _) => Spot::Outside,

                (Spot::Param { kind, stage, depth }, token_kind) => {
                    param_step(kind, stage, depth, token_kind)
                }

                (Spot::Returns(_), TokenKind::LBrace) | (Spot::AfterReturns, TokenKind::LBrace) => {
                    Spot::Body { has_string: false }
                }
                (Spot::Returns(kind), TokenKind::Newline) => Spot::Returns(kind),
                (Spot::Returns(_), _) | (Spot::AfterReturns, _) => Spot::AfterReturns,

                (Spot::Body { .. }, TokenKind::RBrace) => {
                    scan.pending.clear();
                    Spot::Outside
                }
                (Spot::Body { .. }, TokenKind::String(_)) => Spot::Body { has_string: true },
                (Spot::Body { has_string }, _) => Spot::Body { has_string },
            };
        }
        scan
    }
}

/// One token of an argument list.
fn param_step(kind: RoutineKind, stage: ParamStage, depth: usize, token: &TokenKind) -> Spot {
    let param = |stage, depth| Spot::Param { kind, stage, depth };
    match token {
        TokenKind::Newline => param(stage, depth),
        TokenKind::LParen | TokenKind::LBracket if stage != ParamStage::Name => {
            param(stage, depth + 1)
        }
        TokenKind::RParen | TokenKind::RBracket if depth > 0 => param(stage, depth - 1),
        _ if depth > 0 => param(stage, depth),
        TokenKind::RParen => Spot::Returns(kind),
        TokenKind::Comma => param(ParamStage::Name, 0),
        TokenKind::Equal if stage == ParamStage::AfterType => param(ParamStage::Default, 0),
        _ => match stage {
            ParamStage::Name => param(ParamStage::Type, 0),
            ParamStage::Type => param(ParamStage::AfterType, 0),
            ParamStage::AfterType => param(ParamStage::AfterType, 0),
            ParamStage::Default | ParamStage::AfterDefault => param(ParamStage::AfterDefault, 0),
        },
    }
}

fn routine(word: &str) -> Option<RoutineKind> {
    match word {
        "function" => Some(RoutineKind::Function),
        "procedure" => Some(RoutineKind::Procedure),
        _ => None,
    }
}

/// A token that can be a name being typed: an identifier or a keyword.
fn is_word(kind: &TokenKind) -> bool {
    matches!(kind, TokenKind::Ident(_)) || kind.is_keyword()
}

fn word_text(kind: &TokenKind) -> String {
    token_name(kind)
        .map(|name| name.into_owned())
        .unwrap_or_default()
}

fn paren_depth(args: &[Token]) -> usize {
    args.iter().fold(0usize, |depth, token| match token.kind {
        TokenKind::LParen => depth + 1,
        TokenKind::RParen => depth.saturating_sub(1),
        _ => depth,
    })
}

/// The names written in a list of arguments, strings included.
fn written_names(args: &[Token]) -> Vec<String> {
    args.iter()
        .filter_map(|token| match &token.kind {
            TokenKind::Ident(name) | TokenKind::String(name) => Some(name.clone()),
            _ => None,
        })
        .collect()
}

/// Whether the list ends with a value, so the next thing to write is a comma.
fn ends_with_value(args: &[Token]) -> bool {
    matches!(
        args.last().map(|token| &token.kind),
        Some(TokenKind::Ident(_) | TokenKind::String(_))
    )
}

fn is_plain_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// The attributes this block already has: the ones above the cursor and the
/// ones on the lines between it and the block's keyword.
fn attributes_in_use(pending: &[String], tokens: &[Token], offset: usize) -> Vec<String> {
    let mut used = pending.to_vec();
    let after = following_lines(tokens, offset);
    let mut i = 0;
    while i + 2 < after.len() {
        if after[i].kind == TokenKind::Hash
            && after[i + 1].kind == TokenKind::LBracket
            && is_word(&after[i + 2].kind)
        {
            used.push(word_text(&after[i + 2].kind));
            i += 3;
        } else if let TokenKind::Ident(word) = &after[i].kind
            && block(word).is_some()
        {
            break;
        } else {
            i += 1;
        }
    }
    used
}

/// The block the attribute lines after `offset` lead to.
fn following_block(tokens: &[Token], offset: usize) -> Option<Block> {
    let after = following_lines(tokens, offset);
    let mut line_start = true;
    for token in after {
        match &token.kind {
            TokenKind::Newline => {
                line_start = true;
                continue;
            }
            TokenKind::Ident(word) if line_start => return block(word),
            TokenKind::Hash if line_start => {}
            _ if line_start => return None,
            _ => {}
        }
        line_start = false;
    }
    None
}

/// The tokens from the line after the one holding `offset`.
fn following_lines(tokens: &[Token], offset: usize) -> &[Token] {
    let start = tokens.partition_point(|token| token.span.start < offset);
    let rest = &tokens[start..];
    match rest
        .iter()
        .position(|token| token.kind == TokenKind::Newline)
    {
        Some(newline) => &rest[newline..],
        None => &[],
    }
}

/// The entries of the datasource's `key = [...]` array: names and strings,
/// and the `name = "..."` of a structured entry.
fn datasource_list(tokens: &[Token], key: &str) -> Vec<String> {
    let significant: Vec<&Token> = tokens
        .iter()
        .filter(|token| token.kind != TokenKind::Newline)
        .collect();
    let Some(block) = significant
        .iter()
        .position(|token| token.kind == TokenKind::Datasource)
    else {
        return Vec::new();
    };
    let mut depth = 0usize;
    let mut i = block;
    while i < significant.len() {
        match &significant[i].kind {
            TokenKind::LBrace => depth += 1,
            TokenKind::RBrace => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    break;
                }
            }
            TokenKind::Ident(name)
                if depth == 1
                    && name == key
                    && significant.get(i + 1).map(|t| &t.kind) == Some(&TokenKind::Equal)
                    && significant.get(i + 2).map(|t| &t.kind) == Some(&TokenKind::LBracket) =>
            {
                return list_entries(&significant[i + 3..]);
            }
            _ => {}
        }
        i += 1;
    }
    Vec::new()
}

fn list_entries(tokens: &[&Token]) -> Vec<String> {
    let mut entries = Vec::new();
    let mut parens = 0usize;
    for (i, token) in tokens.iter().enumerate() {
        let next = tokens.get(i + 1).map(|t| &t.kind);
        match &token.kind {
            TokenKind::RBracket if parens == 0 => break,
            TokenKind::LParen => parens += 1,
            TokenKind::RParen => parens = parens.saturating_sub(1),
            TokenKind::Ident(name) | TokenKind::String(name)
                if parens == 0 && next != Some(&TokenKind::LParen) =>
            {
                entries.push(name.clone());
            }
            TokenKind::String(name)
                if parens > 0
                    && i >= 2
                    && tokens[i - 1].kind == TokenKind::Equal
                    && matches!(&tokens[i - 2].kind, TokenKind::Ident(arg) if arg == "name") =>
            {
                entries.push(name.clone());
            }
            _ => {}
        }
    }
    entries
}
