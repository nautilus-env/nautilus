//! The JSON `args` object of a read request parsed into [`QueryArgs`].
//!
//! Every key is read here and handed to the module that understands it —
//! `where` to the filter parser, `orderBy` to the ordering parser, `include`
//! and `select` to the projection parser — so an argument the engine does not
//! act on is refused instead of silently dropped.

use std::collections::{HashMap, HashSet};

use serde_json::Value as JsonValue;

use nautilus_core::{RelationCounts, Value, VectorMetric};
use nautilus_protocol::ProtocolError;
use nautilus_schema::ir::{ResolvedFieldType, ScalarType};

use super::context::SchemaContext;
use super::include::{parse_include, parse_omit, parse_select};
use super::ordering::{parse_int, parse_order_by, parse_take};
use super::types::{
    FieldTypeMap, FilterFieldType, OmitMap, QueryArgs, RelationMap, SourceSpec, VectorNearestQuery,
};
use super::validate::{
    ensure_nearest_supported, ensure_select_include_exclusive, ensure_select_omit_exclusive,
};
use super::where_filter::parse_where_filter;
use crate::conversion::{json_to_value, json_to_value_field};

/// Reject a key in an `args` object that the engine does not act on.
///
/// `args` is a free-form JSON value, so an unrecognised key — a typo, or the
/// Prisma spelling of an argument this protocol names differently — used to be
/// dropped in silence and the caller got a result that answered a different
/// question than the one they asked.
pub(crate) fn ensure_known_arg_keys(
    args: &serde_json::Map<String, JsonValue>,
    method: &str,
    allowed: &[&str],
) -> Result<(), ProtocolError> {
    let Some(unknown) = args.keys().find(|key| !allowed.contains(&key.as_str())) else {
        return Ok(());
    };
    let hint = allowed
        .iter()
        .find(|candidate| {
            unknown
                .trim_start_matches('_')
                .eq_ignore_ascii_case(candidate)
        })
        .map(|candidate| format!(" (did you mean '{}'?)", candidate))
        .unwrap_or_default();
    Err(ProtocolError::InvalidParams(format!(
        "unknown argument '{}' in {} args{}; supported arguments are: {}",
        unknown,
        method,
        hint,
        allowed.join(", ")
    )))
}

/// The `args` keys a read query accepts.
const FIND_ARG_KEYS: [&str; 11] = [
    "where", "orderBy", "take", "skip", "cursor", "include", "select", "omit", "distinct",
    "nearest", "source",
];

/// Parse the `source` argument of a read, when it has one.
pub(crate) fn parse_source(
    args: &serde_json::Map<String, JsonValue>,
) -> Result<Option<SourceSpec>, ProtocolError> {
    args.get("source")
        .map(|value| {
            serde_json::from_value(value.clone())
                .map(SourceSpec::Json)
                .map_err(|error| ProtocolError::InvalidParams(format!("source: {error}")))
        })
        .transpose()
}

impl QueryArgs {
    /// Parse with no relation or field-type context (backward-compatible).
    pub fn parse(args: Option<JsonValue>) -> Result<Self, ProtocolError> {
        Self::parse_with_context(
            args,
            &RelationMap::new(),
            &FieldTypeMap::new(),
            SchemaContext::none(),
        )
    }

    /// Parse without relation context but with field-type context.
    ///
    /// This compatibility entry point knows element types only. Handlers use
    /// the full model metadata through `parse_with_context` instead.
    pub fn parse_typed(
        args: Option<JsonValue>,
        field_types: &HashMap<String, ResolvedFieldType>,
    ) -> Result<Self, ProtocolError> {
        Self::parse_with_relations(args, &RelationMap::new(), field_types)
    }

    /// Parse with relation context so that `some` / `none` / `every` predicates
    /// and structured `include` objects can be understood.
    pub fn parse_with_relations(
        args: Option<JsonValue>,
        relations: &RelationMap,
        field_types: &HashMap<String, ResolvedFieldType>,
    ) -> Result<Self, ProtocolError> {
        let fields = field_types
            .iter()
            .map(|(name, field_type)| {
                (
                    name.clone(),
                    FilterFieldType {
                        field_type: field_type.clone(),
                        alias_for: None,
                        is_array: false,
                        stored_as_json: false,
                    },
                )
            })
            .collect();
        Self::parse_with_context(args, relations, &fields, SchemaContext::none())
    }

