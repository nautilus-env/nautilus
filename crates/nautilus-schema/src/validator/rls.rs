//! `@@rls`: PostgreSQL row-level security of a table Nautilus manages.

use super::SchemaValidator;
use crate::ast::*;
use crate::error::SchemaError;
use crate::ir::DatabaseProvider;
use crate::span::Span;

impl SchemaValidator<'_> {
    /// Validate `@@rls`.
    ///
    /// Row-level security is a PostgreSQL table setting, so the attribute is
    /// rejected on other providers and on blocks whose table Nautilus never
    /// changes: a view, an `@@external` or an `@@ignore` model.
    pub(super) fn validate_row_level_security(&mut self) {
        let provider = self
            .schema
            .datasource()
            .and_then(|ds| ds.provider())
            .and_then(|p| p.parse::<DatabaseProvider>().ok());
        let models: Vec<_> = self.schema.models().cloned().collect();

        for model in &models {
            let declared: Vec<(bool, bool, Span)> = model
                .attributes
                .iter()
                .filter_map(|attr| match attr {
                    ModelAttribute::Rls {
                        enabled,
                        force,
                        span,
                    } => Some((*enabled, *force, *span)),
                    _ => None,
                })
                .collect();
            let Some(&(enabled, force, span)) = declared.first() else {
                continue;
            };

            for (_, _, duplicate) in &declared[1..] {
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "{} '{}' declares @@rls more than once",
                        capitalized_keyword(model),
                        model.name.value
                    ),
                    *duplicate,
                ));
            }

            if let Some(provider) = provider
                && provider != DatabaseProvider::Postgres
            {
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "@@rls is not supported by provider '{}' (supported by: PostgreSQL)",
                        provider.as_str()
                    ),
                    span,
                ));
                continue;
            }

            let unmanaged = if model.is_view {
                Some("Nautilus never manages a view")
            } else if model.is_external() {
                Some("it is @@external, so Nautilus never changes its table")
            } else if model.is_ignored() {
                Some("it is @@ignore, so Nautilus never changes its table")
            } else {
                None
            };
            if let Some(reason) = unmanaged {
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "{} '{}' cannot declare @@rls: {}",
                        capitalized_keyword(model),
                        model.name.value,
                        reason
                    ),
                    span,
                ));
                continue;
            }

            if !enabled && force {
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "@@rls(false, force: true) on model '{}' turns row-level security off, so \
                         `force:` has no effect. Write @@rls(false) or @@rls(force: true)",
                        model.name.value
                    ),
                    span,
                ));
            }
        }
    }
}

fn capitalized_keyword(model: &ModelDecl) -> &'static str {
    if model.is_view { "View" } else { "Model" }
}
