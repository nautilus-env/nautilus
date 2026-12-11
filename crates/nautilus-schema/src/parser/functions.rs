//! `function` and `procedure` blocks, with the `#[...]` attributes above them.

use crate::ast::*;
use crate::error::{Result, SchemaError};
use crate::span::Span;
use crate::token::TokenKind;

use super::Parser;

/// Whether `kind` is the identifier that opens a routine block.
pub(super) fn routine_keyword(kind: &TokenKind) -> Option<RoutineKind> {
    match kind {
        TokenKind::Ident(name) if name == "function" => Some(RoutineKind::Function),
        TokenKind::Ident(name) if name == "procedure" => Some(RoutineKind::Procedure),
        _ => None,
    }
}

impl<'a> Parser<'a> {
    /// Parses the `#[...]` attributes and the `function` or `procedure` block
    /// they belong to.
    pub(super) fn parse_routine(&mut self) -> Result<FunctionDecl> {
        let start = self.current_span();
        let mut attributes = Vec::new();
        while self.check(TokenKind::Hash) {
            attributes.push(self.parse_function_attribute()?);
            self.skip_newlines();
        }

        let keyword_span = self.current_span();
        let Some(kind) = self.peek_kind().as_ref().and_then(routine_keyword) else {
            return Err(SchemaError::Parse(
                "#[...] attributes belong to a function, procedure or job: expected `function`, \
                 `procedure` or `job` after them"
                    .to_string(),
                keyword_span,
            ));
        };
        self.advance();
        let name = self.parse_ident()?;

        self.expect(TokenKind::LParen)?;
        self.skip_newlines();
        let mut params = Vec::new();
        while !self.check(TokenKind::RParen) && !self.is_at_end() {
            params.push(self.parse_function_param()?);
            self.skip_newlines();
            if !self.check(TokenKind::Comma) {
                break;
            }
            self.advance();
            self.skip_newlines();
        }
        self.expect(TokenKind::RParen)?;

        let returns = if self.check(TokenKind::LBrace) || self.check(TokenKind::Newline) {
            None
        } else {
            let returns = self.parse_signature_type(true)?;
            if kind == RoutineKind::Procedure {
                return Err(SchemaError::Parse(
                    "A procedure returns nothing: remove the return type, or declare a \
                     function"
                        .to_string(),
                    returns.span(),
                ));
            }
            Some(returns)
        };
        self.skip_newlines();

        self.expect(TokenKind::LBrace)?;
        self.skip_newlines();
        let body_span = self.current_span();
        let body = match self.peek_kind() {
            Some(TokenKind::String(body)) => {
                self.advance();
                body
            }
            _ => {
                return Err(SchemaError::Parse(
                    format!(
                        "The body of a {} is a string: write it between \"\"\" lines",
                        kind.keyword()
                    ),
                    body_span,
                ));
            }
        };
        self.skip_newlines();
        let end = match self.expect(TokenKind::RBrace) {
            Ok(token) => token.span,
            Err(_) => {
                return Err(SchemaError::Parse(
                    format!(
                        "A {} holds one string, its body: expected `}}` after it",
                        kind.keyword()
                    ),
                    self.current_span(),
                ));
            }
        };

        Ok(FunctionDecl {
            kind,
            attributes,
            name,
            params,
            returns,
            body,
            body_span,
            header_span: keyword_span.merge(end),
            span: start.merge(end),
        })
    }

    /// Parses one argument: `name Type` or `name Type = default`.
    fn parse_function_param(&mut self) -> Result<FunctionParam> {
        let name = self.parse_ident()?;
        let ty = self.parse_signature_type(false)?;
        let default = if self.check(TokenKind::Equal) {
            self.advance();
            Some(self.parse_expr()?)
        } else {
            None
        };
        let end = default.as_ref().map_or(ty.span(), Expr::span);
        Ok(FunctionParam {
            span: name.span.merge(end),
            name,
            ty,
            default,
        })
    }

    /// Parses a type of a signature. `Trigger` and `Void` are read as such in
    /// the return position only.
    fn parse_signature_type(&mut self, is_return: bool) -> Result<SignatureType> {
        let start = self.current_span();
        if let Some(TokenKind::String(sql)) = self.peek_kind() {
            self.advance();
            return Ok(SignatureType::Sql { sql, span: start });
        }
        if is_return && let Some(TokenKind::Ident(name)) = self.peek_kind() {
            match name.as_str() {
                "Trigger" => {
                    self.advance();
                    return Ok(SignatureType::Trigger(start));
                }
                "Void" => {
                    self.advance();
                    return Ok(SignatureType::Void(start));
                }
                _ => {}
            }
        }
        let ty = self.parse_field_type()?;
        let mut span = start.merge(self.previous_span());
        let array = if self.check(TokenKind::LBracket) {
            self.advance();
            span = span.merge(self.expect(TokenKind::RBracket)?.span);
            true
        } else {
            false
        };
        if self.check(TokenKind::Question) || self.check(TokenKind::Bang) {
            return Err(SchemaError::Parse(
                "A signature type takes no `?` or `!`: PostgreSQL passes NULL to any argument \
                 and lets any function return it"
                    .to_string(),
                self.current_span(),
            ));
        }
        Ok(SignatureType::Field { ty, array, span })
    }

