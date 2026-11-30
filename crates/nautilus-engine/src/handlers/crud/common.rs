//! The steps the CRUD handlers share once a statement has been built: running
//! it, shaping the result a method answers with, and the filter forms several
//! methods accept.

use nautilus_connector::Row;
use nautilus_core::{Expr, Value, build_cursor_predicate};
use nautilus_dialect::SqlOutput;
use nautilus_protocol::ProtocolError;
use nautilus_schema::ir::ModelIr;
use serde_json::Value as JsonValue;

use crate::conversion::{ValueHint, normalize_rows_with_hints};
use crate::filter::qualify_filter_columns;
use crate::metadata::PrimaryKeyFieldMetadata;
use crate::state::EngineState;

pub(super) enum MutationResultData<R = Vec<Row>> {
    Count(usize),
    Rows(R),
}

impl MutationResultData {
    /// The first returned row, or `None` when the statement answered with a
    /// count alone.
    pub(super) fn first_row(&self) -> Option<&Row> {
        match self {
            MutationResultData::Rows(rows) => rows.first(),
            MutationResultData::Count(_) => None,
        }
    }

    /// The returned rows, for a caller that asked for them.
    pub(super) fn into_rows(self, context: &str) -> Result<Vec<Row>, ProtocolError> {
        match self {
            MutationResultData::Rows(rows) => Ok(rows),
            MutationResultData::Count(_) => Err(ProtocolError::Internal(format!(
                "{context} path expected returned rows"
            ))),
        }
    }

    /// How many rows the statement affected, whichever shape it answered in.
    pub(super) fn into_count(self) -> usize {
        match self {
            MutationResultData::Count(count) => count,
            MutationResultData::Rows(rows) => rows.len(),
        }
    }

    /// The result without the columns named in `hidden`, the row keys
    /// [`left_out_columns`] returns.
    pub(super) fn without_columns(self, hidden: &[String]) -> Self {
        match self {
            MutationResultData::Rows(mut rows) if !hidden.is_empty() => {
                for row in &mut rows {
                    row.retain_columns(|name| !hidden.iter().any(|column| column == name));
                }
                MutationResultData::Rows(rows)
            }
            other => other,
        }
    }
}

/// The row keys of the columns a write's returned rows leave out: the
/// `@omit` fields of `model_name` and those its `omit` argument names, read
/// and checked before the write runs so a bad `omit` changes nothing.
pub(super) fn left_out_columns(
    state: &EngineState,
    model_name: &str,
    omit: Option<&JsonValue>,
) -> Result<Vec<String>, ProtocolError> {
    let model = crate::handlers::get_model_or_error(state, model_name)?;
    let metadata = state.model_metadata(model);
    let omit = match omit {
        Some(omit) => crate::filter::parse_omit(
            omit,
            metadata.field_types(),
            state.relation_map_for_model(model)?,
            "omit",
        )?,
        None => crate::filter::OmitMap::new(),
    };
    metadata.left_out_columns(&omit, "omit")
}

/// The primary key or unique constraint whose columns are exactly `keys`, or
/// `None` when no constraint matches.
///
/// A partial or mixed key would either fail in the database or silently match a
/// different index than the caller meant, so the match has to be exact.
pub(super) fn matching_unique_constraint<'a>(
    model: &'a ModelIr,
    keys: &[&str],
) -> Option<Vec<&'a str>> {
    let names_field = |name: &str| {
        model
            .scalar_fields()
            .find(|field| field.logical_name == name || field.db_name == name)
    };

    std::iter::once(model.primary_key.fields())
        .chain(
            model
                .unique_constraints
                .iter()
                .map(|constraint| constraint.fields.iter().map(String::as_str).collect()),
        )
        .find(|candidate: &Vec<&str>| {
            candidate.len() == keys.len()
                && candidate.iter().all(|name| {
                    keys.iter().any(|key| {
                        names_field(key).is_some_and(|field| {
                            field.logical_name == *name || field.db_name == *name
                        })
                    })
                })
        })
}

