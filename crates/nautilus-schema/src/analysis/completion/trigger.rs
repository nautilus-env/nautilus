//! Completion inside `@@trigger(…)`.
//!
//! Read from the tokens, since an attribute being typed rarely parses: after a
//! comma the arguments not yet written, after `before:` or `after:` the events
//! not yet in the list, the model's fields inside `of: […]`, the trigger
//! functions the schema declares after `execute:`, and the values of `each:`
//! and `enabled:`.

use super::{CompletionItem, CompletionKind};
use crate::ast::TriggerEvent;
use crate::token::{Token, TokenKind};

/// Completions for a position inside the arguments of `@@trigger`; `None`
/// when `offset` is elsewhere.
pub(super) fn trigger_completions_at(
    tokens: &[Token],
    offset: usize,
) -> Option<Vec<CompletionItem>> {
    let open = attribute_open(tokens, offset)?;
    if tokens.iter().any(|token| {
        matches!(token.kind, TokenKind::String(_))
            && token.span.start < offset
            && offset < token.span.end
    }) {
        return Some(Vec::new());
    }

    let mut before: Vec<&Token> = tokens[open + 1..]
        .iter()
        .filter(|token| token.span.end <= offset && token.kind != TokenKind::Newline)
        .collect();
    if before
        .last()
        .is_some_and(|token| token.span.end == offset && is_word(&token.kind))
    {
        before.pop();
    }
    let written = written_keys(&tokens[open + 1..]);

    if let Some(bracket) = unclosed_bracket(&before) {
        let key = key_before(&before[..bracket])?;
        let listed: Vec<String> = before[bracket + 1..]
            .iter()
            .filter_map(|token| word(&token.kind))
            .collect();
        return Some(match key.as_str() {
            "before" | "after" => event_items(&listed),
            "of" => model_fields(tokens, open)
                .into_iter()
                .filter(|field| !listed.contains(field))
                .map(|field| {
                    CompletionItem::new(
                        field,
                        CompletionKind::FieldName,
                        Some("Fires on an update of this field".to_string()),
                    )
                })
                .collect(),
            _ => Vec::new(),
        });
    }

    match before.last().map(|token| &token.kind) {
        Some(TokenKind::Colon) => {
            let key = key_before(&before)?;
            Some(value_items(&key, tokens))
        }
        Some(TokenKind::Comma) => Some(key_items(&written)),
        _ => Some(Vec::new()),
    }
}

/// Position of the `(` of the `@@trigger` whose arguments hold `offset`.
fn attribute_open(tokens: &[Token], offset: usize) -> Option<usize> {
    let mut depth = 0usize;
    let last = tokens.iter().rposition(|token| token.span.end <= offset)?;
    for index in (0..=last).rev() {
        match tokens[index].kind {
            TokenKind::RParen => depth += 1,
            TokenKind::LParen if depth > 0 => depth -= 1,
            TokenKind::LParen => {
                let mut name = index.checked_sub(1)?;
                while tokens[name].kind == TokenKind::Newline {
                    name = name.checked_sub(1)?;
                }
                let is_trigger =
                    matches!(&tokens[name].kind, TokenKind::Ident(ident) if ident == "trigger");
                let at = name.checked_sub(1)?;
                return (is_trigger && tokens[at].kind == TokenKind::AtAt).then_some(index);
            }
            TokenKind::LBrace | TokenKind::RBrace | TokenKind::AtAt => return None,
            _ => {}
        }
    }
    None
}

/// The keys written in the arguments, up to the closing parenthesis.
fn written_keys(arguments: &[Token]) -> Vec<String> {
    let mut keys = Vec::new();
    let mut depth = 0usize;
    for (index, token) in arguments.iter().enumerate() {
        match &token.kind {
            TokenKind::LParen | TokenKind::LBracket => depth += 1,
            TokenKind::RBracket => depth = depth.saturating_sub(1),
            TokenKind::RParen if depth == 0 => break,
            TokenKind::RParen => depth -= 1,
            TokenKind::Colon if depth == 0 => {
                if let Some(key) = index
                    .checked_sub(1)
                    .and_then(|previous| word(&arguments[previous].kind))
                {
                    keys.push(key);
                }
            }
            _ => {}
        }
    }
    keys
}

fn unclosed_bracket(tokens: &[&Token]) -> Option<usize> {
    let mut depth = 0usize;
    for (index, token) in tokens.iter().enumerate().rev() {
        match token.kind {
            TokenKind::RBracket => depth += 1,
            TokenKind::LBracket if depth > 0 => depth -= 1,
            TokenKind::LBracket => return Some(index),
            _ => {}
        }
    }
    None
}

/// The key of `key:` ending `tokens`.
fn key_before(tokens: &[&Token]) -> Option<String> {
    match tokens {
        [.., key, colon] if colon.kind == TokenKind::Colon => word(&key.kind),
        _ => None,
    }
}

fn word(kind: &TokenKind) -> Option<String> {
    crate::analysis::references::token_name(kind).map(|name| name.into_owned())
}

fn is_word(kind: &TokenKind) -> bool {
    matches!(kind, TokenKind::Ident(_)) || kind.is_keyword()
}

fn event_items(listed: &[String]) -> Vec<CompletionItem> {
    TriggerEvent::ALL
        .into_iter()
        .filter(|event| !listed.iter().any(|name| name == event.as_str()))
        .map(|event| {
            CompletionItem::new(
                event.as_str(),
                CompletionKind::Keyword,
                Some(match event {
                    TriggerEvent::Truncate => "TRUNCATE (needs each: Statement)".to_string(),
                    other => other.sql_keyword().to_string(),
                }),
            )
        })
        .collect()
}

