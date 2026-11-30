//! Finding again the rows a statement just wrote, on a backend whose dialect
//! has no `RETURNING`.
//!
//! There the write and the read are two statements, so the second one needs a
//! predicate naming exactly the rows the first one touched: the key the caller
//! supplied, the one the server generated, or the primary-key values captured
//! before an update moved them. Both statements run on the same connection,
//! which is why the callers wrap them in a transaction.

use nautilus_connector::Row;
use nautilus_core::{Expr, Value};
use nautilus_migrate::DatabaseProvider;
use nautilus_protocol::ProtocolError;
use nautilus_schema::ir::{DefaultValue, FieldIr, ModelIr};
use serde_json::{Map as JsonMap, Value as JsonValue};

use super::input::{FieldInputMode, field_input_value};
use crate::conversion::normalize_rows_with_hints;
use crate::handlers::crud::common::{MutationResultData, parse_and_qualify_model_filter};
use crate::handlers::crud::read::{Projection, build_find_unique_sql};
use crate::state::EngineState;

/// Whether the database supplies this field's value on insert without being
/// told it, in a way the engine can recover afterwards.
fn is_autoincrement(field: &FieldIr) -> bool {
    matches!(
        &field.default_value,
        Some(DefaultValue::Function(function)) if function.name == "autoincrement"
    )
}

fn unresolvable_key(model: &ModelIr, field: &FieldIr) -> ProtocolError {
    ProtocolError::UnsupportedOperation(format!(
        "Returning the written '{}' row needs its '{}' value, and this backend cannot report a generated one; supply it in the data or set returnData to false",
        model.logical_name, field.logical_name
    ))
}

fn primary_key_field<'a>(model: &'a ModelIr, name: &str) -> Result<&'a FieldIr, ProtocolError> {
    model.find_field(name).ok_or_else(|| {
        ProtocolError::QueryPlanning(format!(
            "Model '{}' names unknown field '{}' in its primary key",
            model.logical_name, name
        ))
    })
}

fn qualified_column(model: &ModelIr, field: &FieldIr) -> Expr {
    Expr::qualified_column(&model.db_name, &field.db_name)
}

/// The primary key of a row an `INSERT` is about to write, as far as the
/// engine can know it for the read-back.
pub(super) struct InsertedKey<'a> {
    /// The key columns the row writes, with their values.
    pub(super) known: Vec<(&'a FieldIr, Value)>,
    /// The one key column the row leaves to MySQL's `AUTO_INCREMENT`.
    pub(super) generated: Option<&'a FieldIr>,
}

impl InsertedKey<'_> {
    /// The predicate on the row's key, the generated column read as
    /// `LAST_INSERT_ID()`: right after the insert, on its connection.
    pub(super) fn filter(&self, model: &ModelIr) -> Expr {
        let known = self
            .known
            .iter()
            .map(|(field, value)| qualified_column(model, field).eq(Expr::param(value.clone())));
        let generated = self.generated.map(|field| {
            qualified_column(model, field).eq(Expr::FunctionCall {
                name: "LAST_INSERT_ID".to_string(),
                args: vec![],
            })
        });
        known
            .chain(generated)
            .reduce(Expr::and)
            .expect("an inserted key names at least one column")
    }
}

/// The key the read-back of an inserted row looks for, for a backend that
/// cannot return the row inline.
///
/// A key the caller supplied, or a `cuid()`-style one the engine generated
/// into the data, is known outright. The only database-generated key that can
/// be recovered afterwards is MySQL's single `AUTO_INCREMENT` column, whose
/// value the server reports as `LAST_INSERT_ID()` — on the same connection,
/// which is why the read-back runs inside a transaction.
pub(super) fn inserted_row_key<'a>(
    state: &EngineState,
    model: &'a ModelIr,
    data_obj: &JsonMap<String, JsonValue>,
) -> Result<InsertedKey<'a>, ProtocolError> {
    let mut key = InsertedKey {
        known: Vec::new(),
        generated: None,
    };

    for name in model.primary_key.fields() {
        let field = primary_key_field(model, name)?;
        match field_input_value(state, data_obj, field, FieldInputMode::Create)? {
            Some(value) => key.known.push((field, value)),
            None if key.generated.is_none()
                && state.provider() == DatabaseProvider::Mysql
                && is_autoincrement(field) =>
            {
                key.generated = Some(field);
            }
            None => return Err(unresolvable_key(model, field)),
        }
    }

    if key.known.is_empty() && key.generated.is_none() {
        return Err(ProtocolError::QueryPlanning(format!(
            "Model '{}' has no primary key to read a written row back by",
            model.logical_name
        )));
    }
    Ok(key)
}