/// Reject an empty filter on a single-record `update` or `delete`.
///
/// Those operate on one row, so a filter that matches everything is a mistake
/// rather than an instruction; the `*Many` variants are where "every row" is
/// spelled out deliberately.
pub(super) fn ensure_single_record_filter(
    operation: &str,
    filter: &JsonValue,
) -> Result<(), ProtocolError> {
    let JsonValue::Object(filter_obj) = protocol_filter_body(filter) else {
        return Err(ProtocolError::InvalidFilter(format!(
            "{} where must be an object",
            operation
        )));
    };

    if filter_obj.is_empty() {
        return Err(ProtocolError::InvalidFilter(format!(
            "{} needs a where filter; use {}Many to change every row",
            operation, operation
        )));
    }

    Ok(())
}

/// Reject a `findUnique` filter that cannot identify at most one row.
///
/// Without this, a filter on an ordinary column is accepted and the first
/// matching row of however many is returned, which makes the answer arbitrary.
pub(super) fn ensure_unique_filter(
    model: &ModelIr,
    filter: &JsonValue,
) -> Result<(), ProtocolError> {
    let JsonValue::Object(filter_obj) = protocol_filter_body(filter) else {
        return Err(ProtocolError::InvalidFilter(
            "findUnique where must be an object".to_string(),
        ));
    };

    let keys: Vec<&str> = filter_obj.keys().map(String::as_str).collect();
    ensure_unique_fields(model, keys)?;
    match filter_obj
        .iter()
        .find(|(_, value)| !is_unique_equality(value))
    {
        Some((field, _)) => Err(not_an_equality(field)),
        None => Ok(()),
    }
}

/// Reject a typed `findUnique` filter that cannot identify at most one row: it
/// must be an AND of `column = value` over exactly the fields of the primary
/// key or of a unique constraint.
pub(super) fn ensure_unique_expr(model: &ModelIr, filter: &Expr) -> Result<(), ProtocolError> {
    fn equalities<'e>(expr: &'e Expr, columns: &mut Vec<&'e str>) -> Result<(), String> {
        match expr {
            Expr::Binary {
                left,
                op: nautilus_core::BinaryOp::And,
                right,
            } => {
                equalities(left, columns)?;
                equalities(right, columns)
            }
            Expr::Binary {
                left,
                op: nautilus_core::BinaryOp::Eq,
                right,
            } => match (left.as_ref(), right.as_ref()) {
                (Expr::Column(column), Expr::Param(value)) if !matches!(value, Value::Null) => {
                    columns.push(column.name());
                    Ok(())
                }
                (Expr::Column(column), _) => Err(column.name().to_string()),
                _ => Err(String::new()),
            },
            Expr::Column(column) => Err(column.name().to_string()),
            _ => Err(String::new()),
        }
    }

    let mut columns = Vec::new();
    if let Err(field) = equalities(filter, &mut columns) {
        return Err(if field.is_empty() {
            ProtocolError::InvalidFilter(
                "findUnique where must be an AND of equalities on unique fields".to_string(),
            )
        } else {
            not_an_equality(&field)
        });
    }
    ensure_unique_fields(model, columns)
}

/// The fields a unique filter names have to be those of the primary key or of
/// a unique constraint, no more and no fewer.
fn ensure_unique_fields(model: &ModelIr, mut keys: Vec<&str>) -> Result<(), ProtocolError> {
    if matching_unique_constraint(model, &keys).is_some() {
        return Ok(());
    }
    keys.sort_unstable();
    Err(ProtocolError::InvalidFilter(format!(
        "findUnique where [{}] does not match the primary key or any unique constraint of model '{}'",
        keys.join(", "),
        model.logical_name
    )))
}

/// Whether `value` is a condition only one row can meet on a unique field: a
/// value to equal, given bare or as `{ "eq": value }`. NULL, operators and a
/// `mode` can each match several rows.
fn is_unique_equality(value: &JsonValue) -> bool {
    match value {
        JsonValue::Null => false,
        JsonValue::Object(operators) => {
            operators.len() == 1 && operators.get("eq").is_some_and(|value| !value.is_null())
        }
        _ => true,
    }
}

