//! `@@external` models: tables another system owns, which managed models may
//! point foreign keys at.

use super::SchemaValidator;
use crate::ast::*;
use crate::error::SchemaError;

impl SchemaValidator<'_> {
    /// Validate `@@external`.
    ///
    /// Nautilus never creates, alters or drops an external table and never
    /// exposes it in a client, so anything that would only describe its DDL or
    /// how a client writes it is rejected rather than silently dropped. The
    /// same goes for a relation that would put a foreign key on the external
    /// table.
    pub(super) fn validate_external_models(&mut self) {
        let models: Vec<_> = self.schema.models().cloned().collect();
        for model in &models {
            let Some(span) = model.attributes.iter().find_map(|attr| match attr {
                ModelAttribute::External { span } => Some(*span),
                _ => None,
            }) else {
                continue;
            };

            if model.is_view {
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "View '{}' cannot declare @@external: Nautilus never manages a view",
                        model.name.value
                    ),
                    span,
                ));
                continue;
            }
            if model.is_ignored() {
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "Model '{}' cannot be both @@external and @@ignore",
                        model.name.value
                    ),
                    span,
                ));
                continue;
            }

            self.reject_external_ddl_attributes(model);
            self.reject_external_foreign_keys(model);
        }
    }

    fn reject_external_ddl_attributes(&mut self, model: &ModelDecl) {
        for attr in &model.attributes {
            let (label, span) = match attr {
                ModelAttribute::Index { span, .. } => ("@@index", *span),
                ModelAttribute::Check { span, .. } => ("@@check", *span),
                _ => continue,
            };
            self.errors.push_back(SchemaError::Validation(
                format!(
                    "Model '{}' cannot declare {}: it is @@external, so Nautilus never changes its table",
                    model.name.value, label
                ),
                span,
            ));
        }

        for field in &model.fields {
            for attr in &field.attributes {
                let (label, span) = match attr {
                    FieldAttribute::Default(_, span) => ("@default", *span),
                    FieldAttribute::UpdatedAt { span } => ("@updatedAt", *span),
                    FieldAttribute::Computed { span, .. } => ("@computed", *span),
                    FieldAttribute::Check { span, .. } => ("@check", *span),
                    FieldAttribute::Store { span, .. } => ("@store", *span),
                    FieldAttribute::Omit { span } => ("@omit", *span),
                    _ => continue,
                };
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "Field '{}' in model '{}' cannot declare {}: the model is @@external, so \
                         Nautilus never creates its table and no client writes it",
                        field.name.value, model.name.value, label
                    ),
                    span,
                ));
            }
        }
    }

    fn reject_external_foreign_keys(&mut self, model: &ModelDecl) {
        for field in &model.fields {
            for attr in &field.attributes {
                let FieldAttribute::Relation {
                    fields,
                    references,
                    span,
                    ..
                } = attr
                else {
                    continue;
                };
                if fields.is_none() && references.is_none() {
                    continue;
                }
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "Relation field '{}' in model '{}' cannot declare 'fields' or \
                         'references': the model is @@external, so its foreign keys are not \
                         Nautilus's. Declare the relation on the managed side only.",
                        field.name.value, model.name.value
                    ),
                    *span,
                ));
            }
        }
    }
}
