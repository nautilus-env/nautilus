//! A field inside a `model` or a `type`: its name, its type, the modifier that
//! follows it and the attributes attached to it, plus the model-level
//! attributes written in the same block.

use crate::ast::*;
use crate::error::{Result, SchemaError};
use crate::span::Span;
use crate::token::TokenKind;

use super::Parser;

impl<'a> Parser<'a> {
    /// Parses a field declaration.
    pub(super) fn parse_field_decl(&mut self) -> Result<FieldDecl> {
        let name = self.parse_ident()?;
        let field_type = self.parse_field_type()?;
        let modifier = self.parse_field_modifier()?;

        let mut attributes = Vec::new();
        while self.check(TokenKind::At) && !self.check(TokenKind::AtAt) {
            attributes.push(self.parse_field_attribute()?);
        }

        let span = name.span.merge(self.previous_span());

        Ok(FieldDecl {
            name,
            field_type,
            modifier,
            attributes,
            span,
        })
    }

    /// Parses a field type.
    pub(super) fn parse_field_type(&mut self) -> Result<FieldType> {
        let ident = self.parse_ident()?;

        let field_type = match ident.value.as_str() {
            "String" => FieldType::String,
            "Boolean" => FieldType::Boolean,
            "Int" => FieldType::Int,
            "BigInt" => FieldType::BigInt,
            "SmallInt" => FieldType::SmallInt,
            "Float" => FieldType::Float,
            "Float4" => FieldType::Float4,
            "DateTime" => FieldType::DateTime,
            "DateTimeTz" => FieldType::DateTimeTz,
            "Date" => FieldType::Date,
            "Time" => FieldType::Time,
            "Interval" => FieldType::Interval,
            "Bytes" => FieldType::Bytes,
            "Json" => FieldType::Json,
            "Uuid" => FieldType::Uuid,
            "Citext" => FieldType::Citext,
            "Hstore" => FieldType::Hstore,
            "Ltree" => FieldType::Ltree,
            "Geometry" => FieldType::Geometry,
            "Geography" => FieldType::Geography,
            "Vector" => {
                self.expect(TokenKind::LParen)?;
                let dimension = self.parse_number()?.parse::<u32>().map_err(|_| {
                    SchemaError::Parse(
                        "Invalid vector dimension value".to_string(),
                        self.current_span(),
                    )
                })?;
                self.expect(TokenKind::RParen)?;
                FieldType::Vector { dimension }
            }
            "Jsonb" => FieldType::Jsonb,
            "Xml" => FieldType::Xml,
            "Inet" => FieldType::Inet,
            "Cidr" => FieldType::Cidr,
            "Char" => {
                self.expect(TokenKind::LParen)?;
                let length = self.parse_number()?.parse::<u32>().map_err(|_| {
                    SchemaError::Parse("Invalid length value".to_string(), self.current_span())
                })?;
                self.expect(TokenKind::RParen)?;
                FieldType::Char { length }
            }
            "VarChar" => {
                self.expect(TokenKind::LParen)?;
                let length = self.parse_number()?.parse::<u32>().map_err(|_| {
                    SchemaError::Parse("Invalid length value".to_string(), self.current_span())
                })?;
                self.expect(TokenKind::RParen)?;
                FieldType::VarChar { length }
            }
            "Decimal" => {
                if self.check(TokenKind::LParen) {
                    self.advance();
                    let precision = self.parse_number()?.parse::<u32>().map_err(|_| {
                        SchemaError::Parse(
                            "Invalid precision value".to_string(),
                            self.current_span(),
                        )
                    })?;
                    self.expect(TokenKind::Comma)?;
                    let scale = self.parse_number()?.parse::<u32>().map_err(|_| {
                        SchemaError::Parse("Invalid scale value".to_string(), self.current_span())
                    })?;
                    self.expect(TokenKind::RParen)?;
                    FieldType::Decimal { precision, scale }
                } else {
                    return Err(SchemaError::Parse(
                        "Decimal type requires precision and scale: Decimal(p, s)".to_string(),
                        ident.span,
                    ));
                }
            }
            _ => FieldType::UserType(ident.value),
        };

        Ok(field_type)
    }

