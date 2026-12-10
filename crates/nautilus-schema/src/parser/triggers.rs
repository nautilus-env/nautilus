//! The arguments of `@@trigger`.

use crate::ast::*;
use crate::error::{Result, SchemaError};
use crate::span::Span;
use crate::token::TokenKind;

use super::Parser;

const VALID: &str = "before, after, of, each, when, execute, args, enabled";

impl<'a> Parser<'a> {
    /// Parses the arguments of `@@trigger`: the name, then `before:` or
    /// `after:`, `of:`, `each:`, `when:`, `execute:`, `args:` and `enabled:`
    /// in any order.
    pub(super) fn parse_trigger_args(&mut self, start: Span) -> Result<ModelAttribute> {
        self.expect(TokenKind::LParen)?;
        self.skip_newlines();
        let name_span = self.current_span();
        let name = match self.peek_kind() {
            Some(TokenKind::String(_)) => self.parse_string()?,
            _ => {
                return Err(SchemaError::Parse(
                    "@@trigger starts with the trigger name as a string: @@trigger(\"touch\", …)"
                        .to_string(),
                    name_span,
                ));
            }
        };

        let mut timing: Option<(TriggerTiming, Span)> = None;
        let mut events: Vec<TriggerEventName> = Vec::new();
        let mut columns: Option<Vec<Ident>> = None;
        let mut level: Option<TriggerLevel> = None;
        let mut condition: Option<TriggerText> = None;
        let mut function: Option<TriggerFunctionRef> = None;
        let mut args: Option<Vec<TriggerText>> = None;
        let mut enabled: Option<bool> = None;

        self.skip_newlines();
        while self.check(TokenKind::Comma) {
            self.advance();
            self.skip_newlines();
            if self.check(TokenKind::RParen) {
                break;
            }
            let key = self.parse_ident()?;
            self.skip_newlines();
            self.expect(TokenKind::Colon)?;
            self.skip_newlines();
            let open = self.current_span();
            let duplicate = match key.value.as_str() {
                "before" | "after" => {
                    let this = if key.value == "before" {
                        TriggerTiming::Before
                    } else {
                        TriggerTiming::After
                    };
                    if let Some((other, _)) = timing
                        && other != this
                    {
                        return Err(SchemaError::Parse(
                            "@@trigger takes either `before:` or `after:`, not both".to_string(),
                            key.span,
                        ));
                    }
                    events = self.parse_trigger_events()?;
                    if events.is_empty() {
                        return Err(SchemaError::Parse(
                            format!(
                                "@@trigger `{}:` needs at least one event: Insert, Update, Delete \
                                 or Truncate",
                                key.value
                            ),
                            open.merge(self.previous_span()),
                        ));
                    }
                    timing.replace((this, key.span)).is_some()
                }
                "of" => {
                    let list = self.parse_ident_array()?;
                    if list.is_empty() {
                        return Err(SchemaError::Parse(
                            "@@trigger `of:` needs at least one field; leave it out to fire on \
                             any update"
                                .to_string(),
                            open.merge(self.previous_span()),
                        ));
                    }
                    columns.replace(list).is_some()
                }
                "each" => {
                    let value = self.parse_ident()?;
                    let Some(parsed) = TriggerLevel::from_schema_name(&value.value) else {
                        return Err(SchemaError::Parse(
                            format!(
                                "Unknown trigger level '{}'. Valid options: Row, Statement",
                                value.value
                            ),
                            value.span,
                        ));
                    };
                    level.replace(parsed).is_some()
                }
                "when" => {
                    let value = self.parse_string().map_err(|_| {
                        SchemaError::Parse(
                            "@@trigger `when:` takes the SQL condition as a string".to_string(),
                            open,
                        )
                    })?;
                    condition
                        .replace(TriggerText { value, span: open })
                        .is_some()
                }
                "execute" => {
                    let target = match self.peek_kind() {
                        Some(TokenKind::String(_)) => TriggerFunctionRef::External {
                            name: self.parse_string()?,
                            span: open,
                        },
                        Some(TokenKind::Ident(_)) => {
                            TriggerFunctionRef::Declared(self.parse_ident()?)
                        }
                        _ => {
                            return Err(SchemaError::Parse(
                                "@@trigger `execute:` names a function of the schema, or one it \
                                 does not declare as a string: execute: \"extensions.moddatetime\""
                                    .to_string(),
                                open,
                            ));
                        }
                    };
                    function.replace(target).is_some()
                }
                "args" => {
                    let list = self.parse_trigger_args_list()?;
                    args.replace(list).is_some()
                }
                "enabled" => {
                    let value = match self.peek_kind() {
                        Some(TokenKind::True) => true,
                        Some(TokenKind::False) => false,
                        _ => {
                            return Err(SchemaError::Parse(
                                "@@trigger `enabled:` must be true or false".to_string(),
                                open,
                            ));
                        }
                    };
                    self.advance();
                    enabled.replace(value).is_some()
                }
                other => {
                    return Err(SchemaError::Parse(
                        format!("Unknown @@trigger argument: '{other}'. Valid arguments: {VALID}"),
                        key.span,
                    ));
                }
            };
            if duplicate {
                return Err(SchemaError::Parse(
                    format!("Duplicate @@trigger argument '{}'", key.value),
                    key.span,
                ));
            }
            self.skip_newlines();
        }

        let end = self.expect(TokenKind::RParen)?.span;
        let span = start.merge(end);
        let Some((timing, _)) = timing else {
            return Err(SchemaError::Parse(
                "@@trigger needs the events it fires on: before: [Insert, Update] or after: \
                 [Delete]"
                    .to_string(),
                span,
            ));
        };
        let Some(function) = function else {
            return Err(SchemaError::Parse(
                "@@trigger needs the function it runs: execute: touch_updated_at".to_string(),
                span,
            ));
        };
        Ok(ModelAttribute::Trigger(TriggerAttribute {
            name,
            name_span,
            timing,
            events,
            columns,
            level,
            condition,
            function,
            args,
            enabled,
            span,
        }))
    }