    /// Parses one `#[name(...)]` attribute.
    fn parse_function_attribute(&mut self) -> Result<FunctionAttribute> {
        let start = self.expect(TokenKind::Hash)?.span;
        self.expect(TokenKind::LBracket)?;
        let name = self.parse_ident()?;
        let has_args = self.check(TokenKind::LParen);

        let attribute = match name.value.as_str() {
            "strict" => {
                if has_args {
                    return Err(SchemaError::Parse(
                        "#[strict] takes no arguments".to_string(),
                        self.current_span(),
                    ));
                }
                FunctionAttribute::Strict { span: start }
            }
            "language" | "volatility" | "security" | "search_path" | "schema" | "execute"
            | "client_name" => {
                if !has_args {
                    return Err(SchemaError::Parse(
                        format!(
                            "#[{}] needs a value: {}",
                            name.value,
                            attribute_shape(&name)
                        ),
                        name.span,
                    ));
                }
                self.advance();
                self.skip_newlines();
                let attribute = match name.value.as_str() {
                    "language" => FunctionAttribute::Language {
                        name: self.parse_ident()?,
                        span: start,
                    },
                    "volatility" => {
                        let value = self.parse_ident()?;
                        FunctionAttribute::Volatility {
                            value: Volatility::from_schema_name(&value.value).ok_or_else(|| {
                                unknown_value(&value, "volatility", &Volatility::ALL)
                            })?,
                            span: start,
                        }
                    }
                    "security" => {
                        let value = self.parse_ident()?;
                        FunctionAttribute::Security {
                            value: Security::from_schema_name(&value.value)
                                .ok_or_else(|| unknown_value(&value, "security", &Security::ALL))?,
                            span: start,
                        }
                    }
                    "search_path" => FunctionAttribute::SearchPath {
                        schemas: self.parse_name_list(TokenKind::RParen)?,
                        span: start,
                    },
                    "schema" => FunctionAttribute::Schema {
                        name: self.parse_string()?,
                        span: start,
                    },
                    "client_name" => FunctionAttribute::ClientName {
                        name: self.parse_ident()?,
                        span: start,
                    },
                    _ => {
                        let key = self.parse_ident()?;
                        if key.value != "to" {
                            return Err(SchemaError::Parse(
                                format!(
                                    "Unknown argument '{}' of #[execute]: write #[execute(to: \
                                     [role, ...])]",
                                    key.value
                                ),
                                key.span,
                            ));
                        }
                        self.expect(TokenKind::Colon)?;
                        self.skip_newlines();
                        self.expect(TokenKind::LBracket)?;
                        FunctionAttribute::Execute {
                            roles: self.parse_name_list(TokenKind::RBracket)?,
                            span: start,
                        }
                    }
                };
                self.skip_newlines();
                self.expect(TokenKind::RParen)?;
                attribute
            }
            _ => {
                return Err(SchemaError::Parse(
                    format!(
                        "Unknown function attribute '{}'. Valid attributes: {}",
                        name.value,
                        FunctionAttribute::NAMES.join(", ")
                    ),
                    name.span,
                ));
            }
        };

        let end = self.expect(TokenKind::RBracket)?.span;
        Ok(with_span(attribute, start.merge(end)))
    }

    /// Parses identifiers or strings up to `close`, which it consumes.
    fn parse_name_list(&mut self, close: TokenKind) -> Result<Vec<RoleName>> {
        self.skip_newlines();
        let mut names = Vec::new();
        while !self.check(close.clone()) && !self.is_at_end() {
            let span = self.current_span();
            let name = if let Some(TokenKind::String(name)) = self.peek_kind() {
                self.advance();
                RoleName {
                    name,
                    quoted: true,
                    span,
                }
            } else {
                let ident = self.parse_ident()?;
                RoleName {
                    name: ident.value,
                    quoted: false,
                    span: ident.span,
                }
            };
            names.push(name);
            self.skip_newlines();
            if !self.check(TokenKind::Comma) {
                break;
            }
            self.advance();
            self.skip_newlines();
        }
        if close == TokenKind::RBracket {
            self.expect(close)?;
        }
        Ok(names)
    }
}

fn attribute_shape(name: &Ident) -> &'static str {
    match name.value.as_str() {
        "language" => "#[language(plpgsql)]",
        "volatility" => "#[volatility(Stable)]",
        "security" => "#[security(Definer)]",
        "search_path" => "#[search_path(\"\")] or #[search_path(public, extensions)]",
        "schema" => "#[schema(\"app\")]",
        "client_name" => "#[client_name(search_by_tag)]",
        _ => "#[execute(to: [authenticated])]",
    }
}

fn unknown_value<T: std::fmt::Display>(value: &Ident, attribute: &str, valid: &[T]) -> SchemaError {
    SchemaError::Parse(
        format!(
            "Unknown {attribute} '{}'. Valid options: {}",
            value.value,
            valid
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        value.span,
    )
}

fn with_span(attribute: FunctionAttribute, span: Span) -> FunctionAttribute {
    match attribute {
        FunctionAttribute::Language { name, .. } => FunctionAttribute::Language { name, span },
        FunctionAttribute::Volatility { value, .. } => {
            FunctionAttribute::Volatility { value, span }
        }
        FunctionAttribute::Security { value, .. } => FunctionAttribute::Security { value, span },
        FunctionAttribute::Strict { .. } => FunctionAttribute::Strict { span },
        FunctionAttribute::SearchPath { schemas, .. } => {
            FunctionAttribute::SearchPath { schemas, span }
        }
        FunctionAttribute::Schema { name, .. } => FunctionAttribute::Schema { name, span },
        FunctionAttribute::Execute { roles, .. } => FunctionAttribute::Execute { roles, span },
        FunctionAttribute::ClientName { name, .. } => FunctionAttribute::ClientName { name, span },
    }
}
