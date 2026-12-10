//! Conversion helpers between nautilus-schema byte offsets and LSP UTF-16
//! line/character positions.

use nautilus_schema::{
    LineIndex, Span, Token, TokenKind,
    analysis::{
        CompletionItem, CompletionKind, DocumentSymbol, DocumentSymbolKind, FoldingKind,
        FoldingRange, HoverInfo, SemanticKind, SemanticToken,
    },
    diagnostic::{Diagnostic, Severity},
};
use tower_lsp_server::ls_types::{
    self, CompletionItemKind, CompletionTextEdit, DiagnosticRelatedInformation, DiagnosticSeverity,
    FoldingRangeKind, InsertTextFormat, Location, Position, Range,
    SemanticToken as LspSemanticToken, SymbolKind, TextEdit, Uri,
};

/// Convert a byte `offset` in `source` to an LSP [`Position`].
///
/// The returned position is 0-indexed (line, character).
#[cfg(test)]
pub fn offset_to_position(source: &str, offset: usize) -> Position {
    let line_index = LineIndex::new(source);
    offset_to_position_with_index(source, &line_index, offset)
}

/// Convert a byte `offset` in `source` to an LSP [`Position`] using a cached
/// line index.
pub fn offset_to_position_with_index(
    source: &str,
    line_index: &LineIndex,
    offset: usize,
) -> Position {
    let safe = source.floor_char_boundary(offset.min(source.len()));
    let line_number = line_index.line_number_at_offset(safe);
    let line_start = line_index.line_start_offset(line_number).unwrap_or(0);
    let prefix = source[line_start..safe].trim_end_matches(['\r', '\n']);
    let prefix = if line_start == 0 {
        prefix.trim_start_matches('\u{feff}')
    } else {
        prefix
    };
    let character = prefix.encode_utf16().count() as u32;
    Position {
        line: (line_number.saturating_sub(1)) as u32,
        character,
    }
}

/// Convert an LSP [`Position`] to a byte offset in `source`.
///
/// Clamps to `source.len()` if the position is past the end.
#[cfg(test)]
pub fn position_to_offset(source: &str, pos: Position) -> usize {
    let line_index = LineIndex::new(source);
    position_to_offset_with_index(source, &line_index, pos)
}

/// Convert an LSP [`Position`] to a byte offset in `source` using a cached
/// line index.
pub fn position_to_offset_with_index(source: &str, line_index: &LineIndex, pos: Position) -> usize {
    let Some(line_start) = line_index.line_start_offset(pos.line as usize + 1) else {
        return source.len();
    };
    let line = &source[line_start..];
    let visible = if line_start == 0 {
        line.trim_start_matches('\u{feff}')
    } else {
        line
    };
    let visible_start = line_start + line.len() - visible.len();

    let mut utf16_col = 0u32;
    for (rel_idx, ch) in visible.char_indices() {
        let abs_idx = visible_start + rel_idx;

        if matches!(ch, '\r' | '\n') {
            return abs_idx;
        }

        let next_utf16_col = utf16_col + ch.len_utf16() as u32;
        if pos.character <= utf16_col || pos.character < next_utf16_col {
            return abs_idx;
        }
        if pos.character == next_utf16_col {
            return abs_idx + ch.len_utf8();
        }

        utf16_col = next_utf16_col;
    }

    source.len()
}

pub fn span_to_range_with_index(source: &str, line_index: &LineIndex, span: &Span) -> Range {
    Range {
        start: offset_to_position_with_index(source, line_index, span.start),
        end: offset_to_position_with_index(source, line_index, span.end),
    }
}

pub fn nautilus_diagnostic_to_lsp_with_index(
    source: &str,
    line_index: &LineIndex,
    d: &Diagnostic,
    locate: impl FnOnce(Span) -> Option<(Uri, Range)>,
) -> ls_types::Diagnostic {
    let severity = match d.severity {
        Severity::Error => DiagnosticSeverity::ERROR,
        Severity::Warning => DiagnosticSeverity::WARNING,
    };
    ls_types::Diagnostic {
        range: span_to_range_with_index(source, line_index, &d.span),
        severity: Some(severity),
        message: d.message.clone(),
        source: Some("nautilus-schema".to_string()),
        related_information: d.first_definition.and_then(locate).map(|(uri, range)| {
            vec![DiagnosticRelatedInformation {
                location: Location { uri, range },
                message: "First defined here".to_string(),
            }]
        }),
        ..Default::default()
    }
}