    /// Parses the event list of `before:` or `after:`: `[Insert, Update]`.
    fn parse_trigger_events(&mut self) -> Result<Vec<TriggerEventName>> {
        self.expect(TokenKind::LBracket)?;
        self.skip_newlines();
        let mut events = Vec::new();
        while !self.check(TokenKind::RBracket) && !self.is_at_end() {
            let ident = self.parse_ident()?;
            let Some(event) = TriggerEvent::from_schema_name(&ident.value) else {
                return Err(SchemaError::Parse(
                    format!(
                        "Unknown trigger event '{}'. Valid options: Insert, Update, Delete, Truncate",
                        ident.value
                    ),
                    ident.span,
                ));
            };
            events.push(TriggerEventName {
                event,
                span: ident.span,
            });
            self.skip_newlines();
            if !self.check(TokenKind::Comma) {
                break;
            }
            self.advance();
            self.skip_newlines();
        }
        self.expect(TokenKind::RBracket)?;
        Ok(events)
    }

    /// Parses the string list of `args:`: `["updated_at"]`.
    fn parse_trigger_args_list(&mut self) -> Result<Vec<TriggerText>> {
        self.expect(TokenKind::LBracket)?;
        self.skip_newlines();
        let mut args = Vec::new();
        while !self.check(TokenKind::RBracket) && !self.is_at_end() {
            let span = self.current_span();
            let value = self.parse_string().map_err(|_| {
                SchemaError::Parse(
                    "@@trigger `args:` takes strings: args: [\"updated_at\"]".to_string(),
                    span,
                )
            })?;
            args.push(TriggerText { value, span });
            self.skip_newlines();
            if !self.check(TokenKind::Comma) {
                break;
            }
            self.advance();
            self.skip_newlines();
        }
        self.expect(TokenKind::RBracket)?;
        Ok(args)
    }
}
