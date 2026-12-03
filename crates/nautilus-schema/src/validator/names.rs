use super::*;

impl SchemaValidator<'_> {
    pub(super) fn check_postgres_identifier_lengths(&mut self) {
        if self.schema.datasource().and_then(|ds| ds.provider()) != Some("postgresql") {
            return;
        }

        let mut check = |kind: &str, name: &str, span: Span| {
            if name.len() > 63 {
                self.errors.push_back(SchemaError::Validation(
                    format!("PostgreSQL {kind} name {name:?} exceeds the 63-byte identifier limit"),
                    span,
                ));
            }
        };

        for declaration in &self.schema.declarations {
            match declaration {
                Declaration::Model(model) if !model.is_ignored() => {
                    let kind = if model.is_view { "view" } else { "table" };
                    check(kind, model.table_name(), model.span);
                    for field in &model.fields {
                        if !field.is_ignored()
                            && !matches!(&field.field_type, FieldType::UserType(name) if self.models.contains_key(name))
                        {
                            check("column", field.column_name(), field.span);
                        }
                    }
                }
                Declaration::Enum(decl) => {
                    check("enum", &decl.name.value.to_lowercase(), decl.name.span);
                }
                Declaration::Type(decl) => {
                    check("composite type", &decl.db_type_name(), decl.span);
                    for field in &decl.fields {
                        check("composite field", field.column_name(), field.span);
                    }
                }
                _ => {}
            }
        }
    }

    pub(super) fn validate_enum_variants(&mut self) {
        for decl in self.schema.enums() {
            let mut logical_names = HashSet::new();
            let mut labels = HashSet::new();
            for variant in &decl.variants {
                let label = variant.db_name();
                let message = if !logical_names.insert(&variant.name.value) {
                    format!(
                        "Duplicate variant '{}' in enum '{}'",
                        variant.name.value, decl.name.value
                    )
                } else if !labels.insert(label) {
                    format!(
                        "Duplicate database label {label:?} in enum '{}'",
                        decl.name.value
                    )
                } else if label.contains('\0') {
                    format!(
                        "Database labels in enum '{}' cannot contain a NUL character",
                        decl.name.value
                    )
                } else {
                    continue;
                };
                self.errors
                    .push_back(SchemaError::Validation(message, variant.span));
            }
        }
    }

    pub(super) fn collect_names(&mut self) {
        for decl in &self.schema.declarations {
            let declared = match decl {
                Declaration::Model(model) => Some((&model.name, "model")),
                Declaration::Enum(enum_decl) => Some((&enum_decl.name, "enum")),
                Declaration::Type(type_decl) => Some((&type_decl.name, "type")),
                _ => None,
            };
            if let Some((name, kind)) = declared
                && FieldType::is_builtin_scalar_name(&name.value)
            {
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "'{}' is a built-in scalar type and cannot name a {}; rename the {}",
                        name.value, kind, kind
                    ),
                    name.span,
                ));
            }
            match decl {
                Declaration::Model(model) => {
                    let name = model.name.value.clone();
                    if let Some(existing_span) = self.models.get(&name) {
                        self.errors.push_back(SchemaError::Validation(
                            format!(
                                "Duplicate model name '{}' (first defined at {})",
                                name, existing_span
                            ),
                            model.name.span,
                        ));
                    } else if self
                        .enums
                        .get(&name)
                        .or(self.composite_types.get(&name))
                        .is_some()
                    {
                        self.errors.push_back(SchemaError::Validation(
                            format!("Name '{}' is already used by an enum or type", name),
                            model.name.span,
                        ));
                    } else {
                        self.models.insert(name, model.name.span);
                    }
                }
                Declaration::Enum(enum_decl) => {
                    let name = enum_decl.name.value.clone();
                    if let Some(existing_span) = self.enums.get(&name) {
                        self.errors.push_back(SchemaError::Validation(
                            format!(
                                "Duplicate enum name '{}' (first defined at {})",
                                name, existing_span
                            ),
                            enum_decl.name.span,
                        ));
                    } else if self
                        .models
                        .get(&name)
                        .or(self.composite_types.get(&name))
                        .is_some()
                    {
                        self.errors.push_back(SchemaError::Validation(
                            format!("Name '{}' is already used by a model or type", name),
                            enum_decl.name.span,
                        ));
                    } else {
                        self.enums.insert(name, enum_decl.name.span);
                    }
                }
                Declaration::Type(type_decl) => {
                    let name = type_decl.name.value.clone();
                    if let Some(existing_span) = self.composite_types.get(&name) {
                        self.errors.push_back(SchemaError::Validation(
                            format!(
                                "Duplicate type name '{}' (first defined at {})",
                                name, existing_span
                            ),
                            type_decl.name.span,
                        ));
                    } else if self.models.get(&name).or(self.enums.get(&name)).is_some() {
                        self.errors.push_back(SchemaError::Validation(
                            format!("Name '{}' is already used by a model or enum", name),
                            type_decl.name.span,
                        ));
                    } else {
                        self.composite_types.insert(name, type_decl.name.span);
                    }
                }
                _ => {}
            }
        }
    }

    pub(super) fn check_physical_name_collisions(&mut self) {
        let sqlite = self.schema.datasource().and_then(|ds| ds.provider()) == Some("sqlite");
        let lookup_key = |name: &str| {
            if sqlite {
                name.to_ascii_lowercase()
            } else {
                name.to_owned()
            }
        };
        // The key carries the owning schema, so `analytics.events` and
        // `public.events` are two tables rather than a collision.
        let mut table_names: HashMap<(Option<String>, String), (String, Span)> = HashMap::new();
        for decl in &self.schema.declarations {
            if let Declaration::Model(model) = decl {
                let table_name = model.table_name().to_string();
                let key = (
                    model.schema_name().map(str::to_string),
                    lookup_key(&table_name),
                );
                if let Some((existing_model, existing_span)) = table_names.get(&key) {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "Physical table name '{}' is used by both model '{}' and '{}' (first defined at {})",
                            table_name, model.name.value, existing_model, existing_span
                        ),
                        model.span,
                    ));
                } else {
                    table_names.insert(key, (model.name.value.clone(), model.span));
                }

                let mut column_names: HashMap<String, (String, Span)> = HashMap::new();
                for field in &model.fields {
                    let column_name = field.column_name().to_string();
                    if let Some((existing_field, existing_span)) = column_names.get(&column_name) {
                        self.errors.push_back(SchemaError::Validation(
                            format!(
                                "Physical column name '{}' in model '{}' is used by both field '{}' and '{}' (first defined at {})",
                                column_name, model.name.value, field.name.value, existing_field, existing_span
                            ),
                            field.span,
                        ));
                    } else {
                        column_names.insert(column_name, (field.name.value.clone(), field.span));
                    }
                }
            }
        }
    }
}