/// Predicate identifying the row an `INSERT` just wrote, for a backend that
/// cannot return it inline: [`inserted_row_key`] as a filter.
pub(super) fn inserted_row_filter(
    state: &EngineState,
    model: &ModelIr,
    data_obj: &JsonMap<String, JsonValue>,
) -> Result<Expr, ProtocolError> {
    Ok(inserted_row_key(state, model, data_obj)?.filter(model))
}

/// Predicate matching the rows an `UPDATE` touched, keyed on the primary key
/// values captured before it ran.
///
/// An update that assigns a primary-key column moves the row, so the assigned
/// value is what the read-back looks for.
pub(super) fn updated_rows_filter(
    state: &EngineState,
    model: &ModelIr,
    rows: &[Row],
    data_obj: &JsonMap<String, JsonValue>,
) -> Result<Option<Expr>, ProtocolError> {
    let mut per_row = Vec::with_capacity(rows.len());

    for row in rows {
        let mut conditions: Vec<Expr> = Vec::new();
        for name in model.primary_key.fields() {
            let field = primary_key_field(model, name)?;
            let value = match field_input_value(state, data_obj, field, FieldInputMode::Update)? {
                Some(assigned) => assigned,
                None => row
                    .get(&format!("{}__{}", model.db_name, field.db_name))
                    .cloned()
                    .ok_or_else(|| unresolvable_key(model, field))?,
            };
            conditions.push(qualified_column(model, field).eq(Expr::param(value)));
        }
        if let Some(predicate) = conditions.into_iter().reduce(Expr::and) {
            per_row.push(predicate);
        }
    }

    Ok(per_row.into_iter().reduce(Expr::or))
}

pub(super) fn current_rows_filter(
    state: &EngineState,
    model: &ModelIr,
    rows: &[Row],
) -> Result<Option<Expr>, ProtocolError> {
    updated_rows_filter(state, model, rows, &JsonMap::new())
}

pub(super) fn has_relation_filter(expr: &Expr) -> bool {
    match expr {
        Expr::Exists(_) | Expr::NotExists(_) => true,
        Expr::Binary { left, right, .. } => has_relation_filter(left) || has_relation_filter(right),
        Expr::Not(expr) => has_relation_filter(expr),
        _ => false,
    }
}

pub(super) fn mysql_relation_filter<'a>(
    state: &EngineState,
    filter: Option<&'a Expr>,
) -> Option<&'a Expr> {
    filter.filter(|expr| state.provider() == DatabaseProvider::Mysql && has_relation_filter(expr))
}

pub(super) fn mutation_key_batch_size(state: &EngineState, model: &ModelIr) -> usize {
    let key_width = state
        .model_metadata(model)
        .primary_key_fields()
        .len()
        .max(1);
    (state.max_bind_parameters() / 2 / key_width).clamp(1, 256)
}

/// Fetch the upserted row on dialects without `RETURNING` (MySQL).
///
/// The write itself stays atomic; only the read is a second round-trip, so a
/// concurrent writer can still change the row between the two statements unless
/// the caller wraps the upsert in a transaction.
pub(super) async fn read_back_upserted_row(
    state: &EngineState,
    model: &ModelIr,
    filter: &JsonValue,
    tx_id: Option<&str>,
) -> Result<MutationResultData, ProtocolError> {
    let qualified_filter = parse_and_qualify_model_filter(state, model, filter)?;

    let (sql, row_hints) =
        build_find_unique_sql(state, model, qualified_filter, Projection::Every)?;

    let rows = normalize_rows_with_hints(
        state.execute_output_on(&sql, "Query", tx_id).await?,
        &row_hints,
    )?;
    Ok(MutationResultData::Rows(rows))
}
