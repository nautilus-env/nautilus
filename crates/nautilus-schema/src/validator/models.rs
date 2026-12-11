//! A `model` or `view` declaration: its primary key, the schema it belongs to,
//! the shape of its fields, and the rules an `@@ignore`d declaration has to
//! keep.

use super::*;

/// The key of `include` and `select` that asks for relation counts, which
/// come back under it in every row: a field cannot have this name.
const RESERVED_FIELD_NAME: &str = "_count";

impl SchemaValidator<'_> {
    pub(super) fn validate_models(&mut self) {
        let models: Vec<_> = self.schema.models().cloned().collect();
        for model in &models {
            self.validate_model(model);
            self.validate_model_schema(model);
        }
    }

    /// `@@schema("...")` must name one of the datasource's declared schemas,
    /// and in multi-schema mode every block must say which schema owns it.
    ///
    /// Requiring the attribute rather than defaulting to the first entry is
    /// deliberate: `search_path` decides where an unqualified name lands at
    /// runtime, so a silent default would let the diff and the query planner
    /// disagree about which table a model means.
    ///
    /// An `@@external` model may name any PostgreSQL schema, listed or not,
    /// since Nautilus only points foreign keys at its table.
    fn validate_model_schema(&mut self, model: &ModelDecl) {
        let declared: Vec<String> = self
            .schema
            .datasource()
            .map(Self::datasource_schemas_value)
            .unwrap_or_default();

        let attribute = model.attributes.iter().find_map(|attr| match attr {
            ModelAttribute::Schema { name, span } => Some((name.clone(), *span)),
            _ => None,
        });
        let external = model.is_external() && !model.is_view;

        match (attribute, declared.is_empty()) {
            (Some((_, span)), _)
                if external
                    && self.schema.datasource().and_then(|ds| ds.provider())
                        != Some("postgresql") =>
            {
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "@@schema on @@external model '{}' is only supported for the 'postgresql' provider",
                        model.name.value
                    ),
                    span,
                ))
            }
            (Some(_), _) if external => {}
            (Some((_, span)), true) => self.errors.push_back(SchemaError::Validation(
                format!(
                    "{} '{}' declares @@schema but the datasource has no 'schemas' list.                      Add `schemas = [...]` to the datasource block.",
                    model.keyword(),
                    model.name.value
                ),
                span,
            )),
            (Some((name, span)), false) if !declared.contains(&name) => {
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "Schema '{}' on {} '{}' is not declared in the datasource 'schemas' list ({})",
                        name,
                        model.keyword(),
                        model.name.value,
                        declared.join(", ")
                    ),
                    span,
                ))
            }
            (None, false) => self.errors.push_back(SchemaError::Validation(
                format!(
                    "{} '{}' must declare @@schema(\"...\") because the datasource lists \
                     multiple schemas ({})",
                    model.keyword(),
                    model.name.value,
                    declared.join(", ")
                ),
                model.name.span,
            )),
            _ => {}
        }
    }

    /// Every managed model must name its primary key.
    ///
    /// Inventing one from the first declared field gives the user a uniqueness
    /// constraint they never asked for, discovered only when a second row
    /// collides with it at runtime. A view is exempt: it names a relation the
    /// database owns, which need not have a key at all. An ignored or external
    /// model can also represent a table that exists without a key.
    fn validate_primary_key(&mut self, model: &ModelDecl) {
        let mut has_key = false;
        for field in &model.fields {
            for attr in &field.attributes {
                if matches!(attr, FieldAttribute::Id) {
                    self.validate_key_declaration(model, field.span, &mut has_key);
                    self.validate_key_field(field, field.name.span, "Primary key field");
                }
            }
        }
        for (index, attr) in model.attributes.iter().enumerate() {
            let ModelAttribute::Id(fields) = attr else {
                continue;
            };
            let span = model
                .attribute_spans
                .get(index)
                .copied()
                .unwrap_or(model.span);
            self.validate_key_declaration(model, span, &mut has_key);
            if fields.is_empty() {
                self.errors.push_back(SchemaError::Validation(
                    "@@id must name at least one field".to_string(),
                    span,
                ));
            }
            let mut seen = HashSet::new();
            for ident in fields {
                if !seen.insert(ident.value.as_str()) {
                    self.errors.push_back(SchemaError::Validation(
                        format!("@@id lists field '{}' more than once", ident.value),
                        ident.span,
                    ));
                    continue;
                }
                if let Some(field) = model.find_field(&ident.value) {
                    self.validate_key_field(field, ident.span, "Composite primary key field");
                } else {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "@@id references non-existent field '{}' in model '{}'",
                            ident.value, model.name.value
                        ),
                        ident.span,
                    ));
                }
            }
        }

        if !has_key && !model.is_view && !model.is_ignored() && !model.is_external() {
            self.errors.push_back(SchemaError::Validation(
                format!(
                    "{} '{}' has no primary key. Mark a field with @id, or declare @@id([...]) for a composite key.",
                    model.keyword(),
                    model.name.value
                ),
                model.name.span,
            ));
        }
    }

    fn validate_key_declaration(&mut self, model: &ModelDecl, span: Span, has_key: &mut bool) {
        if *has_key {
            self.errors.push_back(SchemaError::Validation(
                format!(
                    "{} '{}' can declare only one primary key using @id or @@id",
                    model.keyword(),
                    model.name.value
                ),
                span,
            ));
        }
        *has_key = true;
    }

    fn validate_key_field(&mut self, field: &FieldDecl, span: Span, label: &str) {
        let provider = self.schema.datasource().and_then(|ds| ds.provider());
        let reason = if field.is_optional() {
            "optional"
        } else if field.is_array() {
            "an array"
        } else if matches!(&field.field_type, FieldType::UserType(name) if self.models.contains_key(name))
        {
            "a relation"
        } else if provider == Some("mysql")
            && matches!(
                field.field_type,
                FieldType::Bytes | FieldType::Json | FieldType::Jsonb
            )
        {
            "a Bytes or JSON field on MySQL"
        } else if provider == Some("postgresql") && field.field_type == FieldType::Xml {
            "an Xml field on PostgreSQL"
        } else {
            return;
        };
        self.errors.push_back(SchemaError::Validation(
            format!("{label} '{}' cannot be {reason}", field.name.value),
            span,
        ));
    }

    pub(super) fn validate_model(&mut self, model: &ModelDecl) {
        self.validate_primary_key(model);

        let mut field_names = HashMap::new();
        for field in &model.fields {
            let name = &field.name.value;
            if field_names.contains_key(name) {
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "Duplicate field name '{}' in model '{}'",
                        name, model.name.value
                    ),
                    field.name.span,
                ));
            } else {
                field_names.insert(name.clone(), field.name.span);
            }
            if name == RESERVED_FIELD_NAME {
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "Field name '{}' in model '{}' is reserved: a read returns relation counts under it",
                        name, model.name.value
                    ),
                    field.name.span,
                ));
            }

            self.validate_field_type(field, &model.name.value);

            if let FieldType::Decimal { precision, scale } = field.field_type {
                if precision == 0 {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "Decimal precision must be greater than 0, got {}",
                            precision
                        ),
                        field.span,
                    ));
                }
                if scale > precision {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "Decimal scale ({}) cannot exceed precision ({})",
                            scale, precision
                        ),
                        field.span,
                    ));
                }
            }

            if let FieldType::Vector { dimension } = field.field_type {
                if dimension == 0 {
                    self.errors.push_back(SchemaError::Validation(
                        "Vector dimension must be greater than 0".to_string(),
                        field.span,
                    ));
                }
                if dimension > 16000 {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "Vector dimension ({}) exceeds pgvector's maximum of 16000",
                            dimension
                        ),
                        field.span,
                    ));
                }
                if field.is_array() {
                    self.errors.push_back(SchemaError::Validation(
                        "Vector[] fields are not supported; use a scalar Vector(n) field"
                            .to_string(),
                        field.span,
                    ));
                }
            }
        }

        let provider = self
            .schema
            .datasource()
            .and_then(|ds| ds.provider())
            .and_then(|p| p.parse::<DatabaseProvider>().ok());
        for field in &model.fields {
            if field.find_attribute("unique").is_some() {
                self.validate_indexed_field(model, &field.name, "@unique", provider);
            }
        }
        let mut index_names = Vec::new();
        for attr in &model.attributes {
            if let ModelAttribute::Unique(fields) = attr {
                for field in fields {
                    self.validate_indexed_field(model, field, "@@unique", provider);
                }
            }
            if let ModelAttribute::Index {
                fields,
                orders,
                map,
                index_type,
                opclass,
                m,
                ef_construction,
                lists,
                predicate,
                span,
                ..
            } = attr
            {
                for field_ident in fields {
                    self.validate_indexed_field(model, field_ident, "@@index", provider);
                }

                let indexed_field_type = fields
                    .first()
                    .and_then(|f| model.find_field(&f.value))
                    .map(|f| &f.field_type);

                let args = super::index::RawIndexArgs {
                    fields,
                    index_type: index_type.as_ref(),
                    opclass: opclass.as_ref(),
                    m: *m,
                    ef_construction: *ef_construction,
                    lists: *lists,
                    model_span: model.span,
                };

                let (kind, diagnostics) = super::index::build_index_kind(
                    &args,
                    provider,
                    indexed_field_type,
                    &model.name.value,
                );
                for diag in diagnostics {
                    self.errors.push_back(diag);
                }
                self.errors.extend(super::index::validate_index_orders(
                    orders,
                    index_type.as_ref(),
                    provider,
                ));
                index_names.push(super::index::IndexNameKey {
                    fields,
                    orders,
                    kind,
                    predicate: predicate.as_ref(),
                    has_map: map.is_some(),
                    span: *span,
                });

                if let Some(expr) = predicate {
                    let scalar_field_names = self.scalar_field_names(model);
                    for diag in super::index::validate_index_predicate(
                        expr,
                        *span,
                        provider,
                        &scalar_field_names,
                        &model.name.value,
                    ) {
                        self.errors.push_back(diag);
                    }
                }
            }
        }
        self.errors
            .extend(super::index::validate_index_name_collisions(
                &index_names,
                &model.name.value,
            ));
    }

    fn validate_indexed_field(
        &mut self,
        model: &ModelDecl,
        name: &Ident,
        attribute: &str,
        provider: Option<DatabaseProvider>,
    ) {
        let message = match model.find_field(&name.value) {
            None => format!(
                "{attribute} references non-existent field '{}' in model '{}'",
                name.value, model.name.value
            ),
            Some(field) if matches!(&field.field_type, FieldType::UserType(name) if self.models.contains_key(name)) =>
            {
                format!(
                    "{attribute} cannot index relation '{}.{}'; index its foreign-key columns instead",
                    model.name.value, name.value
                )
            }
            Some(field)
                if provider == Some(DatabaseProvider::Mysql)
                    && (field.is_array()
                        || matches!(
                            field.field_type,
                            FieldType::Bytes | FieldType::Json | FieldType::Jsonb
                        )) =>
            {
                format!(
                    "MySQL does not support {attribute} directly on field '{}.{}' of this type",
                    model.name.value, name.value
                )
            }
            Some(field)
                if provider == Some(DatabaseProvider::Postgres)
                    && field.field_type == FieldType::Xml =>
            {
                format!(
                    "PostgreSQL does not support {attribute} directly on Xml field '{}.{}'",
                    model.name.value, name.value
                )
            }
            Some(_) => return,
        };
        self.errors
            .push_back(SchemaError::Validation(message, name.span));
    }

    /// Logical names of every field on `model` that maps to a column, i.e.
    /// everything except relation fields.
    pub(super) fn scalar_field_names<'m>(&self, model: &'m ModelDecl) -> Vec<&'m str> {
        model
            .fields
            .iter()
            .filter(|f| {
                !matches!(&f.field_type, FieldType::UserType(name) if self.models.contains_key(name))
            })
            .map(|f| f.name.value.as_str())
            .collect()
    }
}

