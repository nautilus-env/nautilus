//! The `include` and `select` arguments: which relations a read eager-loads,
//! which columns it projects and which relations it counts.

use std::collections::{HashMap, HashSet};

use serde_json::Value as JsonValue;

use nautilus_core::{Expr, RelationCount, RelationCounts};
use nautilus_protocol::ProtocolError;

use super::context::{NestedIncludeContext, SchemaContext, nested_include_context};
use super::ordering::{parse_int, parse_order_by, parse_take};
use super::types::{FieldTypeMap, IncludeNode, OmitMap, RelationMap};
use super::where_filter::{parse_where_filter, qualify_filter_columns};

/// The key of `include` and `select` that asks for relation counts, and the
/// column the counts come back in.
pub(crate) const RELATION_COUNT_KEY: &str = "_count";

/// The scalar fields a `select` projects and the relations it counts.
pub(super) struct Selection {
    pub(super) fields: HashSet<String>,
    pub(super) counts: RelationCounts,
}

/// Resolve a column alias once. Repeating the lookup on each projected
/// column could let `omit: false` expose a different field with the same name.
pub(super) fn projection_name<'a>(field: &'a str, field_types: &'a FieldTypeMap) -> &'a str {
    field_types
        .get(field)
        .and_then(|entry| entry.alias_for.as_deref())
        .unwrap_or(field)
}

pub(super) fn empty_selection() -> ProtocolError {
    ProtocolError::InvalidParams("select must enable at least one field".to_string())
}

pub(super) fn parse_select(
    select_value: &JsonValue,
    field_types: &FieldTypeMap,
    relations: &RelationMap,
    schema_context: SchemaContext<'_>,
) -> Result<Selection, ProtocolError> {
    let obj = select_value
        .as_object()
        .ok_or_else(|| ProtocolError::InvalidParams("select must be an object".to_string()))?;

    let mut fields = HashSet::new();
    let mut counts = RelationCounts::None;
    for (field, flag) in obj {
        if field == RELATION_COUNT_KEY {
            counts = parse_relation_counts(flag, relations, schema_context, "select._count")?;
            if !counts.is_none() {
                fields.insert(field.clone());
            }
            continue;
        }
        match flag {
            JsonValue::Bool(true) => {
                if !field_types.is_empty() && !field_types.contains_key(field) {
                    return Err(ProtocolError::InvalidParams(format!(
                        "select names unknown field '{}'",
                        field
                    )));
                }
                fields.insert(projection_name(field, field_types).to_owned());
            }
            JsonValue::Bool(false) => {}
            _ => {
                return Err(ProtocolError::InvalidParams(format!(
                    "select.{} must be true or false",
                    field
                )));
            }
        }
    }
    if fields.is_empty() {
        return Err(empty_selection());
    }
    Ok(Selection { fields, counts })
}

/// Parse an `omit` object (`path` names it, for messages): each key a scalar
/// field, `true` to leave it out of the result and `false` to bring back an
/// `@omit` one. A relation or an unknown name is refused here; a field of the
/// primary key is refused against the model, with
/// [`crate::metadata::ModelMetadata::ensure_omittable`].
pub(crate) fn parse_omit(
    value: &JsonValue,
    field_types: &FieldTypeMap,
    relations: &RelationMap,
    path: &str,
) -> Result<OmitMap, ProtocolError> {
    let obj = value.as_object().ok_or_else(|| {
        ProtocolError::InvalidParams(format!("{path} must be an object of field names"))
    })?;
    let mut omit = OmitMap::with_capacity(obj.len());
    for (field, flag) in obj {
        let JsonValue::Bool(flag) = flag else {
            return Err(ProtocolError::InvalidParams(format!(
                "{path}.{field} must be true or false"
            )));
        };
        if !field_types.is_empty() && !field_types.contains_key(field) {
            return Err(ProtocolError::InvalidParams(
                if relations.contains_key(field) || field == RELATION_COUNT_KEY {
                    format!(
                        "{path} names '{field}', which is not a scalar field: a relation is loaded only when include asks for it"
                    )
                } else {
                    format!("{path} names unknown field '{field}'")
                },
            ));
        }
        let name = projection_name(field, field_types);
        if omit
            .insert(name.to_owned(), *flag)
            .is_some_and(|old| old != *flag)
        {
            return Err(ProtocolError::InvalidParams(format!(
                "{path} gives conflicting values for '{name}'"
            )));
        }
    }
    Ok(omit)
}

/// The keys an `include` spec object accepts.
///
/// Anything else — a nested `select`, say — describes a feature the include
/// path does not implement, and silently dropping it hands the caller a result
/// that does not match what they asked for.
const INCLUDE_SPEC_KEYS: [&str; 6] = ["where", "include", "take", "skip", "orderBy", "omit"];

fn ensure_known_relation(
    field: &str,
    relations: &RelationMap,
    schema_context: SchemaContext<'_>,
) -> Result<(), ProtocolError> {
    if schema_context.models().is_none() || relations.contains_key(field) {
        return Ok(());
    }
    Err(ProtocolError::InvalidParams(format!(
        "include names unknown relation '{}'",
        field
    )))
}

