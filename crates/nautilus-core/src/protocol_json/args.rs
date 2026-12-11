//! The read arguments of a request: the object that carries `where`, `orderBy`,
//! `take`, `skip`, `include`, `select`, `cursor`, `distinct`, `nearest` and
//! `source`.
//!
//! An argument that was never set is left out rather than written as null, and
//! an `include` entry is the same object one level down, so a nested relation
//! accepts the arguments the top level does. Relation counts go under the
//! `_count` key of `select` when the arguments project fields, and of
//! `include` otherwise.

use std::collections::HashMap;

use serde_json::{Map as JsonMap, Value as JsonValue};

use super::filters::expr_to_filter_json;
use crate::{
    FindManyArgs, FunctionSource, IncludeRelation, OrderBy, OrderDir, RelationCounts, Result,
    Value, VectorNearest,
};

/// The key of `include` and `select` that carries relation counts.
const RELATION_COUNT_KEY: &str = "_count";

/// Convert [`FindManyArgs`] into an object map matching the engine wire format.
pub fn find_many_args_to_protocol_object(
    args: &FindManyArgs,
) -> Result<JsonMap<String, JsonValue>> {
    let mut result = JsonMap::with_capacity(find_many_args_field_count(args));

    if let Some(where_) = &args.where_ {
        result.insert("where".to_string(), expr_to_filter_json(where_)?);
    }

    if !args.order_by.is_empty() {
        result.insert(
            "orderBy".to_string(),
            JsonValue::Array(order_by_list_to_json(&args.order_by)?),
        );
    }

    if let Some(take) = args.take {
        result.insert("take".to_string(), JsonValue::from(take));
    }

    if let Some(skip) = args.skip {
        result.insert("skip".to_string(), JsonValue::from(skip));
    }

    let counts = relation_counts_to_json(&args.count)?;
    let counts_in_select = !args.select.is_empty();
    if !args.include.is_empty() || (counts.is_some() && !counts_in_select) {
        let mut include = include_map_to_json_object(&args.include)?;
        if let Some(counts) = counts.clone().filter(|_| !counts_in_select) {
            include.insert(RELATION_COUNT_KEY.to_string(), counts);
        }
        result.insert("include".to_string(), JsonValue::Object(include));
    }

    if !args.select.is_empty() {
        let mut select = select_map_to_json_object(&args.select);
        if let Some(counts) = counts {
            select.insert(RELATION_COUNT_KEY.to_string(), counts);
        }
        result.insert("select".to_string(), JsonValue::Object(select));
    }

    if let Some(cursor) = &args.cursor {
        result.insert(
            "cursor".to_string(),
            JsonValue::Object(cursor_map_to_json_object(cursor)),
        );
    }

    if !args.distinct.is_empty() {
        result.insert(
            "distinct".to_string(),
            JsonValue::Array(distinct_fields_to_json(&args.distinct)),
        );
    }

    if let Some(nearest) = &args.nearest {
        result.insert("nearest".to_string(), nearest_to_json(nearest));
    }

    if let Some(source) = &args.source {
        result.insert(
            "source".to_string(),
            function_source_to_protocol_json(source),
        );
    }

    Ok(result)
}

/// Convert [`FindManyArgs`] into the same JSON payload shape used by thin clients.
///
/// This helper is intentionally conservative: if it encounters an expression
/// that cannot yet be represented in the engine wire format, it returns
/// [`Error::InvalidQuery`](crate::Error::InvalidQuery) so callers can decide
/// whether to fail or to fall back to a local execution path.
pub fn find_many_args_to_protocol_json(args: &FindManyArgs) -> Result<JsonValue> {
    Ok(JsonValue::Object(find_many_args_to_protocol_object(args)?))
}

fn find_many_args_field_count(args: &FindManyArgs) -> usize {
    let mut count = 0;
    if args.where_.is_some() {
        count += 1;
    }
    if !args.order_by.is_empty() {
        count += 1;
    }
    if args.take.is_some() {
        count += 1;
    }
    if args.skip.is_some() {
        count += 1;
    }
    if !args.include.is_empty() || !args.count.is_none() {
        count += 1;
    }
    if !args.select.is_empty() {
        count += 1;
    }
    if args.cursor.is_some() {
        count += 1;
    }
    if !args.distinct.is_empty() {
        count += 1;
    }
    if args.nearest.is_some() {
        count += 1;
    }
    if args.source.is_some() {
        count += 1;
    }
    count
}

/// The `source` argument of a read: the function's schema and name, the types
/// of all its parameters, which name the overload, and the arguments passed.
pub fn function_source_to_protocol_json(source: &FunctionSource) -> JsonValue {
    let mut result = JsonMap::with_capacity(4);
    if let Some(schema) = &source.schema {
        result.insert("schema".to_string(), JsonValue::String(schema.clone()));
    }
    result.insert("name".to_string(), JsonValue::String(source.name.clone()));
    result.insert(
        "argTypes".to_string(),
        source
            .arg_types()
            .map(|ty| JsonValue::String(ty.to_string()))
            .collect(),
    );
    result.insert(
        "args".to_string(),
        JsonValue::Object(
            source
                .args
                .iter()
                .map(|(name, value)| (name.clone(), value.to_json_plain()))
                .collect(),
        ),
    );
    JsonValue::Object(result)
}

