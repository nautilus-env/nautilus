//! `@@trigger`: PostgreSQL triggers on a table.

use std::collections::HashSet;

use super::SchemaValidator;
use crate::ast::*;
use crate::error::SchemaError;
use crate::ir::DatabaseProvider;

impl SchemaValidator<'_> {
    /// Validate `@@trigger`: the rules PostgreSQL enforces in `CREATE
    /// TRIGGER`, plus the fields and the function it names.
    pub(super) fn validate_triggers(&mut self) {
        let provider = self
            .schema
            .datasource()
            .and_then(|ds| ds.provider())
            .and_then(|p| p.parse::<DatabaseProvider>().ok());
        let models: Vec<_> = self.schema.models().cloned().collect();

        for model in &models {
            let triggers: Vec<&TriggerAttribute> = model.triggers().collect();
            if triggers.is_empty() {
                continue;
            }

            if let Some(provider) = provider
                && provider != DatabaseProvider::Postgres
            {
                for trigger in &triggers {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "@@trigger is not supported by provider '{}' (supported by: PostgreSQL)",
                            provider.as_str()
                        ),
                        trigger.span,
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
                for trigger in &triggers {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "{} '{}' cannot declare @@trigger: {}",
                            if model.is_view { "View" } else { "Model" },
                            model.name.value,
                            reason
                        ),
                        trigger.span,
                    ));
                }
                continue;
            }

            let mut names = HashSet::new();
            for trigger in &triggers {
                self.validate_trigger(model, trigger);
                if !names.insert(trigger.name.as_str()) {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "Model '{}' declares the trigger \"{}\" more than once",
                            model.name.value, trigger.name
                        ),
                        trigger.name_span,
                    ));
                }
            }
        }
    }

    fn validate_trigger(&mut self, model: &ModelDecl, trigger: &TriggerAttribute) {
        let what = format!(
            "Trigger \"{}\" on model '{}'",
            trigger.name, model.name.value
        );
        if trigger.name.is_empty() {
            self.errors.push_back(SchemaError::Validation(
                "A trigger name cannot be empty".to_string(),
                trigger.name_span,
            ));
        } else if trigger.name.len() > 63 {
            self.errors.push_back(SchemaError::Validation(
                format!(
                    "PostgreSQL trigger name {:?} exceeds the 63-byte identifier limit",
                    trigger.name
                ),
                trigger.name_span,
            ));
        }

        let mut seen = HashSet::new();
        for name in &trigger.events {
            if !seen.insert(name.event) {
                self.warnings.push_back(SchemaError::Warning(
                    format!("@@trigger lists {} twice", name.event),
                    name.span,
                ));
            }
        }

        let level = trigger.level.unwrap_or_default();
        if level == TriggerLevel::Row
            && let Some(truncate) = trigger
                .events
                .iter()
                .find(|name| name.event == TriggerEvent::Truncate)
        {
            self.errors.push_back(SchemaError::Validation(
                format!(
                    "{what}: Truncate fires once per statement, so the trigger needs each: \
                     Statement"
                ),
                truncate.span,
            ));
        }

        if let Some(columns) = &trigger.columns {
            if !trigger.fires_on(TriggerEvent::Update) {
                let span = columns
                    .first()
                    .map(|first| first.span.merge(columns[columns.len() - 1].span))
                    .unwrap_or(trigger.span);
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "{what}: `of:` names the fields whose update fires the trigger, so it \
                         needs Update among the events"
                    ),
                    span,
                ));
            }
            let mut seen = HashSet::new();
            for field in columns {
                match model.find_field(&field.value) {
                    None => self.errors.push_back(SchemaError::Validation(
                        format!(
                            "@@trigger references non-existent field '{}' in model '{}'",
                            field.value, model.name.value
                        ),
                        field.span,
                    )),
                    Some(decl) if matches!(&decl.field_type, FieldType::UserType(name) if self.models.contains_key(name)) =>
                    {
                        self.errors.push_back(SchemaError::Validation(
                            format!(
                                "@@trigger cannot name relation '{}.{}'; name its foreign-key \
                                 fields instead",
                                model.name.value, field.value
                            ),
                            field.span,
                        ));
                    }
                    Some(_) => {
                        if !seen.insert(field.value.as_str()) {
                            self.warnings.push_back(SchemaError::Warning(
                                format!("@@trigger lists field '{}' twice", field.value),
                                field.span,
                            ));
                        }
                    }
                }
            }
        }

        if let Some(condition) = &trigger.condition
            && condition.value.trim().is_empty()
        {
            self.errors.push_back(SchemaError::Validation(
                format!("{what}: `when:` is empty"),
                condition.span,
            ));
        }

        match &trigger.function {
            TriggerFunctionRef::Declared(ident) => self.validate_trigger_function(ident),
            TriggerFunctionRef::External { name, span } => {
                let parts: Vec<&str> = name.split('.').collect();
                if parts.len() > 2 || parts.iter().any(|part| part.is_empty()) {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "{what}: `execute:` takes a function name as \"name\" or \
                             \"schema.name\", not {name:?}"
                        ),
                        *span,
                    ));
                }
            }
        }
    }

    /// The function an identifier in `execute:` names must be a trigger
    /// function the schema declares, and only one.
    fn validate_trigger_function(&mut self, ident: &Ident) {
        let named: Vec<&FunctionDecl> = self
            .schema
            .functions()
            .filter(|function| function.name.value == ident.value)
            .collect();
        let triggers: Vec<&&FunctionDecl> = named
            .iter()
            .filter(|function| function.is_trigger())
            .collect();
        match (named.is_empty(), triggers.len()) {
            (true, _) => self.errors.push_back(SchemaError::Validation(
                format!(
                    "@@trigger runs '{}', which the schema does not declare. Declare it with a \
                     `function {}() Trigger` block, or write a function the schema does not \
                     manage as a string: execute: \"schema.name\"",
                    ident.value, ident.value
                ),
                ident.span,
            )),
            (false, 0) => {
                let reason = if named
                    .iter()
                    .all(|function| function.kind == RoutineKind::Procedure)
                {
                    "it is a procedure"
                } else if named
                    .iter()
                    .any(|function| matches!(function.returns, Some(SignatureType::Trigger(_))))
                {
                    "it takes arguments"
                } else {
                    "it does not return Trigger"
                };
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "@@trigger cannot run '{}': {reason}. A trigger runs a function that \
                         returns Trigger and takes no arguments",
                        ident.value
                    ),
                    ident.span,
                ));
            }
            (false, 1) => {}
            (false, _) => self.errors.push_back(SchemaError::Validation(
                format!(
                    "@@trigger runs '{}', which more than one schema declares: name the one to \
                     run as a string, execute: \"schema.{}\"",
                    ident.value, ident.value
                ),
                ident.span,
            )),
        }
    }
}