#[cfg(test)]
pub fn nautilus_completion_to_lsp(
    source: &str,
    tokens: &[Token],
    offset: usize,
    item: &CompletionItem,
) -> ls_types::CompletionItem {
    let line_index = LineIndex::new(source);
    nautilus_completion_to_lsp_with_index(source, &line_index, tokens, offset, item)
}

pub fn nautilus_completion_to_lsp_with_index(
    source: &str,
    line_index: &LineIndex,
    tokens: &[Token],
    offset: usize,
    item: &CompletionItem,
) -> ls_types::CompletionItem {
    let kind = match item.kind {
        CompletionKind::Keyword => CompletionItemKind::KEYWORD,
        CompletionKind::Type => CompletionItemKind::CLASS,
        CompletionKind::FieldAttribute => CompletionItemKind::PROPERTY,
        CompletionKind::ModelAttribute => CompletionItemKind::PROPERTY,
        CompletionKind::ModelName => CompletionItemKind::STRUCT,
        CompletionKind::EnumName => CompletionItemKind::ENUM,
        CompletionKind::FieldName => CompletionItemKind::FIELD,
        CompletionKind::FunctionAttribute => CompletionItemKind::PROPERTY,
        CompletionKind::Value => CompletionItemKind::ENUM_MEMBER,
    };
    let (new_text, range) = completion_text_edit(source, line_index, tokens, offset, item);
    ls_types::CompletionItem {
        label: item.label.clone(),
        kind: Some(kind),
        detail: item.detail.clone(),
        filter_text: Some(item.label.clone()),
        text_edit: Some(CompletionTextEdit::Edit(TextEdit { range, new_text })),
        insert_text_format: if item.is_snippet {
            Some(InsertTextFormat::SNIPPET)
        } else {
            None
        },
        ..Default::default()
    }
}

fn completion_text_edit(
    source: &str,
    line_index: &LineIndex,
    tokens: &[Token],
    offset: usize,
    item: &CompletionItem,
) -> (String, Range) {
    if is_quoted_string_completion(item)
        && let Some(span) = enclosing_string_span(tokens, offset)
    {
        let content_start = span.start + 1;
        let content_end = span.end.saturating_sub(1);
        let new_text = item
            .insert_text
            .as_deref()
            .and_then(|text| {
                text.strip_prefix('"')
                    .and_then(|text| text.strip_suffix('"'))
            })
            .unwrap_or(item.label.as_str())
            .to_string();
        return (
            new_text,
            Range {
                start: offset_to_position_with_index(source, line_index, content_start),
                end: offset_to_position_with_index(source, line_index, content_end),
            },
        );
    }

    let new_text = item
        .insert_text
        .clone()
        .unwrap_or_else(|| item.label.clone());
    let (start, end) = completion_word_bounds(source, offset);
    (
        new_text,
        Range {
            start: offset_to_position_with_index(source, line_index, start),
            end: offset_to_position_with_index(source, line_index, end),
        },
    )
}

fn is_quoted_string_completion(item: &CompletionItem) -> bool {
    item.insert_text
        .as_deref()
        .is_some_and(|text| text.starts_with('"') && text.ends_with('"'))
}

fn enclosing_string_span(tokens: &[Token], offset: usize) -> Option<Span> {
    tokens.iter().find_map(|token| match &token.kind {
        TokenKind::String(_) if token.span.start < offset && offset < token.span.end => {
            Some(token.span)
        }
        _ => None,
    })
}

fn completion_word_bounds(source: &str, offset: usize) -> (usize, usize) {
    let safe = offset.min(source.len());
    let mut start = safe;
    while start > 0 {
        let ch = source[..start]
            .chars()
            .next_back()
            .expect("slice ending at a valid offset is never empty");
        if !is_completion_word_char(ch) {
            break;
        }
        start -= ch.len_utf8();
    }

    let mut end = safe;
    while end < source.len() {
        let ch = source[end..]
            .chars()
            .next()
            .expect("slice starting at a valid offset is never empty");
        if !is_completion_word_char(ch) {
            break;
        }
        end += ch.len_utf8();
    }

    (start, end)
}

fn is_completion_word_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

pub fn hover_info_to_lsp_with_index(
    source: &str,
    line_index: &LineIndex,
    h: &HoverInfo,
) -> ls_types::Hover {
    let range = h
        .span
        .as_ref()
        .map(|s| span_to_range_with_index(source, line_index, s));
    ls_types::Hover {
        contents: ls_types::HoverContents::Markup(ls_types::MarkupContent {
            kind: ls_types::MarkupKind::Markdown,
            value: h.content.clone(),
        }),
        range,
    }
}

