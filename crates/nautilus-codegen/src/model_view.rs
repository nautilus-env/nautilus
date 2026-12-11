//! Language-neutral view of a model, shared by every code generation backend.
//!
//! Each backend used to walk the IR on its own and rediscover the same
//! structural facts — which field is a primary key, which columns carry an
//! object value, which enums and composite types must be imported, how a
//! relation resolves to its foreign key columns. [`ModelView`] computes those
//! facts once, and the backends map them onto their own Tera contexts through
//! [`crate::backend::LanguageBackend`] for the language-specific type names.
//!
//! Everything here is deliberately free of type names, syntax, and formatting:
//! it answers *what* a model contains, never *how* a language spells it.

use heck::ToSnakeCase;
use nautilus_schema::ir::{
    DefaultValue, FieldIr, ManyToManyJoinIr, ModelIr, RelationIr, ResolvedFieldType, ScalarType,
    SchemaIr,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::extension_types::{ExtensionRegistry, ExtensionType};
use crate::type_helpers::{is_orderable_composite_field, is_orderable_model_field};

/// One scalar field of a model, with the classifications every backend needs.
pub(crate) struct FieldView<'a> {
    pub field: &'a FieldIr,
    pub input_name: &'a str,
    /// Position among the model's scalar fields, used for column indexing.
    pub index: usize,
    pub is_pk: bool,
    /// The extension type backing this field, when it comes from a PostgreSQL
    /// extension (pgvector, PostGIS, …).
    pub extension_type: Option<ExtensionType>,
    pub doc_comment: String,
}

impl FieldView<'_> {
    pub(crate) fn logical_name(&self) -> &str {
        &self.field.logical_name
    }

    pub(crate) fn snake_name(&self) -> String {
        self.field.logical_name.to_snake_case()
    }

    pub(crate) fn is_enum(&self) -> bool {
        matches!(self.field.field_type, ResolvedFieldType::Enum { .. })
    }

    /// `true` for a single (non-array) column whose value is a JSON-like
    /// object, which the clients must pass through unflattened.
    pub(crate) fn is_object_valued(&self) -> bool {
        !self.field.is_array
            && matches!(
                self.field.field_type,
                ResolvedFieldType::Scalar(
                    ScalarType::Json | ScalarType::Jsonb | ScalarType::Hstore
                )
            )
    }

    /// The scalar type when the field can take part in numeric aggregates
    /// (`_avg` / `_sum`), `None` otherwise.
    pub(crate) fn numeric_scalar(&self) -> Option<&ScalarType> {
        if self.field.is_array {
            return None;
        }
        match &self.field.field_type {
            ResolvedFieldType::Scalar(scalar) if scalar.is_numeric() => Some(scalar),
            _ => None,
        }
    }

    pub(crate) fn is_orderable(&self) -> bool {
        is_orderable_model_field(self.field)
    }

    /// XML has neither equality nor ordering in PostgreSQL, including arrays
    /// of XML, so it cannot be a grouping or distinct key.
    pub(crate) fn is_comparable(&self) -> bool {
        !matches!(
            self.field.field_type,
            ResolvedFieldType::Scalar(ScalarType::Xml)
        )
    }

    /// `true` for a single text column, whose filters can ignore case.
    pub(crate) fn folds_case(&self) -> bool {
        !self.field.is_array
            && matches!(&self.field.field_type, ResolvedFieldType::Scalar(scalar) if scalar.folds_case())
    }

    /// `true` for a list whose elements the list filters (`has`, `hasEvery`,
    /// `hasSome`) compare and `push` appends: a list of enums, or of a scalar
    /// of [`ScalarType::compares_list_elements`].
    pub(crate) fn takes_list_filters(&self) -> bool {
        self.field.is_array
            && match &self.field.field_type {
                ResolvedFieldType::Enum { .. } => true,
                ResolvedFieldType::Scalar(scalar) => scalar.compares_list_elements(),
                _ => false,
            }
    }

    /// `true` when the `_min` and `_max` inputs list the field: the fields the
    /// engine accepts in `min` and `max`.
    pub(crate) fn has_min_and_max(&self) -> bool {
        self.field.has_min_and_max()
    }

    pub(crate) fn is_generated_on_insert(&self) -> bool {
        is_generated_on_insert(self.field)
    }

    pub(crate) fn requires_create_value(&self) -> bool {
        self.field.is_required
            && self.field.default_value.is_none()
            && !self.field.is_updated_at
            && self.field.computed.is_none()
    }

    /// Arithmetic updates operate on a numeric value, never on an array.
    pub(crate) fn accepts_arithmetic(&self) -> bool {
        !self.field.is_array && self.numeric_scalar().is_some()
    }
}