fn insert_path(
    map: &mut HashMap<String, IncludeNode>,
    path: &str,
    relations: &RelationMap,
    schema_context: SchemaContext<'_>,
) -> Result<(), ProtocolError> {
    let (field, rest) = path
        .split_once('.')
        .map_or((path, None), |(field, rest)| (field, Some(rest)));
    if field.is_empty() {
        return Err(ProtocolError::InvalidParams(
            "include path has an empty relation name".into(),
        ));
    }
    ensure_known_relation(field, relations, schema_context)?;
    let entry = map
        .entry(field.to_string())
        .or_insert_with(IncludeNode::plain);
    if let Some(rest) = rest {
        let child = nested_include_context(field, relations, schema_context)?;
        let child_relations = child
            .as_ref()
            .map_or(relations, |ctx| ctx.relations.as_ref());
        insert_path(&mut entry.nested, rest, child_relations, schema_context)?;
    }
    Ok(())
}

/// The `where` of an include or a relation count, qualified with the child
/// table when the child model is known.
fn parse_child_filter(
    where_val: &JsonValue,
    child_ctx: Option<&NestedIncludeContext<'_>>,
    schema_context: SchemaContext<'_>,
) -> Result<Expr, ProtocolError> {
    match child_ctx {
        Some(child_ctx) => {
            let parsed = parse_where_filter(
                where_val,
                child_ctx.relations.as_ref(),
                child_ctx.field_types.as_ref(),
                schema_context,
            )?;
            Ok(qualify_filter_columns(
                parsed,
                child_ctx.target_table.as_ref(),
                child_ctx.logical_to_db.as_ref(),
            ))
        }
        None => parse_where_filter(
            where_val,
            &RelationMap::new(),
            &FieldTypeMap::new(),
            SchemaContext::none(),
        ),
    }
}

/// Parse the value of a `_count` key of `include` or `select` (`path` names
/// which, for messages): `true` counts every to-many relation, `false`
/// nothing, and `{"select": {...}}` the relations it names, each `true` or
/// `{"where": ...}` to count only the children the filter keeps.
fn parse_relation_counts(
    value: &JsonValue,
    relations: &RelationMap,
    schema_context: SchemaContext<'_>,
    path: &str,
) -> Result<RelationCounts, ProtocolError> {
    let spec = match value {
        JsonValue::Bool(true) => return Ok(RelationCounts::All),
        JsonValue::Bool(false) => return Ok(RelationCounts::None),
        JsonValue::Object(spec) => spec,
        _ => {
            return Err(ProtocolError::InvalidParams(format!(
                "{path} must be true, false or an object with 'select'"
            )));
        }
    };
    if let Some(unknown) = spec.keys().find(|key| key.as_str() != "select") {
        return Err(ProtocolError::InvalidParams(format!(
            "{path} does not support '{unknown}'; supported keys are: select"
        )));
    }
    let selected = spec
        .get("select")
        .and_then(JsonValue::as_object)
        .ok_or_else(|| {
            ProtocolError::InvalidParams(format!(
                "{path}.select must be an object naming the relations to count"
            ))
        })?;

    let mut counts = Vec::with_capacity(selected.len());
    for (relation, relation_spec) in selected {
        let where_val = match relation_spec {
            JsonValue::Bool(false) => continue,
            JsonValue::Bool(true) => None,
            JsonValue::Object(relation_spec) => {
                if let Some(unknown) = relation_spec.keys().find(|key| key.as_str() != "where") {
                    return Err(ProtocolError::InvalidParams(format!(
                        "{path}.select.{relation} does not support '{unknown}'; supported keys are: where"
                    )));
                }
                relation_spec.get("where")
            }
            _ => {
                return Err(ProtocolError::InvalidParams(format!(
                    "{path}.select.{relation} must be true, false or an object with 'where'"
                )));
            }
        };
        ensure_counted_relation(relation, relations, schema_context, path)?;
        let filter = match where_val {
            Some(where_val) => {
                let child_ctx = nested_include_context(relation, relations, schema_context)?;
                Some(parse_child_filter(
                    where_val,
                    child_ctx.as_ref(),
                    schema_context,
                )?)
            }
            None => None,
        };
        counts.push(RelationCount {
            relation: relation.clone(),
            where_: filter,
        });
    }
    Ok(if counts.is_empty() {
        RelationCounts::None
    } else {
        RelationCounts::Only(counts)
    })
}

/// Refuse a count of a relation the model does not have, or of one that holds
/// at most one row.
fn ensure_counted_relation(
    relation: &str,
    relations: &RelationMap,
    schema_context: SchemaContext<'_>,
    path: &str,
) -> Result<(), ProtocolError> {
    if schema_context.models().is_none() {
        return Ok(());
    }
    match relations.get(relation) {
        None => Err(ProtocolError::InvalidParams(format!(
            "{path} names unknown relation '{relation}'"
        ))),
        Some(info) if !info.is_array => Err(ProtocolError::InvalidParams(format!(
            "{path} counts to-many relations only, and '{relation}' holds at most one row"
        ))),
        Some(_) => Ok(()),
    }
}