fn not_an_equality(field: &str) -> ProtocolError {
    ProtocolError::InvalidFilter(format!(
        "findUnique where '{field}' must be a value to equal: null, operators and mode can match more than one row; use findFirst"
    ))
}

pub(super) fn qualify_model_filter(
    model: &ModelIr,
    logical_to_db: &std::collections::HashMap<String, String>,
    filter: Option<Expr>,
) -> Option<Expr> {
    filter.map(|expr| qualify_filter_columns(expr, &model.db_name, logical_to_db))
}

/// The keyset predicate a `cursor` adds to the filter: the rows whose primary
/// key is at or after the cursor's, or at or before it when `backward`.
///
/// `findMany` and `count` share it, so a count over a cursor window counts the
/// rows that page returns.
pub(super) fn cursor_predicate(
    pk_fields: &[PrimaryKeyFieldMetadata],
    cursor: &std::collections::HashMap<String, Value>,
    backward: bool,
) -> Result<Expr, ProtocolError> {
    let pk_refs: Vec<(&str, nautilus_core::ColumnRef)> = pk_fields
        .iter()
        .map(|field| (field.logical_name(), field.column().clone()))
        .collect();
    build_cursor_predicate(&pk_refs, cursor, backward)
        .map_err(|e| ProtocolError::InvalidParams(format!("Invalid cursor: {}", e)))
}

/// Unwrap a `{ "where": { ... } }` envelope down to the filter body.
///
/// Clients send the unique filter either bare or wrapped; both reach the
/// handlers through this.
pub(super) fn protocol_filter_body(filter: &JsonValue) -> &JsonValue {
    filter
        .as_object()
        .and_then(|obj| (obj.len() == 1).then_some(obj))
        .and_then(|obj| obj.get("where"))
        .unwrap_or(filter)
}

pub(super) fn parse_optional_model_filter(
    model: &ModelIr,
    filter: &JsonValue,
    field_types: &crate::filter::FieldTypeMap,
    logical_to_db: &std::collections::HashMap<String, String>,
) -> Result<Option<Expr>, ProtocolError> {
    let filter = protocol_filter_body(filter);
    let JsonValue::Object(filter_obj) = filter else {
        return Err(ProtocolError::InvalidFilter(
            "where must be an object".to_string(),
        ));
    };

    if filter_obj.is_empty() {
        return Ok(None);
    }

    let parsed = crate::filter::parse_where_filter(
        filter,
        &crate::filter::RelationMap::new(),
        field_types,
        crate::filter::SchemaContext::none(),
    )?;
    Ok(Some(qualify_filter_columns(
        parsed,
        &model.db_name,
        logical_to_db,
    )))
}

pub(super) fn parse_and_qualify_model_filter(
    model: &ModelIr,
    filter: &JsonValue,
    field_types: &crate::filter::FieldTypeMap,
    logical_to_db: &std::collections::HashMap<String, String>,
) -> Result<Expr, ProtocolError> {
    parse_optional_model_filter(model, filter, field_types, logical_to_db)?
        .ok_or_else(|| ProtocolError::InvalidFilter("where cannot be empty".to_string()))
}

pub(super) async fn execute_mutation_result(
    state: &EngineState,
    sql: &SqlOutput,
    exec_tag: &'static str,
    tx_id: Option<&str>,
    scalar_hints: &[Option<ValueHint>],
    return_data: bool,
) -> Result<MutationResultData, ProtocolError> {
    if return_data {
        let rows = normalize_rows_with_hints(
            state.execute_output_on(sql, exec_tag, tx_id).await?,
            scalar_hints,
        )?;
        Ok(MutationResultData::Rows(rows))
    } else {
        let count = state.execute_affected_on(sql, exec_tag, tx_id).await?;
        Ok(MutationResultData::Count(count))
    }
}