/// A computed column, or a default function that fills the field on insert:
/// one the database evaluates, or an identifier the engine generates.
/// Backends decide whether their input API still exposes an override.
pub(crate) fn is_generated_on_insert(field: &FieldIr) -> bool {
    field.computed.is_some()
        || matches!(
            &field.default_value,
            Some(DefaultValue::Function(call)) if call.is_generated_default()
        )
}

/// One relation field of a model, resolved against the schema.
pub(crate) struct RelationView<'a> {
    pub field: &'a FieldIr,
    pub relation: &'a RelationIr,
    /// Position among the model's relation fields.
    pub index: usize,
    /// The target model, or `None` when the schema does not declare it.
    pub target: Option<&'a ModelIr>,
    /// Foreign key columns on the owning side, resolved through the inverse
    /// relation when this side declares none.
    pub fields: Vec<String>,
    pub references: Vec<String>,
    pub fields_db: Vec<String>,
    pub references_db: Vec<String>,
}

impl RelationView<'_> {
    /// The join table, when this relation is an implicit many-to-many.
    ///
    /// The two key columns are in `fields_db` and `references_db` like any
    /// other relation; what this adds is the table the links live in.
    pub(crate) fn join(&self) -> Option<&ManyToManyJoinIr> {
        self.relation.join.as_ref()
    }
}

impl<'a> RelationView<'a> {
    pub(crate) fn logical_name(&self) -> &str {
        &self.field.logical_name
    }

    pub(crate) fn snake_name(&self) -> String {
        self.field.logical_name.to_snake_case()
    }

    pub(crate) fn target_model_name(&self) -> &str {
        &self.relation.target_model
    }

    pub(crate) fn is_array(&self) -> bool {
        self.field.is_array
    }

    /// Whether this side of the relation declares the foreign-key columns.
    ///
    /// The owning side has to write the related row before its own, since the
    /// key it stores points at it; the inverse side is the other way round.
    pub(crate) fn is_owning(&self) -> bool {
        !self.relation.fields.is_empty()
    }

    /// The resolved target together with this view, for the backends that can
    /// only emit a relation whose target model exists.
    pub(crate) fn resolved_target(&self) -> Option<&'a ModelIr> {
        self.target
    }
}

/// A to-many relation of a model, which `_count` can count.
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct CountedRelation {
    /// The relation's name as the schema spells it, its key in `_count`.
    pub wire_name: String,
    /// The relation's name in snake_case.
    pub snake_name: String,
    /// The model of the relation's children.
    pub target_model: String,
    /// That model's name in snake_case.
    pub target_snake: String,
}

/// An order-by path that reaches into a composite type column.
pub(crate) struct DottedOrderBy {
    /// Logical name of the composite column.
    pub parent: String,
    /// Logical name of the orderable field inside the composite.
    pub child: String,
}

impl DottedOrderBy {
    /// The wire form the engine expects: `parent.child`.
    pub(crate) fn path(&self) -> String {
        format!("{}.{}", self.parent, self.child)
    }
}

/// A module of extension types a generated model file must import.
pub(crate) struct ExtensionImportView {
    pub module: String,
    pub types: Vec<String>,
    /// The `…Input` companion of every entry in `types`.
    pub input_types: Vec<String>,
}