/// The relations an `include` loads and the relations it counts.
pub(super) struct Includes {
    pub(super) relations: HashMap<String, IncludeNode>,
    pub(super) counts: RelationCounts,
}

pub(super) fn parse_include(
    include_value: &JsonValue,
    relations: &RelationMap,
    schema_context: SchemaContext<'_>,
) -> Result<Includes, ProtocolError> {
    if let Some(arr) = include_value.as_array() {
        let mut map = HashMap::new();
        for v in arr {
            let path = v.as_str().ok_or_else(|| {
                ProtocolError::InvalidParams("include array entries must be relation paths".into())
            })?;
            if path == "*" {
                for key in relations
                    .keys()
                    .filter(|k| crate::metadata::to_snake_case(k) == **k)
                {
                    map.entry(key.clone()).or_insert_with(IncludeNode::plain);
                }
                continue;
            }
            if path.split('.').count() > 64 {
                return Err(ProtocolError::InvalidParams(
                    "include path exceeds 64 relations".into(),
                ));
            }
            insert_path(&mut map, path, relations, schema_context)?;
        }
        return Ok(Includes {
            relations: map,
            counts: RelationCounts::None,
        });
    }

    let obj = include_value.as_object().ok_or_else(|| {
        ProtocolError::InvalidParams("include must be an object or array".to_string())
    })?;

    let mut result = HashMap::new();
    let mut counts = RelationCounts::None;
    for (field, spec) in obj {
        if field == RELATION_COUNT_KEY {
            counts = parse_relation_counts(spec, relations, schema_context, "include._count")?;
            continue;
        }
        if !matches!(spec, JsonValue::Bool(false)) {
            ensure_known_relation(field, relations, schema_context)?;
        }
        let node = match spec {
            JsonValue::Bool(true) => IncludeNode::plain(),
            JsonValue::Bool(false) => continue,
            JsonValue::Object(child_obj) => {
                if let Some(unknown) = child_obj
                    .keys()
                    .find(|key| !INCLUDE_SPEC_KEYS.contains(&key.as_str()))
                {
                    return Err(ProtocolError::InvalidParams(format!(
                        "include.{} does not support '{}'; supported keys are: {}",
                        field,
                        unknown,
                        INCLUDE_SPEC_KEYS.join(", ")
                    )));
                }
                let child_ctx = nested_include_context(field, relations, schema_context)?;
                let filter = match child_obj.get("where") {
                    Some(where_val) => Some(parse_child_filter(
                        where_val,
                        child_ctx.as_ref(),
                        schema_context,
                    )?),
                    None => None,
                };
                let nested = match child_obj.get("include") {
                    Some(inc_val) => match child_ctx.as_ref() {
                        Some(child_ctx) => {
                            parse_include(inc_val, child_ctx.relations.as_ref(), schema_context)?
                        }
                        None => parse_include(inc_val, &RelationMap::new(), SchemaContext::none())?,
                    },
                    None => Includes {
                        relations: HashMap::new(),
                        counts: RelationCounts::None,
                    },
                };
                let take = child_obj
                    .get("take")
                    .map(|value| parse_take(value, &format!("include.{field}.take")))
                    .transpose()?;
                let skip = child_obj
                    .get("skip")
                    .map(|value| parse_int(value, &format!("include.{field}.skip")))
                    .transpose()?;
                let order_by = if let Some(ob_val) = child_obj.get("orderBy") {
                    let child_field_types = child_ctx.as_ref().map(|ctx| ctx.field_types.as_ref());
                    let child_relations = child_ctx.as_ref().map(|ctx| ctx.relations.as_ref());
                    parse_order_by(ob_val, child_field_types, child_relations)?
                } else {
                    vec![]
                };
                let omit = match child_obj.get("omit") {
                    Some(omit_val) => {
                        let path = format!("include.{field}.omit");
                        let omit = parse_omit(
                            omit_val,
                            child_ctx
                                .as_ref()
                                .map_or(&FieldTypeMap::new(), |ctx| ctx.field_types.as_ref()),
                            child_ctx
                                .as_ref()
                                .map_or(&RelationMap::new(), |ctx| ctx.relations.as_ref()),
                            &path,
                        )?;
                        if let Some((_, target)) = schema_context
                            .state()
                            .zip(relations.get(field))
                            .and_then(|(state, relation)| {
                                state.related_model(&relation.target_logical_name)
                            })
                        {
                            target.ensure_omittable(&omit, &path)?;
                        }
                        omit
                    }
                    None => OmitMap::new(),
                };
                IncludeNode {
                    filter,
                    nested: nested.relations,
                    take,
                    skip,
                    order_by,
                    counts: nested.counts,
                    omit,
                }
            }
            _ => {
                return Err(ProtocolError::InvalidParams(format!(
                    "include.{} must be true or an object",
                    field
                )));
            }
        };
        result.insert(field.clone(), node);
    }
    Ok(Includes {
        relations: result,
        counts,
    })
}
