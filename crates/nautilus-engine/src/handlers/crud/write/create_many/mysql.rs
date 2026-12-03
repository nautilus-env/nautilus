//! `createMany` on MySQL, which has no `RETURNING`.
//!
//! The rows to return are read back after each insert, on its connection: by
//! the keys the rows wrote, or by the block of `AUTO_INCREMENT` values a
//! multi-row insert of rows that write no key takes — consecutive from
//! `LAST_INSERT_ID()`, `@@auto_increment_increment` apart. Rows that mix the
//! two, or that skip duplicates, cannot be told apart that way, so they are
//! inserted and read back one at a time, as `create` does.
//!
//! Skipping duplicates is `INSERT IGNORE`, which also lets through what would
//! otherwise fail a row: a value cut to fit its column, a NOT NULL column
//! given its type's zero value, a row dropped for its foreign key. After each
//! such statement `SHOW WARNINGS` has to list a duplicate key for every row
//! left out and nothing else, or the whole call is undone.

use std::collections::HashMap;

use nautilus_connector::{MysqlWarning, MysqlWarnings, Row};
use nautilus_core::{Expr, Value};
use nautilus_dialect::Sql;
use nautilus_protocol::ProtocolError;
use nautilus_schema::ir::{FieldIr, ModelIr};
use serde_json::Value as JsonValue;

use super::super::read_back::{InsertedKey, inserted_row_key};
use super::batches::{CreateManyRows, plan_batches};
use super::render_insert;
use crate::filter::balanced_conditions;
use crate::handlers::crud::common::MutationResultData;
use crate::handlers::crud::read::find_rows_by_expr;
use crate::state::EngineState;

/// MySQL's code for a duplicate key: the one warning skipping duplicates
/// expects.
const ER_DUP_ENTRY: u32 = 1062;

/// How the rows an insert wrote are found again.
enum ReadBack<'a> {
    /// They are not: the caller asked for the count.
    Nothing,
    /// By the key every row wrote.
    ByKey(Vec<InsertedKey<'a>>),
    /// By the `AUTO_INCREMENT` block of the key column no row wrote.
    ByAutoIncrement(&'a FieldIr),
    /// One row at a time, each by its key or `LAST_INSERT_ID()`.
    OneByOne(Vec<InsertedKey<'a>>),
}

pub(super) async fn create_many(
    state: &EngineState,
    model: &ModelIr,
    data: &[JsonValue],
    rows: CreateManyRows<'_>,
    return_data: bool,
    skip_duplicates: bool,
    tx_id: Option<&str>,
) -> Result<MutationResultData, ProtocolError> {
    let read_back = if return_data {
        read_back_plan(state, model, data, skip_duplicates)?
    } else {
        ReadBack::Nothing
    };

    state
        .atomically(tx_id, |tx| async move {
            let max_rows = match read_back {
                ReadBack::OneByOne(_) => 1,
                _ if skip_duplicates => max_error_count(state, &tx).await?,
                _ => usize::MAX,
            };

            let mut count = 0;
            let mut written = Vec::new();
            for batch in plan_batches(state, model, rows, max_rows) {
                let (first, len) = (batch.first, batch.rows.len());
                let sql = render_insert(state, model, batch, false, skip_duplicates, false)?;
                let inserted = if skip_duplicates {
                    insert_ignoring_duplicates(state, &sql.sql, len, &tx).await?
                } else {
                    state
                        .execute_affected_on(&sql.sql, "Insert", Some(&tx))
                        .await?
                };
                count += inserted;

                match &read_back {
                    ReadBack::Nothing => {}
                    ReadBack::OneByOne(keys) if inserted > 0 => {
                        let filter = keys[first].filter(model);
                        written.extend(
                            find_rows_by_expr(state, model, Some(filter), Some(1), Some(&tx))
                                .await?,
                        );
                    }
                    ReadBack::OneByOne(_) => {}
                    ReadBack::ByKey(keys) => written
                        .extend(read_by_keys(state, model, &keys[first..first + len], &tx).await?),
                    ReadBack::ByAutoIncrement(field) => written
                        .extend(read_auto_increment_block(state, model, field, len, &tx).await?),
                }
            }

            Ok(if return_data {
                MutationResultData::Rows(written)
            } else {
                MutationResultData::Count(count)
            })
        })
        .await
}

/// Choose how to find the written rows, checking first that every row's can
/// be found: a key the server generates other than `AUTO_INCREMENT` cannot.
fn read_back_plan<'a>(
    state: &EngineState,
    model: &'a ModelIr,
    data: &[JsonValue],
    skip_duplicates: bool,
) -> Result<ReadBack<'a>, ProtocolError> {
    let keys = data
        .iter()
        .map(|item| {
            let data_obj = item.as_object().ok_or_else(|| {
                ProtocolError::InvalidParams("data items must be objects".to_string())
            })?;
            inserted_row_key(state, model, data_obj)
        })
        .collect::<Result<Vec<_>, _>>()?;

    if skip_duplicates {
        return Ok(ReadBack::OneByOne(keys));
    }
    if keys.iter().all(|key| key.generated.is_none()) {
        return Ok(ReadBack::ByKey(keys));
    }
    if let Some(field) = keys[0].generated
        && keys
            .iter()
            .all(|key| key.known.is_empty() && key.generated.is_some())
    {
        return Ok(ReadBack::ByAutoIncrement(field));
    }
    Ok(ReadBack::OneByOne(keys))
}