/// Everything a backend needs to know about a model before it starts naming
/// types.
pub(crate) struct ModelView<'a> {
    pub model: &'a ModelIr,
    pub model_modules: HashMap<&'a str, String>,
    pub primary_key_fields: Vec<&'a str>,
    pub scalars: Vec<FieldView<'a>>,
    pub relations: Vec<RelationView<'a>>,
    pub enum_imports: Vec<String>,
    pub composite_type_imports: Vec<String>,
    pub relation_imports: Vec<String>,
    pub extension_imports: BTreeMap<String, BTreeSet<String>>,
    pub vector_field_names: Vec<String>,
    pub object_value_db_names: Vec<String>,
    /// Order-by paths that reach into composite type columns.
    pub dotted_order_by: Vec<DottedOrderBy>,
    /// The client members the schema's routines take: `functions`,
    /// `procedures`, when it has any.
    pub routine_namespaces: Vec<&'static str>,
    /// Whether a function the client calls returns the model's rows, so its
    /// reads take a `source`.
    pub has_sources: bool,
}

impl<'a> ModelView<'a> {
    pub(crate) fn new(
        model: &'a ModelIr,
        ir: &'a SchemaIr,
        extensions: &ExtensionRegistry,
    ) -> Self {
        let primary_key_fields = model.primary_key.fields();

        let mut enum_imports = BTreeSet::new();
        let mut composite_type_imports = BTreeSet::new();
        let mut extension_imports: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut vector_field_names = Vec::new();
        let mut object_value_db_names = Vec::new();
        let mut scalars = Vec::new();

        for (index, field) in model.scalar_fields().enumerate() {
            match &field.field_type {
                ResolvedFieldType::Enum { enum_name, .. } if ir.enums.contains_key(enum_name) => {
                    enum_imports.insert(enum_name.clone());
                }
                ResolvedFieldType::CompositeType { type_name, .. }
                    if ir.composite_types.contains_key(type_name) =>
                {
                    composite_type_imports.insert(type_name.clone());
                }
                _ => {}
            }

            let extension_type = extensions.type_for_field(field);
            if let Some(ty) = extension_type {
                extension_imports
                    .entry(ty.extension.to_string())
                    .or_default()
                    .insert(ty.type_name.to_string());
            }

            let view = FieldView {
                field,
                input_name: model.input_field_name(field),
                index,
                is_pk: primary_key_fields.contains(&field.logical_name.as_str()),
                extension_type,
                doc_comment: crate::schema_docs::field_modifier_doc(model, field),
            };

            if field.is_vector() {
                vector_field_names.push(field.logical_name.clone());
            }
            if view.is_object_valued() {
                object_value_db_names.push(view.input_name.to_string());
            }
            scalars.push(view);
        }

        let relations = build_relations(model, ir);
        let relation_imports: BTreeSet<String> = relations
            .iter()
            .map(|relation| relation.relation.target_model.clone())
            .filter(|target| *target != model.logical_name)
            .collect();

        Self {
            model,
            model_modules: crate::names::snake_model_names(ir.models.keys().map(String::as_str)),
            primary_key_fields,
            scalars,
            relations,
            enum_imports: enum_imports.into_iter().collect(),
            composite_type_imports: composite_type_imports.into_iter().collect(),
            relation_imports: relation_imports.into_iter().collect(),
            extension_imports,
            vector_field_names,
            object_value_db_names,
            dotted_order_by: dotted_order_by(model, ir),
            routine_namespaces: crate::routines::routine_namespaces(ir),
            has_sources: crate::routines::source_models(ir).contains(&model.logical_name),
        }
    }

    pub(crate) fn logical_name(&self) -> &str {
        &self.model.logical_name
    }

    pub(crate) fn snake_name(&self) -> String {
        self.module_name(self.logical_name())
    }

    pub(crate) fn module_name(&self, model: &str) -> String {
        self.model_modules
            .get(model)
            .cloned()
            .unwrap_or_else(|| model.to_snake_case())
    }

    pub(crate) fn db_name(&self) -> &str {
        &self.model.db_name
    }

    /// The relations whose target model exists in the schema.
    pub(crate) fn resolved_relations(
        &self,
    ) -> impl Iterator<Item = (&RelationView<'a>, &'a ModelIr)> {
        self.relations
            .iter()
            .filter_map(|relation| relation.resolved_target().map(|target| (relation, target)))
    }