fn include_relation_field_count(include: &IncludeRelation) -> usize {
    let mut count = 0;
    if include.where_.is_some() {
        count += 1;
    }
    if !include.order_by.is_empty() {
        count += 1;
    }
    if include.take.is_some() {
        count += 1;
    }
    if include.skip.is_some() {
        count += 1;
    }
    if !include.include.is_empty() || !include.count.is_none() {
        count += 1;
    }
    count
}

fn order_by_list_to_json(order_by: &[OrderBy]) -> Result<Vec<JsonValue>> {
    let mut result = Vec::with_capacity(order_by.len());
    for order in order_by {
        result.push(order_by_to_json(order)?);
    }
    Ok(result)
}

fn select_map_to_json_object(select: &HashMap<String, bool>) -> JsonMap<String, JsonValue> {
    let mut result = JsonMap::with_capacity(select.len());
    for (field, enabled) in select {
        result.insert(field.clone(), JsonValue::Bool(*enabled));
    }
    result
}

fn cursor_map_to_json_object(cursor: &HashMap<String, Value>) -> JsonMap<String, JsonValue> {
    let mut result = JsonMap::with_capacity(cursor.len());
    for (field, value) in cursor {
        result.insert(field.clone(), value.to_json_plain());
    }
    result
}

fn distinct_fields_to_json(distinct: &[String]) -> Vec<JsonValue> {
    let mut result = Vec::with_capacity(distinct.len());
    for field in distinct {
        result.push(JsonValue::String(field.clone()));
    }
    result
}

fn include_map_to_json_object(
    include: &HashMap<String, IncludeRelation>,
) -> Result<JsonMap<String, JsonValue>> {
    let mut result = JsonMap::with_capacity(include.len());
    for (field, relation) in include {
        result.insert(
            field.clone(),
            JsonValue::Object(include_relation_to_json_object(relation)?),
        );
    }
    Ok(result)
}

fn include_relation_to_json_object(
    include: &IncludeRelation,
) -> Result<JsonMap<String, JsonValue>> {
    let mut result = JsonMap::with_capacity(include_relation_field_count(include));

    if let Some(where_) = &include.where_ {
        result.insert("where".to_string(), expr_to_filter_json(where_)?);
    }

    if !include.order_by.is_empty() {
        result.insert(
            "orderBy".to_string(),
            JsonValue::Array(order_by_list_to_json(&include.order_by)?),
        );
    }

    if let Some(take) = include.take {
        result.insert("take".to_string(), JsonValue::from(take));
    }

    if let Some(skip) = include.skip {
        result.insert("skip".to_string(), JsonValue::from(skip));
    }

    let counts = relation_counts_to_json(&include.count)?;
    if !include.include.is_empty() || counts.is_some() {
        let mut nested = include_map_to_json_object(&include.include)?;
        if let Some(counts) = counts {
            nested.insert(RELATION_COUNT_KEY.to_string(), counts);
        }
        result.insert("include".to_string(), JsonValue::Object(nested));
    }

    Ok(result)
}

/// The `_count` value of [`RelationCounts`], `None` when nothing is counted.
fn relation_counts_to_json(counts: &RelationCounts) -> Result<Option<JsonValue>> {
    let counted = match counts {
        RelationCounts::None => return Ok(None),
        RelationCounts::All => return Ok(Some(JsonValue::Bool(true))),
        RelationCounts::Only(counted) => counted,
    };
    let mut select = JsonMap::with_capacity(counted.len());
    for count in counted {
        let spec = match &count.where_ {
            Some(filter) => {
                let mut spec = JsonMap::with_capacity(1);
                spec.insert("where".to_string(), expr_to_filter_json(filter)?);
                JsonValue::Object(spec)
            }
            None => JsonValue::Bool(true),
        };
        select.insert(count.relation.clone(), spec);
    }
    let mut result = JsonMap::with_capacity(1);
    result.insert("select".to_string(), JsonValue::Object(select));
    Ok(Some(JsonValue::Object(result)))
}

fn order_by_to_json(order: &OrderBy) -> Result<JsonValue> {
    let direction = JsonValue::String(match order.direction {
        OrderDir::Asc => "asc".to_string(),
        OrderDir::Desc => "desc".to_string(),
    });
    let mut result = JsonMap::new();
    match order.counted_relation() {
        Some(relation) => {
            let mut count = JsonMap::with_capacity(1);
            count.insert(RELATION_COUNT_KEY.to_string(), direction);
            result.insert(relation.to_string(), JsonValue::Object(count));
        }
        None => {
            result.insert(order.column.name().to_string(), direction);
        }
    }
    Ok(JsonValue::Object(result))
}