/// The LSP kind of an outline entry.
pub fn symbol_kind(kind: DocumentSymbolKind) -> SymbolKind {
    match kind {
        DocumentSymbolKind::Datasource => SymbolKind::NAMESPACE,
        DocumentSymbolKind::Generator => SymbolKind::PACKAGE,
        DocumentSymbolKind::ConfigField => SymbolKind::PROPERTY,
        DocumentSymbolKind::Model => SymbolKind::STRUCT,
        DocumentSymbolKind::View => SymbolKind::INTERFACE,
        DocumentSymbolKind::CompositeType => SymbolKind::OBJECT,
        DocumentSymbolKind::Enum => SymbolKind::ENUM,
        DocumentSymbolKind::Field => SymbolKind::FIELD,
        DocumentSymbolKind::EnumVariant => SymbolKind::ENUM_MEMBER,
        DocumentSymbolKind::Function | DocumentSymbolKind::Procedure => SymbolKind::FUNCTION,
        DocumentSymbolKind::Argument => SymbolKind::VARIABLE,
        DocumentSymbolKind::Job => SymbolKind::EVENT,
    }
}

/// An outline entry and its children as an LSP document symbol.
#[allow(deprecated)]
pub fn document_symbol_to_lsp(
    source: &str,
    line_index: &LineIndex,
    symbol: &DocumentSymbol,
) -> ls_types::DocumentSymbol {
    ls_types::DocumentSymbol {
        name: symbol.name.clone(),
        detail: symbol.detail.clone(),
        kind: symbol_kind(symbol.kind),
        tags: None,
        deprecated: None,
        range: span_to_range_with_index(source, line_index, &symbol.span),
        selection_range: span_to_range_with_index(source, line_index, &symbol.name_span),
        children: (!symbol.children.is_empty()).then(|| {
            symbol
                .children
                .iter()
                .map(|child| document_symbol_to_lsp(source, line_index, child))
                .collect()
        }),
    }
}

pub fn folding_range_to_lsp(range: &FoldingRange) -> ls_types::FoldingRange {
    ls_types::FoldingRange {
        start_line: range.start_line as u32,
        end_line: range.end_line as u32,
        kind: match range.kind {
            FoldingKind::Block => None,
            FoldingKind::Comment => Some(FoldingRangeKind::Comment),
            FoldingKind::Imports => Some(FoldingRangeKind::Imports),
            FoldingKind::Region => Some(FoldingRangeKind::Region),
        },
        ..Default::default()
    }
}