    /// The to-many relations whose target model exists, in declaration
    /// order: the relations `_count` can count.
    pub(crate) fn counted_relations(&self) -> Vec<CountedRelation> {
        self.resolved_relations()
            .filter(|(relation, _)| relation.is_array())
            .map(|(relation, target)| CountedRelation {
                wire_name: relation.logical_name().to_string(),
                snake_name: relation.snake_name(),
                target_model: target.logical_name.clone(),
                target_snake: self.module_name(&target.logical_name),
            })
            .collect()
    }

    /// The extension type modules to import, sorted by module name.
    pub(crate) fn extension_import_views(&self) -> Vec<ExtensionImportView> {
        self.extension_imports
            .iter()
            .map(|(module, types)| {
                let types: Vec<String> = types.iter().cloned().collect();
                let input_types = types.iter().map(|name| format!("{name}Input")).collect();
                ExtensionImportView {
                    module: module.clone(),
                    types,
                    input_types,
                }
            })
            .collect()
    }
}

fn build_relations<'a>(model: &'a ModelIr, ir: &'a SchemaIr) -> Vec<RelationView<'a>> {
    model
        .relation_fields()
        .enumerate()
        .filter_map(|(index, field)| {
            let ResolvedFieldType::Relation(relation) = &field.field_type else {
                return None;
            };
            let target = ir.models.get(&relation.target_model);

            let (fields, references) = match (&relation.join, target) {
                (Some(join), _) => (
                    vec![join.self_reference.clone()],
                    vec![join.target_reference.clone()],
                ),
                (None, Some(target)) if relation.fields.is_empty() => {
                    resolve_inverse_relation_fields(
                        &model.logical_name,
                        relation.name.as_deref(),
                        target,
                    )
                }
                _ => (relation.fields.clone(), relation.references.clone()),
            };

            Some(RelationView {
                field,
                relation,
                index,
                target,
                fields_db: db_names_for(model, &fields),
                references_db: target
                    .map(|target| db_names_for(target, &references))
                    .unwrap_or_default(),
                fields,
                references,
            })
        })
        .collect()
}

/// The `(fields, references)` of the relation on `target_model` that points
/// back at `source_model_name`, swapped so they read from the source side.
///
/// A relation declared without `fields`/`references` is the inverse side; the
/// owning side carries the foreign key and is the only place to find it.
fn resolve_inverse_relation_fields(
    source_model_name: &str,
    relation_name: Option<&str>,
    target_model: &ModelIr,
) -> (Vec<String>, Vec<String>) {
    let inverse = target_model.relation_fields().find(|field| {
        let ResolvedFieldType::Relation(inverse) = &field.field_type else {
            return false;
        };
        inverse.target_model == source_model_name
            && match (relation_name, inverse.name.as_deref()) {
                (Some(expected), Some(actual)) => actual == expected,
                (None, None) => true,
                _ => false,
            }
    });

    let Some(inverse_field) = inverse else {
        return (vec![], vec![]);
    };
    let ResolvedFieldType::Relation(inverse) = &inverse_field.field_type else {
        return (vec![], vec![]);
    };

    (inverse.references.clone(), inverse.fields.clone())
}

/// Map logical field names onto the database column names of `model`.
pub(crate) fn db_names_for(model: &ModelIr, logical_names: &[String]) -> Vec<String> {
    logical_names
        .iter()
        .filter_map(|logical_name| {
            model
                .fields
                .iter()
                .find(|field| &field.logical_name == logical_name)
                .map(|field| field.db_name.clone())
        })
        .collect()
}

/// The order-by paths reaching the orderable fields of every non-array
/// composite type column.
fn dotted_order_by(model: &ModelIr, ir: &SchemaIr) -> Vec<DottedOrderBy> {
    let mut paths = Vec::new();
    for parent in model.scalar_fields().filter(|field| !field.is_array) {
        let ResolvedFieldType::CompositeType { type_name, .. } = &parent.field_type else {
            continue;
        };
        let Some(composite) = ir.composite_types.get(type_name) else {
            continue;
        };
        for nested in &composite.fields {
            if is_orderable_composite_field(nested) {
                paths.push(DottedOrderBy {
                    parent: parent.logical_name.clone(),
                    child: nested.logical_name.clone(),
                });
            }
        }
    }
    paths
}