impl SchemaValidator<'_> {
    /// Validate `@ignore` / `@@ignore`.
    ///
    /// An ignored declaration is one Nautilus does not manage at all: it never
    /// reaches a generated client, and migrations neither create nor drop it.
    /// That only stays coherent as long as nothing Nautilus *does* manage
    /// depends on it, which is what this pass enforces.
    pub(super) fn validate_ignored_declarations(&mut self) {
        let models: Vec<_> = self.schema.models().cloned().collect();
        let ignored_models: HashSet<&str> = models
            .iter()
            .filter(|model| model.is_ignored())
            .map(|model| model.name.value.as_str())
            .collect();

        for model in &models {
            if model.is_ignored() || model.is_external() {
                continue;
            }
            self.reject_ignored_key_fields(model);
            self.require_ignored_model_for_unwritable_fields(model);
            self.reject_relations_into_ignored_models(model, &ignored_models);
        }
    }

    /// `@omit` leaves a column out of results, which only a scalar column that
    /// identifies no row can afford: a relation is never loaded unless asked
    /// for, the primary key is in every result, and an `@ignore`d column is not
    /// in the client at all.
    pub(super) fn validate_omitted_fields(&mut self) {
        let models: Vec<_> = self.schema.models().cloned().collect();
        for model in &models {
            let composite_key: HashSet<&str> = model
                .attributes
                .iter()
                .filter_map(|attr| match attr {
                    ModelAttribute::Id(fields) => Some(fields),
                    _ => None,
                })
                .flatten()
                .map(|field| field.value.as_str())
                .collect();
            for field in &model.fields {
                let Some(span) = field.omit_span() else {
                    continue;
                };
                let is_relation = field.has_relation_attribute()
                    || matches!(&field.field_type, FieldType::UserType(name) if self.models.contains_key(name));
                let reason = if is_relation {
                    "a relation is loaded only when include asks for it"
                } else if field
                    .attributes
                    .iter()
                    .any(|attr| matches!(attr, FieldAttribute::Id))
                    || composite_key.contains(field.name.value.as_str())
                {
                    "the primary key is part of every result"
                } else if field.is_ignored() {
                    "@ignore already leaves it out of the client"
                } else {
                    continue;
                };
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "Field '{}' in {} '{}' cannot be @omit: {}",
                        field.name.value,
                        model.keyword(),
                        model.name.value,
                        reason
                    ),
                    span,
                ));
            }
        }
    }

    /// An ignored column is not created by migrations, so nothing that becomes
    /// part of the table's shape may reference it.
    fn reject_ignored_key_fields(&mut self, model: &ModelDecl) {
        for field in model.fields.iter().filter(|f| f.is_ignored()) {
            if field
                .attributes
                .iter()
                .any(|attr| matches!(attr, FieldAttribute::Id | FieldAttribute::Unique))
            {
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "Field '{}' in model '{}' cannot combine @ignore with @id or @unique",
                        field.name.value, model.name.value
                    ),
                    field.span,
                ));
            }
        }

        let ignored: HashSet<&str> = model
            .fields
            .iter()
            .filter(|f| f.is_ignored())
            .map(|f| f.name.value.as_str())
            .collect();
        if ignored.is_empty() {
            return;
        }

        for attr in &model.attributes {
            let (label, fields) = match attr {
                ModelAttribute::Id(fields) => ("@@id", fields),
                ModelAttribute::Unique(fields) => ("@@unique", fields),
                ModelAttribute::Index { fields, .. } => ("@@index", fields),
                _ => continue,
            };
            for field_ident in fields {
                if ignored.contains(field_ident.value.as_str()) {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "{} references '{}' in model '{}', which is @ignore'd",
                            label, field_ident.value, model.name.value
                        ),
                        field_ident.span,
                    ));
                }
            }
        }
    }

    /// A required column with no default that Nautilus does not manage makes
    /// the whole model unwritable: every generated `create` would omit it and
    /// the database would reject the insert. The model has to be `@@ignore`d
    /// too, which is exactly what `db pull` emits for such a table.
    fn require_ignored_model_for_unwritable_fields(&mut self, model: &ModelDecl) {
        for field in model.fields.iter().filter(|f| f.is_ignored()) {
            if !field.is_required()
                || matches!(&field.field_type, FieldType::UserType(name) if self.models.contains_key(name))
            {
                continue;
            }
            let default = field.attributes.iter().find_map(|attr| match attr {
                FieldAttribute::Default(expr, _) => Some(expr),
                _ => None,
            });
            // The engine generates these, and it never sees an ignored field.
            if let Some(Expr::FunctionCall { name, .. }) = default
                && matches!(name.value.as_str(), "cuid" | "nanoid" | "ulid")
            {
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "Field '{}' in model '{}' is @ignore'd but required, and Nautilus never \
                         writes an ignored field, so its @default({}()) is never generated. Make \
                         it optional, give it a default the database computes, or add @@ignore \
                         to the model.",
                        field.name.value, model.name.value, name.value
                    ),
                    field.span,
                ));
                continue;
            }
            if default.is_some() {
                continue;
            }

            self.errors.push_back(SchemaError::Validation(
                format!(
                    "Field '{}' in model '{}' is @ignore'd but required and has no @default, so no \
                     row could ever be created. Give it a @default, make it optional, or add \
                     @@ignore to the model.",
                    field.name.value, model.name.value
                ),
                field.span,
            ));
        }
    }

    /// A relation into an ignored model would generate an `include` for a model
    /// the client does not have.
    fn reject_relations_into_ignored_models(
        &mut self,
        model: &ModelDecl,
        ignored_models: &HashSet<&str>,
    ) {
        for field in &model.fields {
            if field.is_ignored() {
                continue;
            }
            let FieldType::UserType(type_name) = &field.field_type else {
                continue;
            };
            if !ignored_models.contains(type_name.as_str()) {
                continue;
            }

            self.errors.push_back(SchemaError::Validation(
                format!(
                    "Field '{}' in model '{}' relates to '{}', which is @@ignore'd. Mark the field \
                     @ignore or drop @@ignore from '{}'.",
                    field.name.value, model.name.value, type_name, type_name
                ),
                field.span,
            ));
        }
    }
}
