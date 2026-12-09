use super::*;

/// One `@relation` a model declares towards a given target, reduced to what
/// deciding a name clash needs.
struct RelationSlot {
    name: Option<String>,
    /// An array side that names no foreign key — one half of an implicit
    /// many-to-many.
    is_dangling_array: bool,
    /// The side that declares `fields` and `references`.
    is_owning: bool,
}

/// Whether two relation fields sharing a name are the two ends of a relation a
/// model has with itself.
///
/// Those are the one case where a repeated relation name inside one model is
/// correct rather than ambiguous: the name is what pairs the two fields, and
/// there is no other model to carry it. The ends are either the two arrays of a
/// many-to-many, or the owning side of a one-to-one or one-to-many and its
/// opposite field.
fn are_ends_of_a_self_relation(sharing: &[&RelationSlot], model: &ModelDecl, target: &str) -> bool {
    if sharing.len() != 2 || model.name.value != target {
        return false;
    }
    let many_to_many = sharing.iter().all(|slot| slot.is_dangling_array);
    let owning = sharing.iter().filter(|slot| slot.is_owning).count();
    many_to_many || owning == 1
}

fn foreign_key_types_match(local: &FieldDecl, referenced: &FieldDecl, mysql: bool) -> bool {
    use FieldType::Decimal;
    use FieldType::{BigInt, Char, Citext, Int, SmallInt, String, VarChar};

    if local.is_array() != referenced.is_array() {
        return false;
    }
    let types = (&local.field_type, &referenced.field_type);
    types.0 == types.1
        || matches!(
            types,
            (
                String | Char { .. } | VarChar { .. } | Citext,
                String | Char { .. } | VarChar { .. } | Citext
            )
        )
        || (!mysql
            && matches!(
                types,
                (Int | BigInt | SmallInt, Int | BigInt | SmallInt)
                    | (Decimal { .. }, Decimal { .. })
            ))
}

fn foreign_key_is_unique(model: &ModelDecl, fields: &[Ident]) -> bool {
    let key_uses = |name: &str| fields.iter().any(|field| field.value == name);
    model.fields.iter().any(|field| {
        key_uses(&field.name.value)
            && (field.find_attribute("id").is_some() || field.find_attribute("unique").is_some())
    }) || model.attributes.iter().any(|attr| match attr {
        ModelAttribute::Id(key) | ModelAttribute::Unique(key) => {
            !key.is_empty() && key.iter().all(|field| key_uses(&field.value))
        }
        _ => false,
    })
}

