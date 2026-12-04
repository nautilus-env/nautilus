use super::*;

impl SchemaValidator<'_> {
    pub(super) fn validate_defaults(&mut self) {
        let provider = self.schema.datasource().and_then(|ds| ds.provider());
        let models: Vec<_> = self.schema.models().cloned().collect();
        for model in &models {
            for field in &model.fields {
                for attr in &field.attributes {
                    if let FieldAttribute::Default(expr, _) = attr {
                        self.validate_default_value(
                            field,
                            expr,
                            &field.name.value,
                            &model.name.value,
                        );
                        if matches!(provider, Some("sqlite" | "mysql"))
                            && !model.is_view
                            && !model.is_ignored()
                            && !field.is_ignored()
                            && matches!(&field.field_type, FieldType::Int | FieldType::BigInt)
                            && matches!(expr, Expr::FunctionCall { name, args, .. } if name.value == "autoincrement" && args.is_empty())
                            && !Self::is_single_field_primary_key(model, field)
                        {
                            self.errors.push_back(SchemaError::Validation(
                                format!(
                                    "autoincrement() on '{}.{}' requires a single-column primary key on {}",
                                    model.name.value, field.name.value, provider.unwrap_or_default()
                                ),
                                expr.span(),
                            ));
                        }
                    }
                }
            }
        }
    }

    fn is_single_field_primary_key(model: &ModelDecl, field: &FieldDecl) -> bool {
        if let Some(fields) = model.attributes.iter().find_map(|attr| match attr {
            ModelAttribute::Id(fields) => Some(fields.as_slice()),
            _ => None,
        }) {
            return matches!(fields, [key] if key.value == field.name.value);
        }
        field.find_attribute("id").is_some()
    }

    pub(super) fn validate_default_value(
        &mut self,
        field: &FieldDecl,
        expr: &Expr,
        field_name: &str,
        model_name: &str,
    ) {
        let field_type = &field.field_type;

        if field.is_array() {
            match expr {
                Expr::Array { elements, span } => {
                    self.validate_array_default(
                        field_type, elements, *span, field_name, model_name,
                    );
                }
                Expr::FunctionCall { name, args, span } if name.value == "dbgenerated" => {
                    self.validate_dbgenerated_default(
                        field_type, args, *span, field_name, model_name,
                    );
                }
                _ => {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "Default value for array field '{}' in model '{}' must be an array literal",
                            field_name, model_name
                        ),
                        expr.span(),
                    ));
                }
            }
            return;
        }

        match expr {
            Expr::Literal(lit) => {
                self.validate_literal_default(field_type, lit, field_name, model_name);
            }
            Expr::Ident(ident) => {
                self.validate_ident_default(field_type, ident, field_name, model_name);
            }
            Expr::FunctionCall { name, args, span } => {
                self.validate_function_default(
                    field_type,
                    &name.value,
                    args,
                    *span,
                    field_name,
                    model_name,
                );
            }
            Expr::Array { .. } => {
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "Array default value can only be used with array field '{}' in model '{}'",
                        field_name, model_name
                    ),
                    expr.span(),
                ));
            }
            _ => {
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "Unsupported default value expression for field '{}' in model '{}'",
                        field_name, model_name
                    ),
                    expr.span(),
                ));
            }
        }
    }

    fn validate_array_default(
        &mut self,
        field_type: &FieldType,
        elements: &[Expr],
        span: Span,
        field_name: &str,
        model_name: &str,
    ) {
        if let FieldType::UserType(type_name) = field_type {
            if self.models.contains_key(type_name) {
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "Relation field '{}' in model '{}' cannot use @default",
                        field_name, model_name
                    ),
                    span,
                ));
                return;
            }

            if self.composite_types.contains_key(type_name) {
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "Array default for composite type field '{}' in model '{}' is not supported",
                        field_name, model_name
                    ),
                    span,
                ));
                return;
            }
        }

        for element in elements {
            match element {
                Expr::Literal(lit) => {
                    self.validate_literal_default(field_type, lit, field_name, model_name);
                }
                Expr::Ident(ident) => {
                    self.validate_ident_default(field_type, ident, field_name, model_name);
                }
                _ => {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "Array default for field '{}' in model '{}' can only contain literal values",
                            field_name, model_name
                        ),
                        element.span(),
                    ));
                }
            }
        }
    }

    fn validate_ident_default(
        &mut self,
        field_type: &FieldType,
        ident: &Ident,
        field_name: &str,
        model_name: &str,
    ) {
        let FieldType::UserType(type_name) = field_type else {
            self.push_non_enum_default_identifier_error(ident, field_name, model_name);
            return;
        };
        let Some(enum_decl) = self.schema.enums().find(|e| e.name.value == *type_name) else {
            self.push_non_enum_default_identifier_error(ident, field_name, model_name);
            return;
        };

        if enum_decl
            .variants
            .iter()
            .any(|variant| variant.name.value == ident.value)
        {
            return;
        }

        self.errors.push_back(SchemaError::Validation(
            format!(
                "Enum variant '{}' does not exist in enum '{}' for field '{}' in model '{}'",
                ident.value, type_name, field_name, model_name
            ),
            ident.span,
        ));
    }

    fn push_non_enum_default_identifier_error(
        &mut self,
        ident: &Ident,
        field_name: &str,
        model_name: &str,
    ) {
        self.errors.push_back(SchemaError::Validation(
            format!(
                "Default value for field '{}' in model '{}' uses identifier '{}' but field type is not an enum",
                field_name, model_name, ident.value
            ),
            ident.span,
        ));
    }

    pub(super) fn validate_literal_default(
        &mut self,
        field_type: &FieldType,
        lit: &Literal,
        field_name: &str,
        model_name: &str,
    ) {
        match (field_type, lit) {
            // Every text-backed type takes a string literal: the native
            // spellings differ only in the column type the database gets.
            (
                FieldType::String
                | FieldType::Char { .. }
                | FieldType::VarChar { .. }
                | FieldType::Citext
                | FieldType::Ltree
                | FieldType::Xml
                | FieldType::Inet
                | FieldType::Cidr,
                Literal::String(_, _),
            ) => {}
            // The database parses the literal into the column type, so a date,
            // a time of day or an interval is written in the text it accepts.
            (FieldType::Date | FieldType::Time | FieldType::Interval, Literal::String(_, _)) => {}
            (FieldType::Boolean, Literal::Boolean(_, _)) => {}
            (FieldType::SmallInt, Literal::Number(value, _)) if value.parse::<i16>().is_ok() => {}
            (FieldType::Int, Literal::Number(value, _)) if value.parse::<i32>().is_ok() => {}
            (FieldType::BigInt, Literal::Number(value, _)) if value.parse::<i64>().is_ok() => {}
            (
                FieldType::Float | FieldType::Float4 | FieldType::Decimal { .. },
                Literal::Number(_, _),
            ) => {}
            _ => {
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "Type mismatch: field '{}' in model '{}' has type {:?} but default value is {:?}",
                        field_name, model_name, field_type, lit
                    ),
                    lit.span(),
                ));
            }
        }
    }

    pub(super) fn validate_function_default(
        &mut self,
        field_type: &FieldType,
        func_name: &str,
        args: &[Expr],
        span: Span,
        field_name: &str,
        model_name: &str,
    ) {
        if matches!(func_name, "autoincrement" | "now" | "uuidv7") && !args.is_empty() {
            self.errors.push_back(SchemaError::Validation(
                format!("{func_name}() takes no arguments"),
                span,
            ));
            return;
        }
        match func_name {
            "autoincrement" => {
                if !matches!(field_type, FieldType::Int | FieldType::BigInt) {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "autoincrement() can only be used with Int or BigInt fields, but field '{}' in model '{}' has type {:?}",
                            field_name, model_name, field_type
                        ),
                        span,
                    ));
                }
            }
            "uuid" | "uuidv7" => {
                let version = match args {
                    [] => None,
                    [Expr::Literal(Literal::Number(version, _))]
                        if matches!(version.as_str(), "4" | "7") =>
                    {
                        Some(version.as_str())
                    }
                    _ => {
                        self.errors.push_back(SchemaError::Validation(
                            "uuid() takes no arguments or one integer version, 4 or 7".to_string(),
                            span,
                        ));
                        return;
                    }
                };
                if !matches!(field_type, FieldType::Uuid) {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "{}() can only be used with Uuid fields, but field '{}' in model '{}' has type {:?}",
                            func_name, field_name, model_name, field_type
                        ),
                        span,
                    ));
                }

                if func_name == "uuidv7" || version == Some("7") {
                    let provider = self
                        .schema
                        .datasource()
                        .and_then(|datasource| datasource.provider())
                        .and_then(|provider| provider.parse::<DatabaseProvider>().ok());

                    match provider {
                        Some(provider) if !provider.supports_uuidv7_default() => {
                            self.errors.push_back(SchemaError::Validation(
                                format!(
                                    "uuidv7() defaults are not supported by provider '{}' (supported by: PostgreSQL)",
                                    provider
                                ),
                                span,
                            ));
                        }
                        Some(_) => {}
                        None => {
                            self.warnings.push_back(SchemaError::Warning(
                                "uuidv7() defaults are only supported by PostgreSQL, but the schema has no datasource with a recognized provider to validate against".to_string(),
                                span,
                            ));
                        }
                    }
                }
            }
            "now" => {
                if !matches!(field_type, FieldType::DateTime | FieldType::DateTimeTz) {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "now() can only be used with DateTime or DateTimeTz fields, but field '{}' in model '{}' has type {:?}",
                            field_name, model_name, field_type
                        ),
                        span,
                    ));
                }
            }
            "cuid" | "nanoid" | "ulid" => {
                self.validate_id_generator_default(
                    field_type, func_name, args, span, field_name, model_name,
                );
            }
            "dbgenerated" => {
                self.validate_dbgenerated_default(field_type, args, span, field_name, model_name);
            }
            "env" => {}
            _ => {
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "Unknown function '{}' in default value for field '{}' in model '{}'",
                        func_name, field_name, model_name
                    ),
                    span,
                ));
            }
        }
    }

    /// `cuid()`, `cuid(2)`, `nanoid()`, `nanoid(length)` and `ulid()`: text
    /// the engine generates, so the column has to hold every character of it.
    fn validate_id_generator_default(
        &mut self,
        field_type: &FieldType,
        func_name: &str,
        args: &[Expr],
        span: Span,
        field_name: &str,
        model_name: &str,
    ) {
        let number_arg = match args {
            [] => None,
            [Expr::Literal(Literal::Number(value, _))] => Some(value.as_str()),
            _ => Some(""),
        };
        let generator = match (func_name, number_arg) {
            ("cuid", None) => Ok(IdGenerator::Cuid),
            ("cuid", Some("2")) => Ok(IdGenerator::Cuid2),
            ("cuid", Some(_)) => {
                Err("cuid() takes no argument, or 2 for a CUID2: cuid(2)".to_string())
            }
            ("nanoid", None) => Ok(IdGenerator::Nanoid {
                length: IdGenerator::DEFAULT_NANOID_LENGTH,
            }),
            ("nanoid", Some(length)) => length
                .parse::<usize>()
                .ok()
                .filter(|length| {
                    (IdGenerator::MIN_NANOID_LENGTH..=IdGenerator::MAX_NANOID_LENGTH)
                        .contains(length)
                })
                .map(|length| IdGenerator::Nanoid { length })
                .ok_or_else(|| {
                    format!(
                        "nanoid() takes no argument, or a length between {} and {}: nanoid(10)",
                        IdGenerator::MIN_NANOID_LENGTH,
                        IdGenerator::MAX_NANOID_LENGTH
                    )
                }),
            (_, None) => Ok(IdGenerator::Ulid),
            (_, Some(_)) => Err("ulid() takes no arguments".to_string()),
        };
        let generator = match generator {
            Ok(generator) => generator,
            Err(message) => {
                self.errors.push_back(SchemaError::Validation(
                    format!("{message} (field '{field_name}' in model '{model_name}')"),
                    span,
                ));
                return;
            }
        };

        let column_length = match field_type {
            FieldType::String => None,
            FieldType::Char { length } | FieldType::VarChar { length } => Some(*length),
            _ => {
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "{}() can only be used with String, Char or VarChar fields, but field '{}' in model '{}' has type {:?}",
                        func_name, field_name, model_name, field_type
                    ),
                    span,
                ));
                return;
            }
        };
        if let Some(length) = column_length
            && (length as usize) < generator.length()
        {
            self.errors.push_back(SchemaError::Validation(
                format!(
                    "Field '{}' in model '{}' is {} but its default generates {} characters",
                    field_name,
                    model_name,
                    field_type,
                    generator.length()
                ),
                span,
            ));
        }
    }

    /// `dbgenerated("sql")` becomes the column's `DEFAULT` as written, and a
    /// bare `dbgenerated()` leaves the value to the database (a trigger, say)
    /// without a `DEFAULT` of the schema's.
    fn validate_dbgenerated_default(
        &mut self,
        field_type: &FieldType,
        args: &[Expr],
        span: Span,
        field_name: &str,
        model_name: &str,
    ) {
        if let FieldType::UserType(type_name) = field_type
            && self.models.contains_key(type_name)
        {
            self.errors.push_back(SchemaError::Validation(
                format!(
                    "Relation field '{}' in model '{}' cannot use @default",
                    field_name, model_name
                ),
                span,
            ));
            return;
        }
        match args {
            [] => {}
            [Expr::Literal(Literal::String(sql, _))] if !sql.trim().is_empty() => {}
            _ => {
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "dbgenerated() takes the SQL expression of the column's DEFAULT as one string, as in dbgenerated(\"gen_random_uuid()\"), or nothing (field '{}' in model '{}')",
                        field_name, model_name
                    ),
                    span,
                ));
            }
        }
    }
}
