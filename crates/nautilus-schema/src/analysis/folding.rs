//! The parts of a schema file an editor can fold.
//!
//! Ranges come from the token stream rather than the AST, so blocks still fold
//! while the file does not parse.

use crate::span::LineIndex;
use crate::token::{Token, TokenKind};

/// What a [`FoldingRange`] hides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FoldingKind {
    /// The inside of a `{ }`, `[ ]` or `( )` spanning several lines.
    Block,
    /// Consecutive `//` comment lines, or a `/* */` comment spanning several.
    Comment,
    /// Consecutive `import` statements.
    Imports,
    /// The lines between `// #region` and `// #endregion`.
    Region,
}

/// A foldable range of zero-based lines, both ends included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FoldingRange {
    /// The line that stays visible.
    pub start_line: usize,
    /// The last line hidden.
    pub end_line: usize,
    /// What the range hides.
    pub kind: FoldingKind,
}

/// The folding ranges of `source`, sorted by start line.
///
/// A block's closing bracket stays visible when it starts its own line.
pub fn folding_ranges(source: &str, tokens: &[Token]) -> Vec<FoldingRange> {
    let lines = LineIndex::new(source);
    let line_of = |offset: usize| lines.line_number_at_offset(offset) - 1;
    let mut ranges = Vec::new();
    brackets(source, tokens, &line_of, &mut ranges);
    comments(source, tokens, &line_of, &mut ranges);
    imports(tokens, &line_of, &mut ranges);
    ranges.sort_by_key(|range| (range.start_line, range.end_line));
    ranges
}

fn push(ranges: &mut Vec<FoldingRange>, start_line: usize, end_line: usize, kind: FoldingKind) {
    if end_line > start_line {
        ranges.push(FoldingRange {
            start_line,
            end_line,
            kind,
        });
    }
}

fn brackets(
    source: &str,
    tokens: &[Token],
    line_of: &dyn Fn(usize) -> usize,
    ranges: &mut Vec<FoldingRange>,
) {
    let mut open: Vec<(TokenKind, usize)> = Vec::new();
    for token in tokens {
        let closer = match token.kind {
            TokenKind::LBrace => Some(TokenKind::RBrace),
            TokenKind::LBracket => Some(TokenKind::RBracket),
            TokenKind::LParen => Some(TokenKind::RParen),
            _ => None,
        };
        if let Some(closer) = closer {
            open.push((closer, token.span.start));
            continue;
        }
        let Some(index) = open.iter().rposition(|(closer, _)| *closer == token.kind) else {
            continue;
        };
        let start = open[index].1;
        open.truncate(index);

        let close = token.span.start;
        let close_line = line_of(close);
        let line_start = source[..close].rfind('\n').map_or(0, |i| i + 1);
        let end_line = if source[line_start..close].trim().is_empty() {
            close_line.saturating_sub(1)
        } else {
            close_line
        };
        push(ranges, line_of(start), end_line, FoldingKind::Block);
    }
}

/// Comments live between tokens, so only the gaps between them are scanned.
fn comments(
    source: &str,
    tokens: &[Token],
    line_of: &dyn Fn(usize) -> usize,
    ranges: &mut Vec<FoldingRange>,
) {
    let mut scan = CommentScan {
        line_of,
        ranges,
        run: None,
        regions: Vec::new(),
    };
    let mut gap_start = 0;
    let mut starts_line = true;
    for token in tokens {
        scan.gap(source, gap_start, token.span.start, starts_line);
        gap_start = token.span.end;
        starts_line = token.kind == TokenKind::Newline;
    }
    scan.end_run();
}

struct CommentScan<'a> {
    line_of: &'a dyn Fn(usize) -> usize,
    ranges: &'a mut Vec<FoldingRange>,
    /// First and last line of the `//` comments on consecutive lines so far.
    run: Option<(usize, usize)>,
    /// Lines of the `#region` markers still open.
    regions: Vec<usize>,
}

