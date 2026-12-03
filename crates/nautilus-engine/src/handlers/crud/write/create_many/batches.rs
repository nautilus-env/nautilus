//! The rows of a `createMany` and the `INSERT`s that write them.
//!
//! A field a row leaves out takes the column's default, as it would in a
//! `create`. PostgreSQL and MySQL write that as `DEFAULT` inside the row, so
//! the rows share one column list: every field some row writes. SQLite takes
//! no `DEFAULT` in `VALUES`, so there each run of consecutive rows writing the
//! same fields is a statement of its own. The statements keep the order of
//! `data`, and so do the rows they return and the keys the database generates.

use nautilus_core::{ColumnMarker, InsertValue, Value};
use nautilus_protocol::ProtocolError;
use nautilus_schema::ir::{FieldIr, ModelIr, ResolvedFieldType};
use serde_json::Value as JsonValue;

use super::super::input::{
    FieldInputMode, ensure_known_data_keys, field_input_value, row_field_json,
};
use crate::handlers::field_marker;
use crate::state::EngineState;

/// The rows of a `createMany`: what each one writes to each scalar field of
/// the model, `None` where the column takes its default.
pub(super) struct CreateManyRows<'a> {
    pub(super) fields: Vec<&'a FieldIr>,
    pub(super) rows: Vec<Vec<Option<Value>>>,
}

/// Read every row of `data`, so a bad one fails the call before anything is
/// written.
pub(super) fn read_rows<'a>(
    state: &EngineState,
    model: &'a ModelIr,
    data: &[JsonValue],
) -> Result<CreateManyRows<'a>, ProtocolError> {
    let fields: Vec<&FieldIr> = model
        .fields
        .iter()
        .filter(|field| !matches!(field.field_type, ResolvedFieldType::Relation(_)))
        .collect();

    let mut rows = Vec::with_capacity(data.len());
    for (index, item) in data.iter().enumerate() {
        let data_obj = item.as_object().ok_or_else(|| {
            ProtocolError::InvalidParams("data items must be objects".to_string())
        })?;
        ensure_known_data_keys(model, data_obj)?;
        if let Some(relation) = model.fields.iter().find(|field| {
            matches!(field.field_type, ResolvedFieldType::Relation(_))
                && row_field_json(model, data_obj, field).is_some()
        }) {
            return Err(ProtocolError::InvalidParams(format!(
                "createMany row {index} writes relation '{}': createMany takes the model's own fields, and nested writes need create",
                relation.logical_name
            )));
        }

        let mut values = Vec::with_capacity(fields.len());
        for field in &fields {
            values.push(field_input_value(
                state,
                model,
                data_obj,
                field,
                FieldInputMode::Create,
            )?);
        }
        rows.push(values);
    }

    Ok(CreateManyRows { fields, rows })
}

/// One `INSERT` of a `createMany`: the columns it names and its rows, which
/// are `data[first..first + rows.len()]`.
pub(super) struct InsertBatch {
    pub(super) columns: Vec<ColumnMarker>,
    pub(super) first: usize,
    pub(super) rows: Vec<Vec<InsertValue>>,
}

/// Split the rows into `INSERT`s of at most `max_rows` rows, and of no more
/// than the backend's bind limit lets one statement carry.
pub(super) fn plan_batches(
    state: &EngineState,
    model: &ModelIr,
    rows: CreateManyRows<'_>,
    max_rows: usize,
) -> Vec<InsertBatch> {
    let CreateManyRows { fields, rows } = rows;
    let mut planner = Planner {
        max_params: state.max_bind_parameters(),
        max_rows: max_rows.max(1),
        batches: Vec::new(),
    };

    if state.dialect().supports_default_in_values() {
        let mut written: Vec<usize> = (0..fields.len())
            .filter(|&field| rows.iter().any(|row| row[field].is_some()))
            .collect();
        // Rows made only of defaults still name a column, each cell `DEFAULT`,
        // which unlike `DEFAULT VALUES` takes any number of rows.
        if written.is_empty() {
            written.push(0);
        }
        let columns = written
            .iter()
            .map(|&field| field_marker(model, fields[field]))
            .collect();
        let cells = rows
            .into_iter()
            .map(|mut row| {
                written
                    .iter()
                    .map(|&field| match row[field].take() {
                        Some(value) => InsertValue::Value(value),
                        None => InsertValue::Default,
                    })
                    .collect()
            })
            .collect();
        planner.push(columns, 0, cells);
        return planner.batches;
    }

    let mut first = 0;
    let mut run: Vec<Vec<InsertValue>> = Vec::new();
    let mut run_fields: Vec<usize> = Vec::new();
    for (index, row) in rows.into_iter().enumerate() {
        let row_fields: Vec<usize> = (0..fields.len())
            .filter(|&field| row[field].is_some())
            .collect();
        if row_fields != run_fields && !run.is_empty() {
            planner.push(
                markers(model, &fields, &run_fields),
                first,
                std::mem::take(&mut run),
            );
            first = index;
        }
        run_fields = row_fields;
        run.push(row.into_iter().flatten().map(InsertValue::Value).collect());
    }
    planner.push(markers(model, &fields, &run_fields), first, run);
    planner.batches
}

fn markers(model: &ModelIr, fields: &[&FieldIr], indexes: &[usize]) -> Vec<ColumnMarker> {
    indexes
        .iter()
        .map(|&field| field_marker(model, fields[field]))
        .collect()
}

struct Planner {
    max_params: usize,
    max_rows: usize,
    batches: Vec<InsertBatch>,
}

impl Planner {
    /// Add the statements for rows `first..` of `data`, which all name
    /// `columns`.
    fn push(&mut self, columns: Vec<ColumnMarker>, first: usize, rows: Vec<Vec<InsertValue>>) {
        // `DEFAULT VALUES`, all a row naming no column can be, is one row.
        let per_statement = match columns.len() {
            0 => 1,
            width => (self.max_params / width).clamp(1, self.max_rows),
        };
        let mut first = first;
        let mut rows = rows.into_iter().peekable();
        while rows.peek().is_some() {
            let chunk: Vec<_> = rows.by_ref().take(per_statement).collect();
            let len = chunk.len();
            self.batches.push(InsertBatch {
                columns: columns.clone(),
                first,
                rows: chunk,
            });
            first += len;
        }
    }
}