    /// Parses field modifiers (`?`, `!`, `[]`, `[]?` or `[]!`).
    pub(super) fn parse_field_modifier(&mut self) -> Result<FieldModifier> {
        if self.check(TokenKind::Question) {
            self.advance();
            Ok(FieldModifier::Optional)
        } else if self.check(TokenKind::Bang) {
            self.advance();
            Ok(FieldModifier::NotNull)
        } else if self.check(TokenKind::LBracket) {
            self.advance();
            self.expect(TokenKind::RBracket)?;
            if self.check(TokenKind::Question) {
                self.advance();
                Ok(FieldModifier::OptionalArray)
            } else if self.check(TokenKind::Bang) {
                self.advance();
                Ok(FieldModifier::NotNullArray)
            } else {
                Ok(FieldModifier::Array)
            }
        } else {
            Ok(FieldModifier::None)
        }
    }

    /// Parses a field attribute (@id, @unique, etc.).
    pub(super) fn parse_field_attribute(&mut self) -> Result<FieldAttribute> {
        let at_token = self.expect(TokenKind::At)?;
        let at_span = at_token.span;
        let name = self.parse_ident()?;

        match name.value.as_str() {
            "id" => Ok(FieldAttribute::Id),
            "unique" => Ok(FieldAttribute::Unique),
            "ignore" => Ok(FieldAttribute::Ignore {
                span: at_span.merge(name.span),
            }),
            "updatedAt" => Ok(FieldAttribute::UpdatedAt {
                span: at_span.merge(name.span),
            }),
            "omit" => Ok(FieldAttribute::Omit {
                span: at_span.merge(name.span),
            }),
            "default" => {
                self.expect(TokenKind::LParen)?;
                let expr = self.parse_expr()?;
                let rparen = self.expect(TokenKind::RParen)?;
                let full_span = at_span.merge(rparen.span);
                Ok(FieldAttribute::Default(expr, full_span))
            }
            "map" => {
                self.expect(TokenKind::LParen)?;
                let map_name = self.parse_string()?;
                self.expect(TokenKind::RParen)?;
                Ok(FieldAttribute::Map(map_name))
            }
            "store" => {
                let start = name.span;
                self.expect(TokenKind::LParen)?;
                let strategy_ident = self.parse_ident()?;
                let strategy = match strategy_ident.value.as_str() {
                    "json" => StorageStrategy::Json,
                    "native" => StorageStrategy::Native,
                    _ => {
                        return Err(SchemaError::Parse(
                            format!(
                                "Unknown storage strategy: '{}'. Valid options: 'json', 'native'",
                                strategy_ident.value
                            ),
                            strategy_ident.span,
                        ));
                    }
                };
                let end = self.expect(TokenKind::RParen)?.span;
                Ok(FieldAttribute::Store {
                    strategy,
                    span: start.merge(end),
                })
            }
            "relation" => {
                let start = name.span;
                self.expect(TokenKind::LParen)?;
                self.skip_newlines();

                let mut rel_name = None;
                let mut fields = None;
                let mut references = None;
                let mut on_delete = None;
                let mut on_update = None;

                if matches!(self.peek_kind(), Some(TokenKind::String(_))) {
                    rel_name = Some(self.parse_string()?);
                    self.skip_newlines();

                    if self.check(TokenKind::Comma) {
                        self.advance();
                        self.skip_newlines();
                    }
                }

                while !self.check(TokenKind::RParen) && !self.is_at_end() {
                    let arg_name = self.parse_ident()?;
                    self.skip_newlines();
                    self.expect(TokenKind::Colon)?;
                    self.skip_newlines();

                    match arg_name.value.as_str() {
                        "name" => rel_name = Some(self.parse_string()?),
                        "fields" => fields = Some(self.parse_ident_array()?),
                        "references" => references = Some(self.parse_ident_array()?),
                        "onDelete" => on_delete = Some(self.parse_referential_action()?),
                        "onUpdate" => on_update = Some(self.parse_referential_action()?),
                        _ => {
                            return Err(SchemaError::Parse(
                                format!("Unknown relation argument: {}", arg_name.value),
                                arg_name.span,
                            ));
                        }
                    }

                    self.skip_newlines();
                    if self.check(TokenKind::Comma) {
                        self.advance();
                        self.skip_newlines();
                    }
                }

                let end = self.expect(TokenKind::RParen)?.span;
                Ok(FieldAttribute::Relation {
                    name: rel_name,
                    fields,
                    references,
                    on_delete,
                    on_update,
                    span: start.merge(end),
                })
            }
            "computed" => {
                let start = at_span;
                self.expect(TokenKind::LParen)?;
                let expr = self.parse_sql_expr()?;
                self.expect(TokenKind::Comma)?;
                let kind_ident = self.parse_ident()?;
                let kind = match kind_ident.value.as_str() {
                    "Stored" => ComputedKind::Stored,
                    "Virtual" => ComputedKind::Virtual,
                    other => {
                        return Err(SchemaError::Parse(
                            format!(
                                "Unknown computed kind '{}'. Valid options: Stored, Virtual",
                                other
                            ),
                            kind_ident.span,
                        ));
                    }
                };
                let end = self.expect(TokenKind::RParen)?.span;
                Ok(FieldAttribute::Computed {
                    expr,
                    kind,
                    span: start.merge(end),
                })
            }
            "check" => {
                let start = at_span;
                self.expect(TokenKind::LParen)?;
                let expr = self.parse_bool_expr()?;
                let end = self.expect(TokenKind::RParen)?.span;
                Ok(FieldAttribute::Check {
                    expr,
                    span: start.merge(end),
                })
            }
            _ => Err(SchemaError::Parse(
                format!("Unknown field attribute: @{}", name.value),
                name.span,
            )),
        }
    }