impl CommentScan<'_> {
    fn gap(&mut self, source: &str, start: usize, end: usize, mut starts_line: bool) {
        let text = &source[start..end];
        let mut i = 0;
        while let Some(ch) = text[i..].chars().next() {
            let rest = &text[i..];
            if let Some(body) = rest.strip_prefix("//") {
                let length = body.find('\n').unwrap_or(body.len());
                let line = (self.line_of)(start + i);
                if starts_line {
                    self.line_comment(line, &body[..length]);
                } else {
                    self.end_run();
                }
                i += 2 + length;
                starts_line = false;
            } else if let Some(body) = rest.strip_prefix("/*") {
                let length = body.find("*/").map_or(body.len(), |n| n + 2);
                self.end_run();
                let first = (self.line_of)(start + i);
                i += 2 + length;
                let last = (self.line_of)(start + i - 1);
                push(self.ranges, first, last, FoldingKind::Comment);
                starts_line = false;
            } else {
                starts_line &= ch.is_whitespace();
                i += ch.len_utf8();
            }
        }
    }

    fn line_comment(&mut self, line: usize, body: &str) {
        let body = body.trim_start();
        if let Some(after) = body.strip_prefix("#region")
            && !after.starts_with(|c: char| c.is_alphanumeric() || c == '_')
        {
            self.end_run();
            self.regions.push(line);
        } else if let Some(after) = body.strip_prefix("#endregion")
            && !after.starts_with(|c: char| c.is_alphanumeric() || c == '_')
        {
            self.end_run();
            if let Some(start) = self.regions.pop() {
                push(self.ranges, start, line, FoldingKind::Region);
            }
        } else {
            self.run = match self.run {
                Some((first, last)) if last + 1 == line => Some((first, line)),
                _ => {
                    self.end_run();
                    Some((line, line))
                }
            };
        }
    }

    fn end_run(&mut self) {
        if let Some((first, last)) = self.run.take() {
            push(self.ranges, first, last, FoldingKind::Comment);
        }
    }
}

fn imports(tokens: &[Token], line_of: &dyn Fn(usize) -> usize, ranges: &mut Vec<FoldingRange>) {
    let mut depth = 0usize;
    let mut group: Option<(usize, usize)> = None;
    let mut after_import = false;
    for token in tokens {
        let line = line_of(token.span.start);
        match &token.kind {
            TokenKind::Newline | TokenKind::Eof => continue,
            TokenKind::Import if depth == 0 => {
                group = Some(group.map_or((line, line), |(first, _)| (first, line)));
                after_import = true;
                continue;
            }
            TokenKind::String(_) if depth == 0 && after_import => {
                group = group.map(|(first, _)| (first, line));
                after_import = false;
                continue;
            }
            _ => {}
        }
        after_import = false;
        if depth == 0
            && let Some((first, last)) = group.take()
        {
            push(ranges, first, last, FoldingKind::Imports);
        }
        match token.kind {
            TokenKind::LBrace | TokenKind::LBracket | TokenKind::LParen => depth += 1,
            TokenKind::RBrace | TokenKind::RBracket | TokenKind::RParen => {
                depth = depth.saturating_sub(1)
            }
            _ => {}
        }
    }
    if let Some((first, last)) = group {
        push(ranges, first, last, FoldingKind::Imports);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::analyze;

    fn folds(source: &str) -> Vec<(usize, usize, FoldingKind)> {
        let tokens = analyze(source).tokens;
        folding_ranges(source, &tokens)
            .into_iter()
            .map(|r| (r.start_line, r.end_line, r.kind))
            .collect()
    }

    #[test]
    fn blocks_fold_and_keep_their_closing_brace() {
        let source = "model User {\n  id    Int @id\n  posts Post[]\n}\n\nenum Role { USER }\n";
        assert_eq!(folds(source), vec![(0, 2, FoldingKind::Block)]);
    }

    #[test]
    fn multi_line_arguments_fold_too() {
        let source = "datasource db {\n  provider   = \"postgresql\"\n  extensions = [\n    pg_trgm,\n    citext]\n}\n";
        assert_eq!(
            folds(source),
            vec![(0, 4, FoldingKind::Block), (2, 4, FoldingKind::Block)],
            "a bracket closed at the end of a content line folds that line too"
        );
    }

    #[test]
    fn comments_imports_and_regions_fold() {
        let source = "\
import \"./a.nautilus\"
// shared
import \"./b.nautilus\"

// #region users
// The people who sign in.
// Admins too.
model User {
  id Int @id // trailing
  // one line
}
// #endregion

/* a
   block */
";
        assert_eq!(
            folds(source),
            vec![
                (0, 2, FoldingKind::Imports),
                (4, 11, FoldingKind::Region),
                (5, 6, FoldingKind::Comment),
                (7, 9, FoldingKind::Block),
                (13, 14, FoldingKind::Comment),
            ]
        );
    }

    #[test]
    fn a_file_that_does_not_parse_still_folds() {
        let source = "model User {\n  id Int @id\n  name @@\n}\n";
        assert!(analyze(source).ast.is_none() || !analyze(source).diagnostics.is_empty());
        assert_eq!(folds(source), vec![(0, 2, FoldingKind::Block)]);
    }
}