fn value_items(key: &str, tokens: &[Token]) -> Vec<CompletionItem> {
    match key {
        "each" => vec![
            CompletionItem::new(
                "Row",
                CompletionKind::Keyword,
                Some("Once per row (default)".to_string()),
            ),
            CompletionItem::new(
                "Statement",
                CompletionKind::Keyword,
                Some("Once per statement".to_string()),
            ),
        ],
        "enabled" => vec![
            CompletionItem::new(
                "false",
                CompletionKind::Keyword,
                Some("Keep the trigger turned off".to_string()),
            ),
            CompletionItem::new(
                "true",
                CompletionKind::Keyword,
                Some("The trigger fires (default)".to_string()),
            ),
        ],
        "execute" => {
            let mut items: Vec<CompletionItem> = trigger_functions(tokens)
                .into_iter()
                .map(|name| {
                    CompletionItem::new(
                        name,
                        CompletionKind::Keyword,
                        Some("Trigger function of the schema".to_string()),
                    )
                })
                .collect();
            items.push(CompletionItem::with_snippet(
                "\"schema.name\"",
                "\"${1:extensions.moddatetime}\"",
                CompletionKind::Keyword,
                Some("A function the schema does not declare".to_string()),
            ));
            items
        }
        "before" | "after" => vec![CompletionItem::with_snippet(
            "[]",
            "[${1|Insert,Update,Delete,Truncate|}]",
            CompletionKind::Keyword,
            Some("The events the trigger fires on".to_string()),
        )],
        _ => Vec::new(),
    }
}

fn key_items(written: &[String]) -> Vec<CompletionItem> {
    let has = |key: &str| written.iter().any(|written| written == key);
    let mut items = Vec::new();
    if !has("before") && !has("after") {
        items.push(CompletionItem::with_snippet(
            "before: []",
            "before: [${1|Insert,Update,Delete,Truncate|}]",
            CompletionKind::FieldName,
            Some("Fire before the events".to_string()),
        ));
        items.push(CompletionItem::with_snippet(
            "after: []",
            "after: [${1|Insert,Update,Delete,Truncate|}]",
            CompletionKind::FieldName,
            Some("Fire after the events".to_string()),
        ));
    }
    let optional = [
        (
            "of",
            "of: []",
            "of: [$1]",
            "Fields whose update fires the trigger",
        ),
        (
            "each",
            "each: Statement",
            "each: ${1|Statement,Row|}",
            "Once per statement instead of once per row",
        ),
        (
            "when",
            "when: \"\"",
            "when: \"$1\"",
            "SQL condition on OLD and NEW",
        ),
        (
            "execute",
            "execute: ",
            "execute: $1",
            "The trigger function it runs",
        ),
        (
            "args",
            "args: []",
            "args: [\"$1\"]",
            "Strings the function receives in TG_ARGV",
        ),
        (
            "enabled",
            "enabled: false",
            "enabled: false",
            "Keep the trigger turned off",
        ),
    ];
    for (key, label, snippet, detail) in optional {
        if !has(key) {
            items.push(CompletionItem::with_snippet(
                label,
                snippet,
                CompletionKind::FieldName,
                Some(detail.to_string()),
            ));
        }
    }
    items
}

/// The scalar fields of the model whose block holds the token at `at`.
fn model_fields(tokens: &[Token], at: usize) -> Vec<String> {
    let models = declared_names(tokens, TokenKind::Model);
    let mut depth = 0usize;
    let mut open = None;
    for index in (0..at).rev() {
        match tokens[index].kind {
            TokenKind::RBrace => depth += 1,
            TokenKind::LBrace if depth > 0 => depth -= 1,
            TokenKind::LBrace => {
                open = Some(index);
                break;
            }
            _ => {}
        }
    }
    let Some(open) = open else {
        return Vec::new();
    };
    let mut fields = Vec::new();
    let mut line_start = true;
    let mut index = open + 1;
    while index < tokens.len() {
        let token = &tokens[index];
        match &token.kind {
            TokenKind::RBrace => break,
            TokenKind::Newline => line_start = true,
            kind if line_start => {
                line_start = false;
                if let (Some(name), Some(TokenKind::Ident(ty))) =
                    (word(kind), tokens.get(index + 1).map(|next| &next.kind))
                    && !matches!(kind, TokenKind::AtAt | TokenKind::At)
                    && !models.contains(ty)
                {
                    fields.push(name);
                }
            }
            _ => {}
        }
        index += 1;
    }
    fields
}

/// The names declared after `keyword`, e.g. every model name.
fn declared_names(tokens: &[Token], keyword: TokenKind) -> Vec<String> {
    tokens
        .windows(2)
        .filter(|pair| pair[0].kind == keyword)
        .filter_map(|pair| match &pair[1].kind {
            TokenKind::Ident(name) => Some(name.clone()),
            _ => None,
        })
        .collect()
}

/// The functions written `function name() Trigger`.
fn trigger_functions(tokens: &[Token]) -> Vec<String> {
    let mut names: Vec<String> = tokens
        .windows(5)
        .filter_map(|window| match window {
            [
                Token {
                    kind: TokenKind::Ident(keyword),
                    ..
                },
                Token {
                    kind: TokenKind::Ident(name),
                    ..
                },
                Token {
                    kind: TokenKind::LParen,
                    ..
                },
                Token {
                    kind: TokenKind::RParen,
                    ..
                },
                Token {
                    kind: TokenKind::Ident(returns),
                    ..
                },
            ] if keyword == "function" && returns == "Trigger" => Some(name.clone()),
            _ => None,
        })
        .collect();
    names.sort();
    names.dedup();
    names
}
