//! `@@policy`: PostgreSQL row-level security policies of a table.

use std::collections::HashSet;

use super::SchemaValidator;
use crate::ast::*;
use crate::error::SchemaError;
use crate::ir::{DatabaseProvider, PUBLIC_ROLE};

impl SchemaValidator<'_> {
    /// Validate `@@policy`.
    ///
    /// Policies belong to a model only together with `@@rls`, which makes the
    /// table's policies Nautilus's; the other rules are the ones PostgreSQL
    /// enforces in `CREATE POLICY`.
    pub(super) fn validate_policies(&mut self) {
        let provider = self
            .schema
            .datasource()
            .and_then(|ds| ds.provider())
            .and_then(|p| p.parse::<DatabaseProvider>().ok());
        let models: Vec<_> = self.schema.models().cloned().collect();

        for model in &models {
            let policies: Vec<&PolicyAttribute> = model.policies().collect();
            let Some(first) = policies.first() else {
                continue;
            };

            if let Some(provider) = provider
                && provider != DatabaseProvider::Postgres
            {
                for policy in &policies {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "@@policy is not supported by provider '{}' (supported by: PostgreSQL)",
                            provider.as_str()
                        ),
                        policy.span,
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
                for policy in &policies {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "{} '{}' cannot declare @@policy: {}",
                            if model.is_view { "View" } else { "Model" },
                            model.name.value,
                            reason
                        ),
                        policy.span,
                    ));
                }
                continue;
            }

            match model.row_level_security() {
                None => self.errors.push_back(SchemaError::Validation(
                    format!(
                        "Model '{}' declares @@policy without @@rls. Add @@rls: the policies of \
                         a table are managed only on a model that declares its row-level security",
                        model.name.value
                    ),
                    first.span,
                )),
                Some((false, _)) => self.warnings.push_back(SchemaError::Warning(
                    format!(
                        "Model '{}' has @@rls(false): its policies have no effect until \
                         row-level security is turned on",
                        model.name.value
                    ),
                    first.span,
                )),
                Some((true, _)) => {}
            }

            let mut names = HashSet::new();
            for policy in &policies {
                self.validate_policy(model, policy);
                if !names.insert(policy.name.as_str()) {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "Model '{}' declares the policy \"{}\" more than once",
                            model.name.value, policy.name
                        ),
                        policy.name_span,
                    ));
                }
            }
        }
    }

    fn validate_policy(&mut self, model: &ModelDecl, policy: &PolicyAttribute) {
        if policy.name.is_empty() {
            self.errors.push_back(SchemaError::Validation(
                "A policy name cannot be empty".to_string(),
                policy.name_span,
            ));
        } else if policy.name.len() > 63 {
            self.errors.push_back(SchemaError::Validation(
                format!(
                    "PostgreSQL policy name {:?} exceeds the 63-byte identifier limit",
                    policy.name
                ),
                policy.name_span,
            ));
        }

        let command = policy.command.unwrap_or_default();
        if let Some(using) = &policy.using
            && !command.accepts_using()
        {
            self.errors.push_back(SchemaError::Validation(
                format!(
                    "Policy \"{}\" on model '{}': a policy for Insert takes only `check:` \
                     (PostgreSQL has no USING expression for INSERT)",
                    policy.name, model.name.value
                ),
                using.span,
            ));
        }
        if let Some(check) = &policy.check
            && !command.accepts_check()
        {
            self.errors.push_back(SchemaError::Validation(
                format!(
                    "Policy \"{}\" on model '{}': a policy for {} takes only `using:` \
                     (PostgreSQL has no WITH CHECK expression for {})",
                    policy.name,
                    model.name.value,
                    command,
                    command.sql_keyword()
                ),
                check.span,
            ));
        }
        for (key, expr) in [("using", &policy.using), ("check", &policy.check)] {
            if let Some(expr) = expr
                && expr.sql.trim().is_empty()
            {
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "Policy \"{}\" on model '{}': `{key}:` is empty",
                        policy.name, model.name.value
                    ),
                    expr.span,
                ));
            }
        }

        let Some(roles) = &policy.roles else {
            return;
        };
        for role in roles {
            if role.name.is_empty() {
                self.errors.push_back(SchemaError::Validation(
                    "A role name cannot be empty".to_string(),
                    role.span,
                ));
            }
        }
        if roles.len() > 1
            && let Some(public) = roles.iter().find(|role| role.name == PUBLIC_ROLE)
        {
            self.warnings.push_back(SchemaError::Warning(
                format!(
                    "Policy \"{}\" on model '{}' names public, which is every role: \
                     PostgreSQL ignores the other roles of the list",
                    policy.name, model.name.value
                ),
                public.span,
            ));
        }
    }
}