    /// Parses a model attribute (@@map, @@id, etc.).
    pub(super) fn parse_model_attribute(&mut self) -> Result<ModelAttribute> {
        self.expect(TokenKind::AtAt)?;
        let name = self.parse_ident()?;

        match name.value.as_str() {
            "map" => {
                self.expect(TokenKind::LParen)?;
                let map_name = self.parse_string()?;
                self.expect(TokenKind::RParen)?;
                Ok(ModelAttribute::Map(map_name))
            }
            "id" => {
                self.expect(TokenKind::LParen)?;
                let fields = self.parse_ident_array()?;
                self.expect(TokenKind::RParen)?;
                Ok(ModelAttribute::Id(fields))
            }
            "unique" => {
                self.expect(TokenKind::LParen)?;
                let fields = self.parse_ident_array()?;
                self.expect(TokenKind::RParen)?;
                Ok(ModelAttribute::Unique(fields))
            }
            "index" => {
                let start = name.span;
                self.expect(TokenKind::LParen)?;
                self.skip_newlines();
                let (fields, orders) = self.parse_index_field_array()?;
                self.skip_newlines();
                let mut index_type: Option<Ident> = None;
                let mut opclass: Option<Ident> = None;
                let mut m: Option<u32> = None;
                let mut ef_construction: Option<u32> = None;
                let mut lists: Option<u32> = None;
                let mut index_name: Option<String> = None;
                let mut index_map: Option<String> = None;
                let mut predicate: Option<crate::bool_expr::BoolExpr> = None;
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
                    match key.value.as_str() {
                        "type" => {
                            index_type = Some(self.parse_ident()?);
                        }
                        "opclass" => {
                            opclass = Some(self.parse_ident()?);
                        }
                        "m" => {
                            m = Some(self.parse_u32_literal("m")?);
                        }
                        "ef_construction" => {
                            ef_construction = Some(self.parse_u32_literal("ef_construction")?);
                        }
                        "lists" => {
                            lists = Some(self.parse_u32_literal("lists")?);
                        }
                        "name" => {
                            index_name = Some(self.parse_string()?);
                        }
                        "map" => {
                            index_map = Some(self.parse_string()?);
                        }
                        "where" => {
                            predicate = Some(self.parse_bool_expr_until(true)?);
                        }
                        _ => {
                            return Err(SchemaError::Parse(
                                format!("Unknown @@index argument: '{}'", key.value),
                                key.span,
                            ));
                        }
                    }
                    self.skip_newlines();
                }
                let end = self.expect(TokenKind::RParen)?.span;
                Ok(ModelAttribute::Index {
                    fields,
                    orders,
                    index_type,
                    opclass,
                    m,
                    ef_construction,
                    lists,
                    name: index_name,
                    map: index_map,
                    predicate,
                    span: start.merge(end),
                })
            }
            "check" => {
                self.expect(TokenKind::LParen)?;
                let expr = self.parse_bool_expr()?;
                let end = self.expect(TokenKind::RParen)?.span;
                Ok(ModelAttribute::Check {
                    expr,
                    span: name.span.merge(end),
                })
            }
            "ignore" => Ok(ModelAttribute::Ignore { span: name.span }),
            "external" => Ok(ModelAttribute::External { span: name.span }),
            "rls" => {
                if self.check(TokenKind::LParen) {
                    self.parse_rls_args(name.span)
                } else {
                    Ok(ModelAttribute::Rls {
                        enabled: true,
                        force: false,
                        span: name.span,
                    })
                }
            }
            "policy" => self.parse_policy_args(name.span),
            "grant" => self.parse_grant_args(name.span),
            "trigger" => self.parse_trigger_args(name.span),
            "schema" => {
                self.expect(TokenKind::LParen)?;
                let schema_name = self.parse_string()?;
                let end = self.expect(TokenKind::RParen)?.span;
                Ok(ModelAttribute::Schema {
                    name: schema_name,
                    span: name.span.merge(end),
                })
            }
            _ => Err(SchemaError::Parse(
                format!("Unknown model attribute: @@{}", name.value),
                name.span,
            )),
        }
    }

    /// Parses the arguments of `@@rls`: `(false)`, `(force: true)` or
    /// `(true, force: true)`.
    fn parse_rls_args(&mut self, start: Span) -> Result<ModelAttribute> {
        self.expect(TokenKind::LParen)?;
        self.skip_newlines();
        let mut enabled: Option<bool> = None;
        let mut force: Option<bool> = None;

        while !self.check(TokenKind::RParen) && !self.is_at_end() {
            if let Some(value) = self.peek_bool() {
                if enabled.is_some() || force.is_some() {
                    return Err(SchemaError::Parse(
                        "@@rls takes one true/false, written before `force:`".to_string(),
                        self.current_span(),
                    ));
                }
                self.advance();
                enabled = Some(value);
            } else {
                let key = self.parse_ident()?;
                if key.value != "force" {
                    return Err(SchemaError::Parse(
                        format!(
                            "Unknown @@rls argument: '{}'. Valid arguments: true, false, force",
                            key.value
                        ),
                        key.span,
                    ));
                }
                if force.is_some() {
                    return Err(SchemaError::Parse(
                        "Duplicate @@rls argument 'force'".to_string(),
                        key.span,
                    ));
                }
                self.skip_newlines();
                self.expect(TokenKind::Colon)?;
                self.skip_newlines();
                let Some(value) = self.peek_bool() else {
                    return Err(SchemaError::Parse(
                        "@@rls `force:` must be true or false".to_string(),
                        self.current_span(),
                    ));
                };
                self.advance();
                force = Some(value);
            }
            self.skip_newlines();
            if !self.check(TokenKind::Comma) {
                break;
            }
            self.advance();
            self.skip_newlines();
        }

        let end = self.expect(TokenKind::RParen)?.span;
        let span = start.merge(end);
        if enabled.is_none() && force.is_none() {
            return Err(SchemaError::Parse(
                "@@rls() needs an argument: write @@rls, @@rls(false) or @@rls(force: true)"
                    .to_string(),
                span,
            ));
        }
        Ok(ModelAttribute::Rls {
            enabled: enabled.unwrap_or(true),
            force: force.unwrap_or(false),
            span,
        })
    }

    /// Parses the arguments of `@@policy`: the name, then `as:`, `for:`, `to:`,
    /// `using:` and `check:` in any order.
    fn parse_policy_args(&mut self, start: Span) -> Result<ModelAttribute> {
        const VALID: &str = "as, for, to, using, check";
        self.expect(TokenKind::LParen)?;
        self.skip_newlines();
        let name_span = self.current_span();
        let name = match self.peek_kind() {
            Some(TokenKind::String(_)) => self.parse_string()?,
            _ => {
                return Err(SchemaError::Parse(
                    "@@policy starts with the policy name as a string: @@policy(\"owner reads\", …)"
                        .to_string(),
                    name_span,
                ));
            }
        };
        let mut policy = PolicyAttribute {
            name,
            name_span,
            kind: None,
            command: None,
            roles: None,
            using: None,
            check: None,
            span: start,
        };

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
            let duplicate = match key.value.as_str() {
                "as" => {
                    let value = self.parse_ident()?;
                    let Some(kind) = PolicyKind::from_schema_name(&value.value) else {
                        return Err(SchemaError::Parse(
                            format!(
                                "Unknown policy kind '{}'. Valid options: Permissive, Restrictive",
                                value.value
                            ),
                            value.span,
                        ));
                    };
                    policy.kind.replace(kind).is_some()
                }
                "for" => {
                    let value = self.parse_ident()?;
                    let Some(command) = PolicyCommand::from_schema_name(&value.value) else {
                        return Err(SchemaError::Parse(
                            format!(
                                "Unknown policy command '{}'. Valid options: All, Select, Insert, Update, Delete",
                                value.value
                            ),
                            value.span,
                        ));
                    };
                    policy.command.replace(command).is_some()
                }
                "to" => {
                    let open = self.current_span();
                    let roles = self.parse_role_list()?;
                    if roles.is_empty() {
                        return Err(SchemaError::Parse(
                            "@@policy `to:` needs at least one role; leave it out for every role (public)"
                                .to_string(),
                            open.merge(self.previous_span()),
                        ));
                    }
                    policy.roles.replace(roles).is_some()
                }
                "using" | "check" => {
                    let span = self.current_span();
                    let sql = self.parse_string().map_err(|_| {
                        SchemaError::Parse(
                            format!(
                                "@@policy `{}:` takes the SQL expression as a string",
                                key.value
                            ),
                            span,
                        )
                    })?;
                    let slot = if key.value == "using" {
                        &mut policy.using
                    } else {
                        &mut policy.check
                    };
                    slot.replace(PolicyExpr { sql, span }).is_some()
                }
                other => {
                    return Err(SchemaError::Parse(
                        format!("Unknown @@policy argument: '{other}'. Valid arguments: {VALID}"),
                        key.span,
                    ));
                }
            };
            if duplicate {
                return Err(SchemaError::Parse(
                    format!("Duplicate @@policy argument '{}'", key.value),
                    key.span,
                ));
            }
            self.skip_newlines();
        }

        let end = self.expect(TokenKind::RParen)?.span;
        policy.span = start.merge(end);
        Ok(ModelAttribute::Policy(policy))
    }

    /// Parses the arguments of `@@grant`: the privilege list, then `to:` and
    /// `fields:` in any order.
    fn parse_grant_args(&mut self, start: Span) -> Result<ModelAttribute> {
        const VALID: &str = "to, fields";
        self.expect(TokenKind::LParen)?;
        self.skip_newlines();
        if !self.check(TokenKind::LBracket) {
            return Err(SchemaError::Parse(
                "@@grant starts with the list of privileges: @@grant([Select], to: [authenticated])"
                    .to_string(),
                self.current_span(),
            ));
        }
        let open = self.current_span();
        let privileges = self.parse_privilege_list()?;
        if privileges.is_empty() {
            return Err(SchemaError::Parse(
                "@@grant needs at least one privilege".to_string(),
                open.merge(self.previous_span()),
            ));
        }
        let mut roles: Option<Vec<RoleName>> = None;
        let mut fields: Option<Vec<Ident>> = None;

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
                "to" => {
                    let list = self.parse_role_list()?;
                    if list.is_empty() {
                        return Err(SchemaError::Parse(
                            "@@grant `to:` needs at least one role".to_string(),
                            open.merge(self.previous_span()),
                        ));
                    }
                    roles.replace(list).is_some()
                }
                "fields" => {
                    let list = self.parse_ident_array()?;
                    if list.is_empty() {
                        return Err(SchemaError::Parse(
                            "@@grant `fields:` needs at least one field; leave it out for the whole table"
                                .to_string(),
                            open.merge(self.previous_span()),
                        ));
                    }
                    fields.replace(list).is_some()
                }
                other => {
                    return Err(SchemaError::Parse(
                        format!("Unknown @@grant argument: '{other}'. Valid arguments: {VALID}"),
                        key.span,
                    ));
                }
            };
            if duplicate {
                return Err(SchemaError::Parse(
                    format!("Duplicate @@grant argument '{}'", key.value),
                    key.span,
                ));
            }
            self.skip_newlines();
        }

        let end = self.expect(TokenKind::RParen)?.span;
        let span = start.merge(end);
        let Some(roles) = roles else {
            return Err(SchemaError::Parse(
                "@@grant needs the roles that receive the privileges: to: [authenticated]"
                    .to_string(),
                span,
            ));
        };
        Ok(ModelAttribute::Grant(GrantAttribute {
            privileges,
            roles,
            fields,
            span,
        }))
    }

    /// Parses the privilege list of `@@grant`: `[Select, Insert]`.
    fn parse_privilege_list(&mut self) -> Result<Vec<GrantPrivilege>> {
        self.expect(TokenKind::LBracket)?;
        self.skip_newlines();
        let mut privileges = Vec::new();
        while !self.check(TokenKind::RBracket) && !self.is_at_end() {
            let ident = self.parse_ident()?;
            let Some(privilege) = Privilege::from_schema_name(&ident.value) else {
                let valid: Vec<&str> = Privilege::ALL.iter().map(|p| p.as_str()).collect();
                return Err(SchemaError::Parse(
                    format!(
                        "Unknown privilege '{}'. Valid options: {}",
                        ident.value,
                        valid.join(", ")
                    ),
                    ident.span,
                ));
            };
            privileges.push(GrantPrivilege {
                privilege,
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
        Ok(privileges)
    }

    /// Parses a role list such as `to: […]` of `@@policy` and `@@grant`:
    /// identifiers, or strings for names that are not.
    fn parse_role_list(&mut self) -> Result<Vec<RoleName>> {
        self.expect(TokenKind::LBracket)?;
        self.skip_newlines();
        let mut roles = Vec::new();
        while !self.check(TokenKind::RBracket) && !self.is_at_end() {
            let span = self.current_span();
            let role = if let Some(TokenKind::String(name)) = self.peek_kind() {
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
            roles.push(role);
            self.skip_newlines();
            if !self.check(TokenKind::Comma) {
                break;
            }
            self.advance();
            self.skip_newlines();
        }
        self.expect(TokenKind::RBracket)?;
        Ok(roles)
    }

    fn peek_bool(&self) -> Option<bool> {
        match self.peek_kind() {
            Some(TokenKind::True) => Some(true),
            Some(TokenKind::False) => Some(false),
            _ => None,
        }
    }

    /// Parses an array of identifiers [a, b, c].
    pub(super) fn parse_ident_array(&mut self) -> Result<Vec<Ident>> {
        self.expect(TokenKind::LBracket)?;
        self.skip_newlines();
        let mut idents = Vec::new();

        while !self.check(TokenKind::RBracket) && !self.is_at_end() {
            idents.push(self.parse_ident()?);
            self.skip_newlines();
            if self.check(TokenKind::Comma) {
                self.advance();
                self.skip_newlines();
            }
        }

        self.expect(TokenKind::RBracket)?;
        Ok(idents)
    }

    /// Parses the field list of `@@index`, where each field may carry
    /// `(sort: Asc|Desc, nulls: First|Last)`.
    fn parse_index_field_array(&mut self) -> Result<(Vec<Ident>, Vec<IndexFieldOrder>)> {
        self.expect(TokenKind::LBracket)?;
        self.skip_newlines();
        let mut fields = Vec::new();
        let mut orders = Vec::new();

        while !self.check(TokenKind::RBracket) && !self.is_at_end() {
            fields.push(self.parse_ident()?);
            orders.push(if self.check(TokenKind::LParen) {
                self.parse_index_field_order()?
            } else {
                IndexFieldOrder::default()
            });
            self.skip_newlines();
            if self.check(TokenKind::Comma) {
                self.advance();
                self.skip_newlines();
            }
        }

        self.expect(TokenKind::RBracket)?;
        Ok((fields, orders))
    }

    fn parse_index_field_order(&mut self) -> Result<IndexFieldOrder> {
        let start = self.expect(TokenKind::LParen)?.span;
        self.skip_newlines();
        let mut order = IndexFieldOrder::default();
        loop {
            let key = self.parse_ident()?;
            self.skip_newlines();
            self.expect(TokenKind::Colon)?;
            self.skip_newlines();
            let value = self.parse_ident()?;
            let duplicate = match key.value.as_str() {
                "sort" => {
                    let sort = match value.value.as_str() {
                        "Asc" => SortOrder::Asc,
                        "Desc" => SortOrder::Desc,
                        other => {
                            return Err(SchemaError::Parse(
                                format!("Unknown sort order '{other}'. Valid options: Asc, Desc"),
                                value.span,
                            ));
                        }
                    };
                    order.sort.replace(sort).is_some()
                }
                "nulls" => {
                    let nulls = match value.value.as_str() {
                        "First" => NullsOrder::First,
                        "Last" => NullsOrder::Last,
                        other => {
                            return Err(SchemaError::Parse(
                                format!(
                                    "Unknown nulls order '{other}'. Valid options: First, Last"
                                ),
                                value.span,
                            ));
                        }
                    };
                    order.nulls.replace(nulls).is_some()
                }
                other => {
                    return Err(SchemaError::Parse(
                        format!(
                            "Unknown @@index field argument: '{other}'. Valid arguments: sort, nulls"
                        ),
                        key.span,
                    ));
                }
            };
            if duplicate {
                return Err(SchemaError::Parse(
                    format!("Duplicate @@index field argument: '{}'", key.value),
                    key.span,
                ));
            }
            self.skip_newlines();
            if !self.check(TokenKind::Comma) {
                break;
            }
            self.advance();
            self.skip_newlines();
            if self.check(TokenKind::RParen) {
                break;
            }
        }
        let end = self.expect(TokenKind::RParen)?.span;
        order.span = Some(start.merge(end));
        Ok(order)
    }

    /// Parses a referential action (Cascade, SetNull, etc.).
    pub(super) fn parse_referential_action(&mut self) -> Result<ReferentialAction> {
        let ident = self.parse_ident()?;
        match ident.value.as_str() {
            "Cascade" => Ok(ReferentialAction::Cascade),
            "Restrict" => Ok(ReferentialAction::Restrict),
            "NoAction" => Ok(ReferentialAction::NoAction),
            "SetNull" => Ok(ReferentialAction::SetNull),
            "SetDefault" => Ok(ReferentialAction::SetDefault),
            _ => Err(SchemaError::Parse(
                format!("Unknown referential action: {}", ident.value),
                ident.span,
            )),
        }
    }
}
