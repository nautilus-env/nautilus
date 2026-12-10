//! `job` blocks, with the `#[...]` attributes above them.

use crate::ast::*;
use crate::error::{Result, SchemaError};
use crate::token::TokenKind;

use super::Parser;

/// Whether `kind` is the identifier that opens a job block.
pub(super) fn is_job_keyword(kind: &TokenKind) -> bool {
    matches!(kind, TokenKind::Ident(name) if name == "job")
}

impl<'a> Parser<'a> {
    /// The token after the `#[...]` attributes that start at the cursor: the
    /// keyword of the block they belong to.
    pub(super) fn keyword_after_attributes(&self) -> Option<TokenKind> {
        let mut offset = 0;
        loop {
            match self.peek_kind_at(offset) {
                Some(TokenKind::Hash)
                    if self.peek_kind_at(offset + 1) == Some(TokenKind::LBracket) =>
                {
                    offset += 1;
                    let mut depth = 0usize;
                    loop {
                        match self.peek_kind_at(offset) {
                            Some(TokenKind::LBracket) => depth += 1,
                            Some(TokenKind::RBracket) => {
                                depth -= 1;
                                if depth == 0 {
                                    offset += 1;
                                    break;
                                }
                            }
                            None | Some(TokenKind::Eof) => return None,
                            _ => {}
                        }
                        offset += 1;
                    }
                }
                Some(TokenKind::Newline) => offset += 1,
                other => return other,
            }
        }
    }

    /// Parses the `#[...]` attributes and the `job` block they belong to.
    pub(super) fn parse_job(&mut self) -> Result<JobDecl> {
        let start = self.current_span();
        let mut attributes = Vec::new();
        while self.check(TokenKind::Hash) {
            attributes.push(self.parse_job_attribute()?);
            self.skip_newlines();
        }

        let keyword_span = self.current_span();
        if !self.peek_kind().as_ref().is_some_and(is_job_keyword) {
            return Err(SchemaError::Parse(
                "Expected `job`".to_string(),
                keyword_span,
            ));
        }
        self.advance();

        let name_span = self.current_span();
        let name = match self.peek_kind() {
            Some(TokenKind::String(name)) => {
                self.advance();
                RoleName {
                    name,
                    quoted: true,
                    span: name_span,
                }
            }
            Some(TokenKind::Ident(_)) => {
                let ident = self.parse_ident()?;
                RoleName {
                    name: ident.value,
                    quoted: false,
                    span: ident.span,
                }
            }
            _ => {
                return Err(SchemaError::Parse(
                    "Expected the job name after `job`: an identifier, or a string for a name \
                     that is not one (`job \"delete-old-logs\"`)"
                        .to_string(),
                    name_span,
                ));
            }
        };
        self.skip_newlines();

        self.expect(TokenKind::LBrace)?;
        self.skip_newlines();
        let command_span = self.current_span();
        let command = match self.peek_kind() {
            Some(TokenKind::String(command)) => {
                self.advance();
                command
            }
            _ => {
                return Err(SchemaError::Parse(
                    "The body of a job is the SQL command it runs, a string: write it between \
                     \"\"\" lines, or as \"CALL refresh_stats()\""
                        .to_string(),
                    command_span,
                ));
            }
        };
        self.skip_newlines();
        let end = match self.expect(TokenKind::RBrace) {
            Ok(token) => token.span,
            Err(_) => {
                return Err(SchemaError::Parse(
                    "A job holds one string, its command: expected `}` after it".to_string(),
                    self.current_span(),
                ));
            }
        };

        Ok(JobDecl {
            attributes,
            name,
            command,
            command_span,
            header_span: keyword_span.merge(end),
            span: start.merge(end),
        })
    }

    /// Parses one `#[name(...)]` attribute of a job.
    fn parse_job_attribute(&mut self) -> Result<JobAttribute> {
        let start = self.expect(TokenKind::Hash)?.span;
        self.expect(TokenKind::LBracket)?;
        let name = self.parse_ident()?;
        let shape = match name.value.as_str() {
            "schedule" => "#[schedule(\"0 3 * * *\")]",
            "active" => "#[active(false)]",
            _ => {
                return Err(SchemaError::Parse(
                    format!(
                        "Unknown job attribute '{}'. Valid attributes: {}",
                        name.value,
                        JobAttribute::NAMES.join(", ")
                    ),
                    name.span,
                ));
            }
        };
        if !self.check(TokenKind::LParen) {
            return Err(SchemaError::Parse(
                format!("#[{}] needs a value: {shape}", name.value),
                name.span,
            ));
        }
        self.advance();
        self.skip_newlines();
        let value_span = self.current_span();
        let attribute = match (name.value.as_str(), self.peek_kind()) {
            ("schedule", Some(TokenKind::String(value))) => {
                self.advance();
                JobAttribute::Schedule {
                    value,
                    value_span,
                    span: start,
                }
            }
            ("active", Some(TokenKind::True | TokenKind::False)) => {
                let value = self.check(TokenKind::True);
                self.advance();
                JobAttribute::Active { value, span: start }
            }
            _ => {
                return Err(SchemaError::Parse(
                    format!("#[{}] takes {shape}", name.value),
                    value_span,
                ));
            }
        };
        self.skip_newlines();
        self.expect(TokenKind::RParen)?;
        let end = self.expect(TokenKind::RBracket)?.span;
        let span = start.merge(end);
        Ok(match attribute {
            JobAttribute::Schedule {
                value, value_span, ..
            } => JobAttribute::Schedule {
                value,
                value_span,
                span,
            },
            JobAttribute::Active { value, .. } => JobAttribute::Active { value, span },
        })
    }
}