    /// Parse with relation context and full schema access so nested include
    /// payloads can reuse the child model's field mappings.
    pub(crate) fn parse_with_context(
        args: Option<JsonValue>,
        relations: &RelationMap,
        field_types: &FieldTypeMap,
        schema_context: SchemaContext<'_>,
    ) -> Result<Self, ProtocolError> {
        let args = match args {
            Some(JsonValue::Object(map)) => map,
            Some(_) => {
                return Err(ProtocolError::InvalidParams(
                    "args must be an object".to_string(),
                ));
            }
            None => {
                return Ok(QueryArgs {
                    filter: None,
                    order_by: vec![],
                    take: None,
                    skip: None,
                    include: HashMap::new(),
                    select: HashSet::new(),
                    omit: OmitMap::new(),
                    counts: RelationCounts::None,
                    cursor: None,
                    backward: false,
                    distinct: vec![],
                    nearest: None,
                    partition: None,
                    join: None,
                    source: None,
                });
            }
        };

        ensure_known_arg_keys(&args, "query", &FIND_ARG_KEYS)?;
        let source = parse_source(&args)?;

        let filter = if let Some(where_value) = args.get("where") {
            Some(parse_where_filter(
                where_value,
                relations,
                field_types,
                schema_context,
            )?)
        } else {
            None
        };

        let order_by = if let Some(order_value) = args.get("orderBy") {
            parse_order_by(order_value, Some(field_types), Some(relations))?
        } else {
            vec![]
        };

        let (take, backward) = if let Some(take_value) = args.get("take") {
            let take = parse_take(take_value, "take")?;
            (Some(take.abs()), take < 0)
        } else {
            (None, false)
        };

        let skip = match args.get("skip") {
            Some(skip_value) => Some(parse_int(skip_value, "skip")?).filter(|&skip| skip > 0),
            None => None,
        };

        let cursor = if let Some(cursor_value) = args.get("cursor") {
            let obj = cursor_value.as_object().ok_or_else(|| {
                ProtocolError::InvalidParams("cursor must be an object".to_string())
            })?;
            // Each value binds as the type of the key it names, as in `where`.
            let mut map = HashMap::new();
            for (k, v) in obj {
                let value = match field_types.get(k) {
                    Some(field) => json_to_value_field(v, &field.field_type)?,
                    None => json_to_value(v)?,
                };
                map.insert(k.clone(), value);
            }
            Some(map)
        } else {
            None
        };

        let includes = match args.get("include") {
            Some(include_value) => Some(parse_include(include_value, relations, schema_context)?),
            None => None,
        };
        let selection = match args.get("select") {
            Some(select_value) => Some(parse_select(
                select_value,
                field_types,
                relations,
                schema_context,
            )?),
            None => None,
        };

        let (include, include_counts) = match includes {
            Some(includes) => (includes.relations, includes.counts),
            None => (HashMap::new(), RelationCounts::None),
        };
        let (select, select_counts) = match selection {
            Some(selection) => (selection.fields, selection.counts),
            None => (HashSet::new(), RelationCounts::None),
        };
        ensure_select_include_exclusive(&select, &include, &include_counts)?;
        let omit = match args.get("omit") {
            Some(omit_value) => parse_omit(omit_value, field_types, relations, "omit")?,
            None => OmitMap::new(),
        };
        ensure_select_omit_exclusive(&select, &omit)?;
        let counts = if include_counts.is_none() {
            select_counts
        } else {
            include_counts
        };

        let distinct = if let Some(distinct_value) = args.get("distinct") {
            let arr = distinct_value.as_array().ok_or_else(|| {
                ProtocolError::InvalidParams(
                    "'distinct' must be an array of field names".to_string(),
                )
            })?;
            arr.iter()
                .map(|v| {
                    v.as_str()
                        .ok_or_else(|| {
                            ProtocolError::InvalidParams(
                                "each entry in 'distinct' must be a string field name".to_string(),
                            )
                        })
                        .map(str::to_string)
                })
                .collect::<Result<Vec<_>, _>>()?
        } else {
            vec![]
        };

        let nearest = if let Some(nearest_value) = args.get("nearest") {
            Some(parse_nearest_query(nearest_value, field_types)?)
        } else {
            None
        };

        for field in &distinct {
            super::validate::ensure_xml_comparable(field, field_types, "distinct")?;
        }

        ensure_nearest_supported(
            nearest.as_ref(),
            take,
            backward,
            cursor.is_some(),
            &distinct,
        )?;

        Ok(QueryArgs {
            filter,
            order_by,
            take,
            skip,
            include,
            select,
            omit,
            counts,
            cursor,
            backward,
            distinct,
            nearest,
            partition: None,
            join: None,
            source,
        })
    }
}

fn parse_nearest_query(
    value: &JsonValue,
    field_types: &FieldTypeMap,
) -> Result<VectorNearestQuery, ProtocolError> {
    let obj = value
        .as_object()
        .ok_or_else(|| ProtocolError::InvalidParams("'nearest' must be an object".to_string()))?;

    let field = obj
        .get("field")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| {
            ProtocolError::InvalidParams("'nearest.field' must be a string".to_string())
        })?
        .to_string();

    let field_type = field_types.get(&field).ok_or_else(|| {
        ProtocolError::InvalidParams(format!(
            "'nearest.field' references unknown field '{}'",
            field
        ))
    })?;

    let ResolvedFieldType::Scalar(ScalarType::Vector { .. }) = &field_type.field_type else {
        return Err(ProtocolError::InvalidParams(format!(
            "'nearest.field' must reference a Vector field, got '{}'",
            field
        )));
    };

    let query_json = obj
        .get("query")
        .ok_or_else(|| ProtocolError::InvalidParams("'nearest.query' is required".to_string()))?;
    let query = match json_to_value_field(query_json, &field_type.field_type)? {
        Value::Vector(values) => values,
        _ => {
            return Err(ProtocolError::InvalidParams(
                "'nearest.query' must be a vector".to_string(),
            ));
        }
    };

    let metric = match obj.get("metric").and_then(JsonValue::as_str) {
        Some("l2") => VectorMetric::L2,
        Some("innerProduct") => VectorMetric::InnerProduct,
        Some("cosine") => VectorMetric::Cosine,
        Some(other) => {
            return Err(ProtocolError::InvalidParams(format!(
                "Unsupported nearest metric '{}'; expected one of: l2, innerProduct, cosine",
                other
            )));
        }
        None => {
            return Err(ProtocolError::InvalidParams(
                "'nearest.metric' is required".to_string(),
            ));
        }
    };

    Ok(VectorNearestQuery {
        field,
        query,
        metric,
    })
}
