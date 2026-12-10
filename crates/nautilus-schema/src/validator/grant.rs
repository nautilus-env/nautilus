//! `@@grant`: PostgreSQL privileges of the roles the datasource's `roles`
//! lists.

use std::collections::HashSet;

use super::SchemaValidator;
use crate::ast::*;
use crate::error::SchemaError;
use crate::ir::DatabaseProvider;

impl SchemaValidator<'_> {
    /// Validate `@@grant`.
    ///
    /// A grant names roles the datasource's `roles` lists, since those are the
    /// roles whose privileges Nautilus owns; the other rules are the ones
    /// PostgreSQL enforces in `GRANT`.
    pub(super) fn validate_grants(&mut self) {
        let datasource = self.schema.datasource();
        let provider = datasource
            .and_then(|ds| ds.provider())
            .and_then(|p| p.parse::<DatabaseProvider>().ok());
        let managed_roles: Vec<String> = datasource
            .map(Self::datasource_roles_value)
            .unwrap_or_default();
        let declares_roles = datasource.is_some_and(|ds| ds.find_field("roles").is_some());
        let models: Vec<_> = self.schema.models().cloned().collect();

        for model in &models {
            let grants: Vec<&GrantAttribute> = model.grants().collect();
            if grants.is_empty() {
                continue;
            }

            if let Some(provider) = provider
                && provider != DatabaseProvider::Postgres
            {
                for grant in &grants {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "@@grant is not supported by provider '{}' (supported by: PostgreSQL)",
                            provider.as_str()
                        ),
                        grant.span,
                    ));
                }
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
                for grant in &grants {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "{} '{}' cannot declare @@grant: {}",
                            if model.is_view { "View" } else { "Model" },
                            model.name.value,
                            reason
                        ),
                        grant.span,
                    ));
                }
                continue;
            }

            if !declares_roles {
                for grant in &grants {
                    self.errors.push_back(SchemaError::Validation(
                        "@@grant needs the datasource to list the roles whose privileges \
                         Nautilus manages: add roles = [...] to the datasource block"
                            .to_string(),
                        grant.span,
                    ));
                }
                continue;
            }

            for grant in &grants {
                self.validate_grant(model, grant, &managed_roles);
            }
            self.warn_columns_covered_by_table_grants(model, &grants);
        }
    }

    fn validate_grant(&mut self, model: &ModelDecl, grant: &GrantAttribute, roles: &[String]) {
        for role in &grant.roles {
            if role.name.is_empty() {
                self.errors.push_back(SchemaError::Validation(
                    "A role name cannot be empty".to_string(),
                    role.span,
                ));
            } else if !roles.contains(&role.name) {
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "@@grant on model '{}' names role '{}', which the datasource's `roles` \
                         does not list. Add it there: Nautilus manages the privileges of the \
                         listed roles only",
                        model.name.value, role.name
                    ),
                    role.span,
                ));
            }
        }

        let mut seen = HashSet::new();
        for privilege in &grant.privileges {
            if !seen.insert(privilege.privilege) {
                self.warnings.push_back(SchemaError::Warning(
                    format!("@@grant lists {} twice", privilege.privilege),
                    privilege.span,
                ));
            }
        }
        if grant.privileges.len() > 1
            && let Some(all) = grant
                .privileges
                .iter()
                .find(|privilege| privilege.privilege == Privilege::All)
        {
            self.warnings.push_back(SchemaError::Warning(
                "@@grant lists All, which already includes the other privileges of the list"
                    .to_string(),
                all.span,
            ));
        }

        let Some(fields) = &grant.fields else {
            return;
        };
        for privilege in &grant.privileges {
            if !privilege.privilege.applies_to_columns() {
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "{} cannot be granted on columns: with `fields:` @@grant takes Select, \
                         Insert, Update, References or All",
                        privilege.privilege
                    ),
                    privilege.span,
                ));
            }
        }
        let mut seen = HashSet::new();
        for field in fields {
            match model.find_field(&field.value) {
                None => self.errors.push_back(SchemaError::Validation(
                    format!(
                        "@@grant references non-existent field '{}' in model '{}'",
                        field.value, model.name.value
                    ),
                    field.span,
                )),
                Some(decl) if matches!(&decl.field_type, FieldType::UserType(name) if self.models.contains_key(name)) =>
                {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "@@grant cannot name relation '{}.{}'; name its foreign-key fields instead",
                            model.name.value, field.value
                        ),
                        field.span,
                    ));
                }
                Some(_) => {
                    if !seen.insert(field.value.as_str()) {
                        self.warnings.push_back(SchemaError::Warning(
                            format!("@@grant lists field '{}' twice", field.value),
                            field.span,
                        ));
                    }
                }
            }
        }
    }

    /// Warn about a column privilege that a table privilege of the same role
    /// already gives: PostgreSQL keeps both, but the column one changes nothing.
    fn warn_columns_covered_by_table_grants(
        &mut self,
        model: &ModelDecl,
        grants: &[&GrantAttribute],
    ) {
        for grant in grants.iter().filter(|grant| grant.fields.is_some()) {
            for role in &grant.roles {
                let table: HashSet<Privilege> = grants
                    .iter()
                    .filter(|other| {
                        other.fields.is_none() && other.roles.iter().any(|r| r.name == role.name)
                    })
                    .flat_map(|other| other.privileges.iter().map(|p| p.privilege))
                    .collect();
                for privilege in &grant.privileges {
                    let covered = table.contains(&Privilege::All)
                        || table.contains(&privilege.privilege)
                        || (privilege.privilege == Privilege::All
                            && Privilege::COLUMN.iter().all(|p| table.contains(p)));
                    if covered {
                        self.warnings.push_back(SchemaError::Warning(
                            format!(
                                "Role '{}' already has {} on the whole table of model '{}': the \
                                 column grant changes nothing",
                                role.name, privilege.privilege, model.name.value
                            ),
                            privilege.span,
                        ));
                    }
                }
            }
        }
    }
}
