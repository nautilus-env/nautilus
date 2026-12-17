//! Schema validation and IR generation.
//!
//! This module implements multi-pass semantic validation and converts
//! the syntax AST into a validated intermediate representation (IR).

mod composites;
mod declarations;
mod defaults;
mod external;
mod fields;
mod functions;
mod grant;
mod index;
mod ir_builder;
mod jobs;
mod many_to_many;
mod models;
mod names;
mod policy;
mod relations;
mod rls;
mod trigger;
mod views;

pub use jobs::check_pg_cron_schedule;

use crate::ast::*;
use crate::error::{Result, SchemaError};
use crate::ir::*;
use crate::span::Span;
use std::collections::{HashMap, HashSet, VecDeque};

const KNOWN_DATASOURCE_FIELDS: &[&str] = &[
    "provider",
    "url",
    "direct_url",
    "extensions",
    "preserve_extensions",
    "schemas",
    "roles",
    "manage_functions",
    "manage_triggers",
    "manage_jobs",
    "manage_default_privileges",
];

/// Curated whitelist of PostgreSQL extensions that Nautilus knows about.
///
/// Names outside this list are still accepted (the DDL pipeline will emit
/// `CREATE EXTENSION IF NOT EXISTS <name>`), but a warning is surfaced so the
/// user can catch typos and be aware they are leaving the supported set.
pub(crate) const KNOWN_POSTGRES_EXTENSIONS: &[&str] = &[
    "btree_gin",
    "btree_gist",
    "citext",
    "hstore",
    "intarray",
    "ltree",
    "pg_cron",
    "pgcrypto",
    "pg_trgm",
    "postgis",
    "unaccent",
    "uuid-ossp",
    "vector",
];
const KNOWN_GENERATOR_FIELDS: &[&str] = &["provider", "output", "interface"];
const PYTHON_ONLY_GENERATOR_FIELDS: &[&str] = &["recursive_type_depth"];
const JAVA_ONLY_GENERATOR_FIELDS: &[&str] = &["package", "group_id", "artifact_id", "mode"];

/// Validates a schema AST and produces a validated IR.
///
/// This performs multi-pass validation:
/// 1. Collect all model and enum names, check for duplicates
/// 2. Validate model fields, types, and constraints
/// 3. Validate relations and foreign key integrity
/// 4. Validate default values and type compatibility
/// 5. Build the final IR
///
/// All validation errors are collected and returned together when possible.
pub fn validate_schema(schema: Schema) -> Result<SchemaIr> {
    validate_schema_ref_with_warnings(&schema).map(|(ir, _)| ir)
}

/// Validate a schema AST by reference, keeping the warnings of a valid schema.
/// The AST stays with the caller, which avoids a clone.
pub(crate) fn validate_schema_ref_with_warnings(
    schema: &Schema,
) -> Result<(SchemaIr, Vec<SchemaError>)> {
    let validator = SchemaValidator::new(schema);
    validator.validate()
}

/// Validate a schema AST by reference while collecting every diagnostic.
pub(crate) fn validate_all_ref(schema: &Schema) -> (Option<SchemaIr>, Vec<SchemaError>) {
    let validator = SchemaValidator::new(schema);
    validator.validate_collect_all()
}

struct SchemaValidator<'a> {
    schema: &'a Schema,
    errors: VecDeque<SchemaError>,
    warnings: VecDeque<SchemaError>,
    models: HashMap<String, Span>,
    enums: HashMap<String, Span>,
    composite_types: HashMap<String, Span>,
}

impl<'a> SchemaValidator<'a> {
    fn new(schema: &'a Schema) -> Self {
        Self {
            schema,
            errors: VecDeque::new(),
            warnings: VecDeque::new(),
            models: HashMap::new(),
            enums: HashMap::new(),
            composite_types: HashMap::new(),
        }
    }

    fn validate(mut self) -> Result<(SchemaIr, Vec<SchemaError>)> {
        self.run_validation_passes();

        if !self.errors.is_empty() {
            return Err(self.errors.pop_front().unwrap());
        }

        let warnings: Vec<SchemaError> = self.warnings.drain(..).collect();
        Ok((self.build_ir()?, warnings))
    }

    fn validate_collect_all(mut self) -> (Option<SchemaIr>, Vec<SchemaError>) {
        self.run_validation_passes();

        if !self.errors.is_empty() {
            let mut all: Vec<SchemaError> = self.errors.into_iter().collect();
            all.extend(self.warnings);
            return (None, all);
        }

        let warnings: Vec<SchemaError> = self.warnings.drain(..).collect();
        match self.build_ir() {
            Ok(ir) => (Some(ir), warnings),
            Err(e) => (None, vec![e]),
        }
    }

    fn run_validation_passes(&mut self) {
        self.collect_names();

        // Later passes require unambiguous names in the lookup maps.
        if !self.errors.is_empty() {
            return;
        }

        self.validate_datasources();
        self.validate_generators();
        self.validate_enum_variants();
        self.validate_composite_types();
        self.validate_models();
        self.validate_views();
        self.validate_external_models();
        self.validate_row_level_security();
        self.validate_policies();
        self.validate_grants();
        self.validate_functions();
        self.validate_triggers();
        self.validate_jobs();
        self.validate_relations();
        self.validate_back_relations();
        self.validate_defaults();
        self.validate_updated_at_fields();
        self.validate_computed_fields();
        self.validate_check_constraints();
        self.validate_ignored_declarations();
        self.validate_omitted_fields();
        self.check_physical_name_collisions();
        self.check_postgres_identifier_lengths();
        self.check_postgres_type_names();
    }
}