fn nearest_to_json(nearest: &VectorNearest) -> JsonValue {
    let mut result = JsonMap::with_capacity(3);
    result.insert(
        "field".to_string(),
        JsonValue::String(nearest.field.clone()),
    );
    result.insert(
        "query".to_string(),
        JsonValue::Array(
            nearest
                .query
                .iter()
                .map(|value| JsonValue::from(*value as f64))
                .collect(),
        ),
    );
    result.insert(
        "metric".to_string(),
        JsonValue::String(nearest.metric.as_str().to_string()),
    );
    JsonValue::Object(result)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use serde_json::json;

    use super::*;
    use crate::{Column, Expr, RelationCount, VectorMetric};

    #[test]
    fn find_many_args_serializes_supported_filters_and_includes() {
        let args = FindManyArgs {
            where_: Some(
                Column::<String>::new("Entry", "slug")
                    .contains("rust-entry-")
                    .and(Expr::qualified_column("Entry", "id").gt(Expr::param(2))),
            ),
            order_by: vec![
                Column::<i32>::new("Entry", "id").asc(),
                Column::<String>::new("Entry", "slug").desc(),
            ],
            take: Some(2),
            skip: Some(1),
            include: HashMap::from([(
                "author".to_string(),
                IncludeRelation::with_filter(
                    Column::<String>::new("User", "email").eq("a@example.com"),
                )
                .with_order_by(Column::<i32>::new("User", "id").desc())
                .with_take(1)
                .with_include("posts", IncludeRelation::plain()),
            )]),
            select: HashMap::from([("id".to_string(), true), ("slug".to_string(), true)]),
            count: RelationCounts::None,
            cursor: Some(HashMap::from([("id".to_string(), Value::I32(10))])),
            distinct: vec!["slug".to_string()],
            nearest: Some(VectorNearest {
                field: "embedding".to_string(),
                query: vec![1.0, 2.0, 3.0],
                metric: VectorMetric::Cosine,
            }),
            source: Some(
                FunctionSource::new("entries_by")
                    .in_schema("blog")
                    .param("author", crate::LiteralSql::from_static("integer"))
                    .param("since", crate::LiteralSql::from_static("timestamp"))
                    .arg("author", Value::I32(7)),
            ),
        };

        let json = find_many_args_to_protocol_json(&args).expect("serialization should succeed");
        let object =
            find_many_args_to_protocol_object(&args).expect("object serialization should succeed");

        assert_eq!(
            json,
            json!({
                "where": {
                    "AND": [
                        { "slug": { "contains": "rust-entry-" } },
                        { "id": { "gt": 2 } }
                    ]
                },
                "orderBy": [{ "id": "asc" }, { "slug": "desc" }],
                "take": 2,
                "skip": 1,
                "include": {
                    "author": {
                        "where": { "email": "a@example.com" },
                        "orderBy": [{ "id": "desc" }],
                        "take": 1,
                        "include": {
                            "posts": {}
                        }
                    }
                },
                "select": {
                    "id": true,
                    "slug": true
                },
                "cursor": {
                    "id": 10
                },
                "distinct": ["slug"],
                "nearest": {
                    "field": "embedding",
                    "query": [1.0, 2.0, 3.0],
                    "metric": "cosine"
                },
                "source": {
                    "schema": "blog",
                    "name": "entries_by",
                    "argTypes": ["integer", "timestamp"],
                    "args": { "author": 7 }
                }
            })
        );
        assert_eq!(JsonValue::Object(object), json);
    }

    #[test]
    fn relation_counts_go_under_count_in_include_or_select() {
        let counted = RelationCounts::None.with(RelationCount::new("posts")).with(
            RelationCount::new("comments")
                .with_filter(Column::<String>::new("comments", "body").starts_with("a")),
        );
        let included = FindManyArgs {
            order_by: vec![
                OrderBy::by_relation_count("posts", OrderDir::Desc),
                Column::<i32>::new("users", "id").asc(),
            ],
            include: HashMap::from([(
                "posts".to_string(),
                IncludeRelation::plain().with_count(RelationCount::new("tags")),
            )]),
            count: counted.clone(),
            ..FindManyArgs::default()
        };
        assert_eq!(
            find_many_args_to_protocol_json(&included).unwrap(),
            json!({
                "orderBy": [{ "posts": { "_count": "desc" } }, { "id": "asc" }],
                "include": {
                    "posts": { "include": { "_count": { "select": { "tags": true } } } },
                    "_count": {
                        "select": {
                            "posts": true,
                            "comments": { "where": { "body": { "startsWith": "a" } } }
                        }
                    }
                }
            })
        );

        let selected = FindManyArgs {
            select: HashMap::from([("id".to_string(), true)]),
            count: RelationCounts::All,
            ..FindManyArgs::default()
        };
        assert_eq!(
            find_many_args_to_protocol_json(&selected).unwrap(),
            json!({ "select": { "id": true, "_count": true } })
        );

        let only_counts = FindManyArgs {
            count: RelationCounts::All,
            ..FindManyArgs::default()
        };
        assert_eq!(
            find_many_args_to_protocol_json(&only_counts).unwrap(),
            json!({ "include": { "_count": true } })
        );
    }
}
