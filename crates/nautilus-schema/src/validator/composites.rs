use super::*;

impl SchemaValidator<'_> {
    pub(super) fn validate_composite_types(&mut self) {
        let types: Vec<_> = self.schema.types().cloned().collect();
        for type_decl in &types {
            self.validate_composite_type(type_decl);
        }
    }

    pub(super) fn validate_composite_type(&mut self, type_decl: &TypeDecl) {
        self.validate_composite_type_attributes(type_decl);

        let mut field_names: HashMap<String, Span> = HashMap::new();
        for field in &type_decl.fields {
            let name = &field.name.value;
            if field_names.contains_key(name) {
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "Duplicate field name '{}' in type '{}'",
                        name, type_decl.name.value
                    ),
                    field.name.span,
                ));
            } else {
                field_names.insert(name.clone(), field.name.span);
            }

            if let FieldType::UserType(type_name) = &field.field_type {
                if self.models.contains_key(type_name) {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "Field '{}' in type '{}' cannot have a model type '{}'. Composite type fields must be scalar, enum, or array of scalars/enums.",
                            name, type_decl.name.value, type_name
                        ),
                        field.span,
                    ));
                } else if self.composite_types.contains_key(type_name) {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "Field '{}' in type '{}' cannot reference another composite type '{}'. Nested composite types are not supported.",
                            name, type_decl.name.value, type_name
                        ),
                        field.span,
                    ));
                } else if !self.enums.contains_key(type_name) {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "Unknown type '{}' for field '{}' in type '{}'",
                            type_name, name, type_decl.name.value
                        ),
                        field.span,
                    ));
                }
            }

            self.validate_composite_field_attributes(field, type_decl);
        }
    }

    /// Composite types only support a `@@map("name")` type-level attribute.
    /// Any other `@@` attribute (`@@id`, `@@unique`, `@@index`, `@@check`) is
    /// rejected, as is a duplicate `@@map`.
    fn validate_composite_type_attributes(&mut self, type_decl: &TypeDecl) {
        let mut seen_map = false;
        for attr in &type_decl.attributes {
            match attr {
                ModelAttribute::Map(_) => {
                    if seen_map {
                        self.errors.push_back(SchemaError::Validation(
                            format!("Duplicate @@map on type '{}'", type_decl.name.value),
                            type_decl.name.span,
                        ));
                    }
                    seen_map = true;
                }
                ModelAttribute::Id(_) => self.errors.push_back(SchemaError::Validation(
                    format!(
                        "@@id is not allowed on a composite type (type '{}')",
                        type_decl.name.value
                    ),
                    type_decl.name.span,
                )),
                ModelAttribute::Unique(_) => self.errors.push_back(SchemaError::Validation(
                    format!(
                        "@@unique is not allowed on a composite type (type '{}')",
                        type_decl.name.value
                    ),
                    type_decl.name.span,
                )),
                ModelAttribute::Index { .. } => self.errors.push_back(SchemaError::Validation(
                    format!(
                        "@@index is not allowed on a composite type (type '{}')",
                        type_decl.name.value
                    ),
                    type_decl.name.span,
                )),
                ModelAttribute::Check { span, .. } => {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "@@check is not allowed on a composite type (type '{}')",
                            type_decl.name.value
                        ),
                        *span,
                    ))
                }
                ModelAttribute::Ignore { span } => self.errors.push_back(SchemaError::Validation(
                    format!(
                        "@@ignore is not allowed on a composite type (type '{}')",
                        type_decl.name.value
                    ),
                    *span,
                )),
                ModelAttribute::External { span } => {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "@@external is not allowed on a composite type (type '{}')",
                            type_decl.name.value
                        ),
                        *span,
                    ))
                }
                ModelAttribute::Rls { span, .. } => self.errors.push_back(SchemaError::Validation(
                    format!(
                        "@@rls is not allowed on a composite type (type '{}')",
                        type_decl.name.value
                    ),
                    *span,
                )),
                ModelAttribute::Policy(policy) => self.errors.push_back(SchemaError::Validation(
                    format!(
                        "@@policy is not allowed on a composite type (type '{}')",
                        type_decl.name.value
                    ),
                    policy.span,
                )),
                ModelAttribute::Grant(grant) => self.errors.push_back(SchemaError::Validation(
                    format!(
                        "@@grant is not allowed on a composite type (type '{}')",
                        type_decl.name.value
                    ),
                    grant.span,
                )),
                ModelAttribute::Trigger(trigger) => self.errors.push_back(SchemaError::Validation(
                    format!(
                        "@@trigger is not allowed on a composite type (type '{}')",
                        type_decl.name.value
                    ),
                    trigger.span,
                )),
                ModelAttribute::Schema { span, .. } => {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "@@schema is not allowed on a composite type (type '{}')",
                            type_decl.name.value
                        ),
                        *span,
                    ))
                }
            }
        }
    }

    fn validate_composite_field_attributes(&mut self, field: &FieldDecl, type_decl: &TypeDecl) {
        let name = &field.name.value;
        {
            for attr in &field.attributes {
                match attr {
                    FieldAttribute::Map(_) | FieldAttribute::Store { .. } => {}
                    FieldAttribute::Id => {
                        self.errors.push_back(SchemaError::Validation(
                            format!(
                                "@id is not allowed on fields inside a composite type (field '{}' in type '{}')",
                                name, type_decl.name.value
                            ),
                            field.span,
                        ));
                    }
                    FieldAttribute::Unique => {
                        self.errors.push_back(SchemaError::Validation(
                            format!(
                                "@unique is not allowed on fields inside a composite type (field '{}' in type '{}')",
                                name, type_decl.name.value
                            ),
                            field.span,
                        ));
                    }
                    FieldAttribute::Relation { .. } => {
                        self.errors.push_back(SchemaError::Validation(
                            format!(
                                "@relation is not allowed on fields inside a composite type (field '{}' in type '{}')",
                                name, type_decl.name.value
                            ),
                            field.span,
                        ));
                    }
                    FieldAttribute::Computed { .. } => {
                        self.errors.push_back(SchemaError::Validation(
                            format!(
                                "@computed is not allowed on fields inside a composite type (field '{}' in type '{}')",
                                name, type_decl.name.value
                            ),
                            field.span,
                        ));
                    }
                    FieldAttribute::Check { .. } => {
                        self.errors.push_back(SchemaError::Validation(
                            format!(
                                "@check is not allowed on fields inside a composite type (field '{}' in type '{}')",
                                name, type_decl.name.value
                            ),
                            field.span,
                        ));
                    }
                    FieldAttribute::Default(_, _) => {
                        self.errors.push_back(SchemaError::Validation(
                            format!(
                                "@default is not allowed on fields inside a composite type (field '{}' in type '{}')",
                                name, type_decl.name.value
                            ),
                            field.span,
                        ));
                    }
                    FieldAttribute::UpdatedAt { .. } => {
                        self.errors.push_back(SchemaError::Validation(
                            format!(
                                "@updatedAt is not allowed on fields inside a composite type (field '{}' in type '{}')",
                                name, type_decl.name.value
                            ),
                            field.span,
                        ));
                    }
                    FieldAttribute::Ignore { .. } => {
                        self.errors.push_back(SchemaError::Validation(
                            format!(
                                "@ignore is not allowed on fields inside a composite type (field '{}' in type '{}')",
                                name, type_decl.name.value
                            ),
                            field.span,
                        ));
                    }
                    FieldAttribute::Omit { .. } => {
                        self.errors.push_back(SchemaError::Validation(
                            format!(
                                "@omit is not allowed on fields inside a composite type (field '{}' in type '{}')",
                                name, type_decl.name.value
                            ),
                            field.span,
                        ));
                    }
                }
            }
        }
    }
}