/// The rows of `keys`, in their order.
async fn read_by_keys(
    state: &EngineState,
    model: &ModelIr,
    keys: &[InsertedKey<'_>],
    tx: &str,
) -> Result<Vec<Row>, ProtocolError> {
    let filter = match keys[0].known.as_slice() {
        [(field, _)] => Expr::qualified_column(&model.db_name, &field.db_name).in_list(
            keys.iter()
                .map(|key| Expr::param(key.known[0].1.clone()))
                .collect(),
        ),
        _ => balanced_conditions(keys.iter().map(|key| key.filter(model)), Expr::or)
            .expect("a batch has rows"),
    };
    let rows = find_rows_by_expr(state, model, Some(filter), None, Some(tx)).await?;

    let key_text = |values: Vec<JsonValue>| JsonValue::Array(values).to_string();
    let mut slots: HashMap<String, usize> = keys
        .iter()
        .enumerate()
        .map(|(index, key)| {
            let values = key.known.iter().map(|(_, value)| value.to_json_plain());
            (key_text(values.collect()), index)
        })
        .collect();
    let mut ordered: Vec<Option<Row>> = (0..keys.len()).map(|_| None).collect();
    let mut unmatched = Vec::new();
    for row in rows {
        let values = keys[0]
            .known
            .iter()
            .map(|(field, _)| {
                row.get(&format!("{}__{}", model.db_name, field.db_name))
                    .map_or(JsonValue::Null, Value::to_json_plain)
            })
            .collect();
        match slots.remove(&key_text(values)) {
            Some(index) => ordered[index] = Some(row),
            None => unmatched.push(row),
        }
    }
    Ok(ordered.into_iter().flatten().chain(unmatched).collect())
}

/// The `len` rows the last insert gave `AUTO_INCREMENT` keys to, in order.
async fn read_auto_increment_block(
    state: &EngineState,
    model: &ModelIr,
    field: &FieldIr,
    len: usize,
    tx: &str,
) -> Result<Vec<Row>, ProtocolError> {
    let sql = Sql::new(
        "SELECT LAST_INSERT_ID(), @@auto_increment_increment",
        Vec::new(),
    );
    let block = state.execute_query_on(&sql, "Insert", Some(tx)).await?;
    let (first, step) = block
        .first()
        .and_then(|row| Some((integer(row.get_by_pos(0)?)?, integer(row.get_by_pos(1)?)?)))
        .ok_or_else(|| ProtocolError::Internal("LAST_INSERT_ID() returned no row".to_string()))?;
    let step = step.max(1);
    let len_i64 = i64::try_from(len).unwrap_or(i64::MAX);
    let last = first.saturating_add((len_i64 - 1).saturating_mul(step));

    let column = || Expr::qualified_column(&model.db_name, &field.db_name);
    let filter = column()
        .ge(Expr::param(Value::I64(first)))
        .and(column().le(Expr::param(Value::I64(last))));
    let key = format!("{}__{}", model.db_name, field.db_name);
    let mut rows: Vec<(i64, Row)> = find_rows_by_expr(state, model, Some(filter), None, Some(tx))
        .await?
        .into_iter()
        .filter_map(|row| {
            let id = row.get(&key).and_then(integer)?;
            ((id - first) % step == 0).then_some((id, row))
        })
        .collect();
    rows.sort_by_key(|(id, _)| *id);

    if rows.len() != len {
        return Err(ProtocolError::Internal(format!(
            "createMany inserted {len} '{}' rows but found {} with the keys MySQL reported for them; set returnData to false",
            model.logical_name,
            rows.len()
        )));
    }
    Ok(rows.into_iter().map(|(_, row)| row).collect())
}

/// How many warnings MySQL keeps for one statement: the most rows a statement
/// skipping duplicates can leave out and still have each one checked.
async fn max_error_count(state: &EngineState, tx: &str) -> Result<usize, ProtocolError> {
    let sql = Sql::new("SELECT @@max_error_count", Vec::new());
    let rows = state.execute_query_on(&sql, "Insert", Some(tx)).await?;
    Ok(rows
        .first()
        .and_then(|row| row.get_by_pos(0))
        .and_then(integer)
        .and_then(|count| usize::try_from(count).ok())
        .unwrap_or(0)
        .max(1))
}

/// Run an `INSERT IGNORE` of `rows` rows and answer how many it inserted.
async fn insert_ignoring_duplicates(
    state: &EngineState,
    sql: &Sql,
    rows: usize,
    tx: &str,
) -> Result<usize, ProtocolError> {
    let (inserted, warnings) = state
        .execute_affected_with_warnings_on(sql, "Insert", tx)
        .await?;
    check_only_duplicates_skipped(rows, inserted, &warnings.unwrap_or_default())?;
    Ok(inserted)
}

/// Fail unless each row the statement left out was a duplicate key and it
/// reported nothing else.
fn check_only_duplicates_skipped(
    rows: usize,
    inserted: usize,
    warnings: &MysqlWarnings,
) -> Result<(), ProtocolError> {
    let reported: Vec<&MysqlWarning> = warnings
        .listed
        .iter()
        .filter(|warning| !warning.level.eq_ignore_ascii_case("note"))
        .collect();
    if let Some(warning) = reported.iter().find(|warning| warning.code != ER_DUP_ENTRY) {
        return Err(not_a_duplicate(warning));
    }
    if warnings.total > warnings.listed.len() as u64 {
        return Err(ProtocolError::DatabaseExecution(format!(
            "Insert: MySQL raised {} warnings skipping duplicates but kept {} (max_error_count), so createMany could not check them all and wrote nothing",
            warnings.total,
            warnings.listed.len()
        )));
    }
    let skipped = rows.saturating_sub(inserted);
    if reported.len() != skipped {
        return Err(ProtocolError::DatabaseExecution(format!(
            "Insert: MySQL left out {skipped} rows skipping duplicates but reported {} duplicate keys, so createMany wrote nothing",
            reported.len()
        )));
    }
    Ok(())
}

/// The error a warning `INSERT IGNORE` raised in place of failing the row.
fn not_a_duplicate(warning: &MysqlWarning) -> ProtocolError {
    let message = format!(
        "Insert: {} (MySQL {} {}); skipping duplicates lets only duplicate keys through, so createMany wrote nothing",
        warning.message, warning.level, warning.code
    );
    match warning.code {
        1048 | 1364 => ProtocolError::NullConstraintViolation(message),
        1216 | 1452 => ProtocolError::ForeignKeyConstraintViolation(message),
        3819 => ProtocolError::CheckConstraintViolation(message),
        _ => ProtocolError::DatabaseExecution(message),
    }
}

fn integer(value: &Value) -> Option<i64> {
    match value {
        Value::I64(n) => Some(*n),
        Value::I32(n) => Some(i64::from(*n)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn warning(level: &str, code: u32) -> MysqlWarning {
        MysqlWarning {
            level: level.to_string(),
            code,
            message: format!("warning {code}"),
        }
    }

    fn warnings(listed: Vec<MysqlWarning>) -> MysqlWarnings {
        MysqlWarnings {
            total: listed.len() as u64,
            listed,
        }
    }

    #[test]
    fn duplicates_alone_pass_the_check() {
        assert!(check_only_duplicates_skipped(3, 3, &MysqlWarnings::default()).is_ok());
        let two_duplicates = warnings(vec![warning("Warning", 1062), warning("Warning", 1062)]);
        assert!(check_only_duplicates_skipped(5, 3, &two_duplicates).is_ok());
        let with_a_note = warnings(vec![warning("Note", 1592), warning("Warning", 1062)]);
        assert!(check_only_duplicates_skipped(2, 1, &with_a_note).is_ok());
    }

    #[test]
    fn any_other_warning_fails_the_call_with_its_kind() {
        let cases = [
            (1265, "DatabaseExecution"),
            (1048, "NullConstraintViolation"),
            (1364, "NullConstraintViolation"),
            (1452, "ForeignKeyConstraintViolation"),
            (3819, "CheckConstraintViolation"),
        ];
        for (code, kind) in cases {
            let error = check_only_duplicates_skipped(
                2,
                1,
                &warnings(vec![warning("Warning", 1062), warning("Warning", code)]),
            )
            .unwrap_err();
            assert!(format!("{error:?}").starts_with(kind), "{code}: {error:?}");
            assert!(
                error.to_string().contains(&format!("warning {code}")),
                "{error}"
            );
        }
    }

    #[test]
    fn warnings_that_cannot_all_be_checked_fail_the_call() {
        let truncated = MysqlWarnings {
            total: 3,
            listed: vec![warning("Warning", 1062)],
        };
        let error = check_only_duplicates_skipped(3, 0, &truncated).unwrap_err();
        assert!(error.to_string().contains("max_error_count"), "{error}");

        let unexplained = warnings(vec![warning("Warning", 1062)]);
        assert!(check_only_duplicates_skipped(3, 1, &unexplained).is_err());
    }
}