impl SchemaValidator<'_> {
    pub(super) fn validate_relations(&mut self) {
        let models: Vec<_> = self.schema.models().cloned().collect();
        for model in &models {
            self.validate_model_relations(model);
        }
    }

    pub(super) fn validate_model_relations(&mut self, model: &ModelDecl) {
        let mut relations_to_models: HashMap<String, Vec<RelationSlot>> = HashMap::new();
        let mysql = self.schema.datasource().and_then(|ds| ds.provider()) == Some("mysql");

        for field in &model.fields {
            for attr in &field.attributes {
                let FieldAttribute::Relation {
                    name,
                    fields,
                    references,
                    on_delete,
                    on_update,
                    ..
                } = attr
                else {
                    continue;
                };

                let target_model = match &field.field_type {
                    FieldType::UserType(name) => name,
                    _ => {
                        self.errors.push_back(SchemaError::Validation(
                            format!(
                                "Relation field '{}' must have a model type, not a scalar or enum",
                                field.name.value
                            ),
                            field.span,
                        ));
                        continue;
                    }
                };

                if !self.models.contains_key(target_model) {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "Relation field '{}' references unknown model '{}'",
                            field.name.value, target_model
                        ),
                        field.span,
                    ));
                    continue;
                }

                relations_to_models
                    .entry(target_model.clone())
                    .or_default()
                    .push(RelationSlot {
                        name: name.clone(),
                        is_dangling_array: field.is_array()
                            && fields.is_none()
                            && references.is_none(),
                        is_owning: fields.is_some() || references.is_some(),
                    });

                if field.is_array() {
                    if fields.is_some() || references.is_some() {
                        self.errors.push_back(SchemaError::Validation(
                            format!(
                                "Relation field '{}' is an array (back-reference) and must not specify 'fields' or 'references'. Move them to the opposite field on model '{}'",
                                field.name.value, target_model
                            ),
                            field.span,
                        ));
                    }
                    if on_delete.is_some() || on_update.is_some() {
                        self.errors.push_back(SchemaError::Validation(
                            format!(
                                "Relation field '{}' is an array (back-reference) and must not specify 'onDelete' or 'onUpdate'. Move them to the opposite field on model '{}'",
                                field.name.value, target_model
                            ),
                            field.span,
                        ));
                    }
                    continue;
                }

                let (Some(fk_fields), Some(ref_fields)) = (fields, references) else {
                    continue;
                };
                if mysql && [on_delete, on_update].contains(&&Some(ReferentialAction::SetDefault)) {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "Relation '{}' uses SetDefault, which MySQL InnoDB does not support",
                            field.name.value
                        ),
                        field.span,
                    ));
                }
                if fk_fields.len() != ref_fields.len() {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "Relation '{}' has {} fields but {} references (must be equal)",
                            field.name.value,
                            fk_fields.len(),
                            ref_fields.len()
                        ),
                        field.span,
                    ));
                    continue;
                }

                for fk_field in fk_fields {
                    if model.find_field(&fk_field.value).is_some() {
                        continue;
                    }

                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "Relation field '{}' references non-existent field '{}' in model '{}'",
                            field.name.value, fk_field.value, model.name.value
                        ),
                        fk_field.span,
                    ));
                }

                let Some(target_model_decl) = self
                    .schema
                    .models()
                    .find(|candidate| candidate.name.value == *target_model)
                    .cloned()
                else {
                    continue;
                };

                let mut all_reference_fields_exist = true;
                for ref_field in ref_fields {
                    if target_model_decl.find_field(&ref_field.value).is_some() {
                        continue;
                    }

                    all_reference_fields_exist = false;
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "Relation references non-existent field '{}' in model '{}'",
                            ref_field.value, target_model
                        ),
                        ref_field.span,
                    ));
                }
                if !all_reference_fields_exist {
                    continue;
                }

                for (fk, reference) in fk_fields.iter().zip(ref_fields) {
                    if let (Some(local), Some(referenced)) = (
                        model.find_field(&fk.value),
                        target_model_decl.find_field(&reference.value),
                    ) && !foreign_key_types_match(local, referenced, mysql)
                    {
                        self.errors.push_back(SchemaError::Validation(
                            format!(
                                "Foreign key '{}.{}' has type {}, incompatible with '{}.{}' of type {}",
                                model.name.value, fk.value, local.field_type,
                                target_model, reference.value, referenced.field_type
                            ),
                            fk.span,
                        ));
                    }
                }
                self.validate_referenced_fields_are_unique(
                    &target_model_decl,
                    ref_fields,
                    &field.name.value,
                    field.span,
                );
            }
        }

        for (target_model, slots) in relations_to_models {
            if slots.len() < 2 {
                continue;
            }

            let named_count = slots.iter().filter(|slot| slot.name.is_some()).count();
            if named_count < slots.len() {
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "Model '{}' has multiple relations to '{}' but not all have unique 'name' parameters",
                        model.name.value, target_model
                    ),
                    model.span,
                ));
                continue;
            }

            let mut by_name: HashMap<&str, Vec<&RelationSlot>> = HashMap::new();
            for slot in &slots {
                if let Some(name) = slot.name.as_deref() {
                    by_name.entry(name).or_default().push(slot);
                }
            }

            for (name, sharing) in by_name {
                if sharing.len() < 2 || are_ends_of_a_self_relation(&sharing, model, &target_model)
                {
                    continue;
                }
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "Duplicate relation name '{}' in model '{}' to model '{}'",
                        name, model.name.value, target_model
                    ),
                    model.span,
                ));
            }
        }
    }

    /// For every owning-side relation (non-array with `fields`+`references`),
    /// verify that the target model has a corresponding back-relation field of type
    /// `CurrentModel[]`.
    pub(super) fn validate_back_relations(&mut self) {
        let models: Vec<_> = self.schema.models().cloned().collect();

        for model in &models {
            let mut used_back_fields: HashMap<(String, String), String> = HashMap::new();

            for field in &model.fields {
                if field.is_array() {
                    continue;
                }

                for attr in &field.attributes {
                    let FieldAttribute::Relation {
                        name,
                        fields,
                        references,
                        ..
                    } = attr
                    else {
                        continue;
                    };

                    let (Some(foreign_keys), Some(_)) = (fields, references) else {
                        continue;
                    };

                    let FieldType::UserType(target_model_name) = &field.field_type else {
                        continue;
                    };

                    let Some(target_model_decl) = self
                        .schema
                        .models()
                        .find(|candidate| candidate.name.value == *target_model_name)
                        .cloned()
                    else {
                        continue;
                    };

                    let back_relation_candidates: Vec<&FieldDecl> = target_model_decl
                        .fields
                        .iter()
                        .filter(|candidate| {
                            Self::is_back_relation_candidate(candidate, &model.name.value)
                        })
                        .collect();

                    let matching_back_relations =
                        Self::matching_back_relations(&back_relation_candidates, name.as_deref());

                    if back_relation_candidates.is_empty() && target_model_decl.is_external() {
                        continue;
                    }

                    if matching_back_relations.is_empty() {
                        let message = if back_relation_candidates.is_empty() {
                            Self::missing_back_relation_message(
                                field,
                                &model.name.value,
                                target_model_name,
                                name.as_deref(),
                            )
                        } else if let Some(relation_name) = name.as_deref() {
                            format!(
                                "Relation field '{}' on model '{}' expects an opposite relation field on model '{}' with @relation(name: \"{}\").",
                                field.name.value,
                                model.name.value,
                                target_model_name,
                                relation_name
                            )
                        } else {
                            let candidate_names = back_relation_candidates
                                .iter()
                                .map(|candidate| format!("'{}'", candidate.name.value))
                                .collect::<Vec<_>>()
                                .join(", ");
                            format!(
                                "Relation field '{}' on model '{}' has multiple possible opposite relation fields on model '{}': {}. Use matching @relation(name: ...) to disambiguate.",
                                field.name.value,
                                model.name.value,
                                target_model_name,
                                candidate_names
                            )
                        };

                        self.errors
                            .push_back(SchemaError::Validation(message, field.span));
                        continue;
                    }

                    if matching_back_relations.len() > 1 {
                        let candidate_names = matching_back_relations
                            .iter()
                            .map(|candidate| format!("'{}'", candidate.name.value))
                            .collect::<Vec<_>>()
                            .join(", ");
                        self.errors.push_back(SchemaError::Validation(
                            format!(
                                "Relation field '{}' on model '{}' has multiple possible opposite relation fields on model '{}': {}. Use matching @relation(name: ...) to disambiguate.",
                                field.name.value, model.name.value, target_model_name, candidate_names
                            ),
                            field.span,
                        ));
                        continue;
                    }

                    let back_field = matching_back_relations[0];
                    if !back_field.is_array()
                        && !model.is_view
                        && !target_model_decl.is_view
                        && !model.is_ignored()
                        && !foreign_key_is_unique(model, foreign_keys)
                    {
                        self.errors.push_back(SchemaError::Validation(
                            format!(
                                "One-to-one relation '{}.{}' requires a unique constraint on its foreign-key fields",
                                model.name.value, field.name.value
                            ),
                            field.span,
                        ));
                    }
                    let back_field_key = (target_model_name.clone(), back_field.name.value.clone());
                    if let Some(existing_field) =
                        used_back_fields.insert(back_field_key, field.name.value.clone())
                    {
                        self.errors.push_back(SchemaError::Validation(
                            format!(
                                "Opposite relation field '{}' on model '{}' is already paired with relation field '{}' on model '{}', so it cannot also satisfy relation field '{}'. Add a distinct opposite relation field.",
                                back_field.name.value,
                                target_model_name,
                                existing_field,
                                model.name.value,
                                field.name.value,
                            ),
                            field.span,
                        ));
                    }
                }
            }
        }
    }

    pub(super) fn is_back_relation_candidate(field: &FieldDecl, current_model_name: &str) -> bool {
        matches!(&field.field_type, FieldType::UserType(name) if name == current_model_name)
            && !Self::relation_is_owning_side(field)
    }

    pub(super) fn relation_is_owning_side(field: &FieldDecl) -> bool {
        field.attributes.iter().any(|attr| {
            matches!(
                attr,
                FieldAttribute::Relation {
                    fields,
                    references,
                    ..
                } if fields.is_some() || references.is_some()
            )
        })
    }

    pub(super) fn relation_name(field: &FieldDecl) -> Option<&str> {
        field.attributes.iter().find_map(|attr| match attr {
            FieldAttribute::Relation { name, .. } => name.as_deref(),
            _ => None,
        })
    }

    pub(super) fn matching_back_relations<'a>(
        candidates: &[&'a FieldDecl],
        relation_name: Option<&str>,
    ) -> Vec<&'a FieldDecl> {
        if let Some(relation_name) = relation_name {
            let named_matches: Vec<&FieldDecl> = candidates
                .iter()
                .copied()
                .filter(|candidate| Self::relation_name(candidate) == Some(relation_name))
                .collect();
            if !named_matches.is_empty() {
                return named_matches;
            }

            if candidates.len() == 1 && Self::relation_name(candidates[0]).is_none() {
                return vec![candidates[0]];
            }

            return Vec::new();
        }

        let unnamed_matches: Vec<&FieldDecl> = candidates
            .iter()
            .copied()
            .filter(|candidate| Self::relation_name(candidate).is_none())
            .collect();
        if !unnamed_matches.is_empty() {
            return unnamed_matches;
        }

        if candidates.len() == 1 {
            return vec![candidates[0]];
        }

        Vec::new()
    }

    pub(super) fn missing_back_relation_message(
        field: &FieldDecl,
        model_name: &str,
        target_model_name: &str,
        relation_name: Option<&str>,
    ) -> String {
        if let Some(relation_name) = relation_name {
            format!(
                "Relation field '{}' on model '{}' is missing an opposite relation field on model '{}'. Add a '{}?' (one-to-one) or '{}[]' (one-to-many) field to model '{}' with @relation(name: \"{}\").",
                field.name.value,
                model_name,
                target_model_name,
                model_name,
                model_name,
                target_model_name,
                relation_name,
            )
        } else {
            format!(
                "Relation field '{}' on model '{}' is missing an opposite relation field on model '{}'. Add a '{}?' (one-to-one) or '{}[]' (one-to-many) field to model '{}'.",
                field.name.value,
                model_name,
                target_model_name,
                model_name,
                model_name,
                target_model_name,
            )
        }
    }

    pub(super) fn validate_referenced_field_is_unique(
        &mut self,
        target_model: &ModelDecl,
        field_name: &str,
        span: Span,
        relation_name: &str,
    ) {
        let is_pk = target_model.find_field(field_name).is_some_and(|field| {
            field
                .attributes
                .iter()
                .any(|attr| matches!(attr, FieldAttribute::Id))
        }) || target_model.attributes.iter().any(|attr| {
            matches!(attr, ModelAttribute::Id(fields) if fields.len() == 1 && fields[0].value == field_name)
        });
        if is_pk {
            return;
        }

        let is_unique = target_model.find_field(field_name).is_some_and(|field| {
            field
                .attributes
                .iter()
                .any(|attr| matches!(attr, FieldAttribute::Unique))
        }) || target_model.attributes.iter().any(|attr| {
            matches!(attr, ModelAttribute::Unique(fields) if fields.len() == 1 && fields[0].value == field_name)
        });
        if is_unique {
            return;
        }

        self.errors.push_back(SchemaError::Validation(
            format!(
                "Relation '{}' references field '{}' in model '{}', but it is not a primary key or unique field",
                relation_name, field_name, target_model.name.value
            ),
            span,
        ));
    }

    pub(super) fn validate_referenced_fields_are_unique(
        &mut self,
        target_model: &ModelDecl,
        ref_fields: &[Ident],
        relation_name: &str,
        relation_span: Span,
    ) {
        if ref_fields.len() == 1 {
            let ref_field = &ref_fields[0];
            self.validate_referenced_field_is_unique(
                target_model,
                &ref_field.value,
                ref_field.span,
                relation_name,
            );
            return;
        }

        let ref_names: Vec<&str> = ref_fields
            .iter()
            .map(|field| field.value.as_str())
            .collect();

        let matches_composite_pk = target_model.attributes.iter().any(|attr| match attr {
            ModelAttribute::Id(fields) => {
                fields.len() == ref_names.len()
                    && fields
                        .iter()
                        .map(|field| field.value.as_str())
                        .eq(ref_names.iter().copied())
            }
            _ => false,
        });

        let matches_composite_unique = target_model.attributes.iter().any(|attr| match attr {
            ModelAttribute::Unique(fields) => {
                fields.len() == ref_names.len()
                    && fields
                        .iter()
                        .map(|field| field.value.as_str())
                        .eq(ref_names.iter().copied())
            }
            _ => false,
        });

        if !matches_composite_pk && !matches_composite_unique {
            self.errors.push_back(SchemaError::Validation(
                format!(
                    "Relation '{}' references fields [{}] in model '{}', but they do not match a composite primary key or unique constraint",
                    relation_name,
                    ref_names.join(", "),
                    target_model.name.value
                ),
                relation_span,
            ));
        }
    }
}