/// Encode a sorted list of [`SemanticToken`]s into the LSP delta format.
///
/// Token types legend (must match `SemanticTokensLegend` in `initialize`):
/// - `0` -> `nautilusModel`        (model reference)
/// - `1` -> `nautilusEnum`         (enum reference)
/// - `2` -> `nautilusCompositeType` (composite type reference)
pub fn semantic_tokens_to_lsp_with_index(
    source: &str,
    line_index: &LineIndex,
    tokens: &[SemanticToken],
) -> Vec<LspSemanticToken> {
    let mut result = Vec::with_capacity(tokens.len());
    let mut prev_line = 0u32;
    let mut prev_start = 0u32;

    for token in tokens {
        let pos = offset_to_position_with_index(source, line_index, token.span.start);
        let length = token.span.slice(source).encode_utf16().count() as u32;

        let delta_line = pos.line - prev_line;
        let delta_start = if delta_line == 0 {
            pos.character - prev_start
        } else {
            pos.character
        };

        let token_type = match token.kind {
            SemanticKind::ModelRef => 0,
            SemanticKind::EnumRef => 1,
            SemanticKind::CompositeTypeRef => 2,
        };

        result.push(LspSemanticToken {
            delta_line,
            delta_start,
            length,
            token_type,
            token_modifiers_bitset: 0,
        });

        prev_line = pos.line;
        prev_start = pos.character;
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use nautilus_schema::analyze;

    #[test]
    fn positions_and_semantic_tokens_use_editor_coordinates() {
        let source = "\u{feff}Café\r日本語\r\nLast";
        assert_eq!(offset_to_position(source, 3), Position::new(0, 0));
        assert_eq!(offset_to_position(source, 9), Position::new(1, 0));
        assert_eq!(position_to_offset(source, Position::new(0, 0)), 3);
        assert_eq!(position_to_offset(source, Position::new(1, 3)), 18);

        let tokens = [
            SemanticToken {
                kind: SemanticKind::ModelRef,
                span: Span::new(3, 8),
            },
            SemanticToken {
                kind: SemanticKind::EnumRef,
                span: Span::new(9, 18),
            },
        ];
        let encoded = semantic_tokens_to_lsp_with_index(source, &LineIndex::new(source), &tokens);
        assert_eq!((encoded[0].delta_start, encoded[0].length), (0, 4));
        assert_eq!((encoded[1].delta_line, encoded[1].length), (1, 3));
    }

    #[test]
    fn round_trip_offset_position() {
        let source = "model User {\n  id Int\n  name String\n}";
        let pos = offset_to_position(source, 13);
        assert_eq!(
            pos,
            Position {
                line: 1,
                character: 0
            }
        );
        let back = position_to_offset(source, pos);
        assert_eq!(back, 13);
    }

    #[test]
    fn offset_to_position_at_col() {
        let source = "model User {\n  id Int\n}";
        let pos = offset_to_position(source, 5);
        assert_eq!(
            pos,
            Position {
                line: 0,
                character: 5
            }
        );
    }

    #[test]
    fn utf16_positions_handle_astral_chars() {
        let source = "model User {\n  note String @default(\"hi 😀\")\n}\n";
        let emoji_offset = source.find("😀").unwrap();
        let pos = offset_to_position(source, emoji_offset);
        assert_eq!(
            pos,
            Position {
                line: 1,
                character: 27
            }
        );
        assert_eq!(position_to_offset(source, pos), emoji_offset);
    }

    #[test]
    fn position_to_offset_clamps_past_end_line() {
        let source = "model User {\n  id Int\n}\n";
        assert_eq!(
            position_to_offset(
                source,
                Position {
                    line: 99,
                    character: 0
                }
            ),
            source.len()
        );
    }

    #[test]
    fn position_to_offset_clamps_past_end_column_to_line_end() {
        let source = "name 😀\nnext";
        let line_end = source.find('\n').unwrap();
        assert_eq!(
            position_to_offset(
                source,
                Position {
                    line: 0,
                    character: 99
                }
            ),
            line_end
        );
    }

    #[test]
    fn string_completion_replaces_the_entire_quoted_value() {
        let source = "datasource db {\n  provider = \"sq\"\n}\n";
        let quoted = source.find("\"sq\"").unwrap();
        let offset = quoted + 3;
        let analysis = analyze(source);
        let item = CompletionItem {
            label: "sqlite".to_string(),
            insert_text: Some("\"sqlite\"".to_string()),
            is_snippet: false,
            kind: CompletionKind::Keyword,
            detail: Some("SQLite database".to_string()),
        };

        let lsp_item = nautilus_completion_to_lsp(source, &analysis.tokens, offset, &item);
        let Some(CompletionTextEdit::Edit(edit)) = lsp_item.text_edit else {
            panic!("expected completion text edit");
        };

        assert_eq!(
            edit.range,
            Range {
                start: offset_to_position(source, quoted + 1),
                end: offset_to_position(source, quoted + "\"sq".len()),
            }
        );
        assert_eq!(edit.new_text, "sqlite");
        assert_eq!(lsp_item.filter_text.as_deref(), Some("sqlite"));
    }

    #[test]
    fn identifier_completion_replaces_the_current_word() {
        let source = "model User {\n  name Str\n}\n";
        let word = source.find("Str").unwrap();
        let offset = word + "Str".len();
        let analysis = analyze(source);
        let item = CompletionItem {
            label: "String".to_string(),
            insert_text: None,
            is_snippet: false,
            kind: CompletionKind::Type,
            detail: Some("UTF-8 text".to_string()),
        };

        let lsp_item = nautilus_completion_to_lsp(source, &analysis.tokens, offset, &item);
        let Some(CompletionTextEdit::Edit(edit)) = lsp_item.text_edit else {
            panic!("expected completion text edit");
        };

        assert_eq!(
            edit.range,
            Range {
                start: offset_to_position(source, word),
                end: offset_to_position(source, word + "Str".len()),
            }
        );
        assert_eq!(edit.new_text, "String");
    }

    #[test]
    fn cached_line_index_matches_plain_lsp_conversion() {
        let source = "model User {\n  note String @default(\"hi 😀\")\n}\n";
        let line_index = LineIndex::new(source);
        let offset = source.find("😀").unwrap();
        let pos = offset_to_position(source, offset);

        assert_eq!(
            pos,
            offset_to_position_with_index(source, &line_index, offset)
        );
        assert_eq!(
            offset,
            position_to_offset_with_index(source, &line_index, pos)
        );
    }
}
