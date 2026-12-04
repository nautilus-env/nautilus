//! The rules that turn one `data` object into columns, values and assignments.
//!
//! Every write path shares them: which keys a model accepts, how an atomic
//! operator becomes an expression over the column's current value, when an
//! explicit `null` means the database's own default should fill the column,
//! which identifiers the engine generates itself, and where `updatedAt` takes
//! its value from. Having one owner for them is
//! what keeps a create and the create half of an upsert writing the same row.

use std::borrow::Cow;

use nautilus_core::{Assignment, BinaryOp, ColumnMarker, Expr, Value, parse_decimal};
use nautilus_migrate::DatabaseProvider;
use nautilus_protocol::ProtocolError;
use nautilus_schema::ast::StorageStrategy;
use nautilus_schema::ir::{
    DefaultValue, FieldIr, IdGenerator, ModelIr, ResolvedFieldType, ScalarType,
};
use rust_decimal::{Decimal, RoundingStrategy};
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::conversion::json_to_value_field;
use crate::handlers::field_marker;
use crate::state::EngineState;

pub(super) fn row_field_json<'a>(
    model: &ModelIr,
    data_obj: &'a JsonMap<String, JsonValue>,
    field: &FieldIr,
) -> Option<&'a JsonValue> {
    data_obj
        .get(&field.logical_name)
        .or_else(|| data_obj.get(model.input_field_name(field)))
}

/// Reject a `data` key that matches no field of the model.
///
/// A mistyped field name is otherwise dropped without a word, and the row is
/// written missing that column.
pub(super) fn ensure_known_data_keys(
    model: &ModelIr,
    data_obj: &JsonMap<String, JsonValue>,
) -> Result<(), ProtocolError> {
    for key in data_obj.keys() {
        if !model
            .fields
            .iter()
            .any(|field| &field.logical_name == key || &field.db_name == key)
        {
            return Err(ProtocolError::InvalidParams(format!(
                "Model '{}' has no field '{}'",
                model.logical_name, key
            )));
        }
    }
    Ok(())
}

/// The atomic update operators a scalar field accepts.
///
/// `set` writes the operand as given and exists to disambiguate a payload that
/// would otherwise read as an operator object. The other four derive the new
/// value from the column's current one, which is why they render as an
/// expression instead of a bound parameter — and why they are meaningless on a
/// create, where the row has no current value yet.
const ATOMIC_OPERATORS: [&str; 5] = ["set", "increment", "decrement", "multiply", "divide"];

/// The arithmetic an atomic operator applies to the column's current value.
fn atomic_operator_sql(operator: &str) -> Option<BinaryOp> {
    match operator {
        "increment" => Some(BinaryOp::Add),
        "decrement" => Some(BinaryOp::Sub),
        "multiply" => Some(BinaryOp::Mul),
        "divide" => Some(BinaryOp::Div),
        _ => None,
    }
}

/// Read one field's input as an atomic update operator, if that is what it is.
///
/// A field whose declared type makes an object or array a legitimate value —
/// `Json`, `Bytes`, a composite — is never interpreted this way. Lists take
/// only array values, and reject operator objects during input conversion.
fn atomic_operator<'a>(
    json: &'a JsonValue,
    field: &FieldIr,
) -> Result<Option<(&'a str, &'a JsonValue)>, ProtocolError> {
    if crate::conversion::holds_structured_json(&field.field_type, field.is_array) {
        return Ok(None);
    }
    let Some(object) = json.as_object() else {
        return Ok(None);
    };
    let mut found: Option<(&str, &JsonValue)> = None;
    for (key, operand) in object {
        let Some(operator) = ATOMIC_OPERATORS
            .iter()
            .find(|candidate| *candidate == key)
            .copied()
        else {
            return Ok(None);
        };
        if found.is_some() {
            return Err(ProtocolError::InvalidParams(format!(
                "Field '{}' takes one update operator at a time",
                field.logical_name
            )));
        }
        found = Some((operator, operand));
    }
    Ok(found)
}

/// Read a list field's input as one of its update operators, if that is what
/// it is: `set` writes the list given, `push` appends elements to the list
/// the row holds.
///
/// A list's value is an array, so any object written to one is an operator
/// object, and one that is not exactly one of the two is rejected.
fn list_operator<'a>(
    json: &'a JsonValue,
    field: &FieldIr,
) -> Result<Option<(&'a str, &'a JsonValue)>, ProtocolError> {
    let Some(object) = json.as_object().filter(|_| field.is_array) else {
        return Ok(None);
    };
    let mut entries = object.iter();
    match (entries.next(), entries.next()) {
        (Some((operator, operand)), None) if operator == "set" || operator == "push" => {
            Ok(Some((operator.as_str(), operand)))
        }
        _ => Err(list_input_error(field)),
    }
}

fn list_input_error(field: &FieldIr) -> ProtocolError {
    ProtocolError::InvalidParams(format!(
        "List field '{}' takes an array value, {{\"set\": [...]}} or, in an update, {{\"push\": ...}}",
        field.logical_name
    ))
}

/// `push`: the row's list with the operand appended, an element or an array
/// of elements. The database appends to whatever the row holds when the
/// statement runs, so two concurrent pushes both land; a list never written
/// becomes the elements pushed.
fn list_push_assignment(field: &FieldIr, operand: &JsonValue) -> Result<Assignment, ProtocolError> {
    if !crate::conversion::compares_list_elements(&field.field_type) {
        return Err(ProtocolError::InvalidParams(format!(
            "'push' does not support list field '{}'; write the whole list instead",
            field.logical_name
        )));
    }
    if operand.is_null() {
        return Err(ProtocolError::InvalidParams(format!(
            "'push' on list field '{}' takes elements of the list, got null",
            field.logical_name
        )));
    }
    let elements = match operand {
        JsonValue::Array(elements) => elements.as_slice(),
        single => std::slice::from_ref(single),
    };
    let items = crate::conversion::list_element_values(
        elements,
        &field.field_type,
        field.storage_strategy == Some(StorageStrategy::Json),
        "push",
        &field.logical_name,
    )?;
    Ok(Assignment::Expr(Expr::list_append(
        Expr::column(&field.db_name),
        items,
    )))
}

/// Whether an arithmetic operator can be applied to the field's type.
fn accepts_arithmetic(field: &FieldIr) -> bool {
    !field.is_array
        && matches!(&field.field_type, ResolvedFieldType::Scalar(scalar) if scalar.is_numeric())
}

/// Resolve one field's update input into the right-hand side of a `SET` entry.
///
/// An arithmetic operator becomes `column = (column <op> $n)`, so the database
/// applies it to whatever the row holds at the moment the statement runs and
/// two concurrent increments both land.
fn field_assignment(
    state: &EngineState,
    model: &ModelIr,
    data_obj: &JsonMap<String, JsonValue>,
    field: &FieldIr,
) -> Result<Option<Assignment>, ProtocolError> {
    if let Some(json) = row_field_json(model, data_obj, field)
        && let Some((operator, operand)) = list_operator(json, field)?
    {
        return match operator {
            "push" => list_push_assignment(field, operand).map(Some),
            _ => convert_field_input(state, operand, field)
                .map(|value| Some(Assignment::Value(value))),
        };
    }
    let operator = match row_field_json(model, data_obj, field) {
        Some(json) => atomic_operator(json, field)?,
        None => None,
    };

    let Some((operator, operand)) = operator else {
        return Ok(
            field_input_value(state, model, data_obj, field, FieldInputMode::Update)?
                .map(Assignment::Value),
        );
    };
    let Some(op) = atomic_operator_sql(operator) else {
        return Ok(
            field_input_value(state, model, data_obj, field, FieldInputMode::Update)?
                .map(Assignment::Value),
        );
    };

    if !accepts_arithmetic(field) {
        return Err(ProtocolError::InvalidParams(format!(
            "'{}' takes a number, so field '{}' does not support it",
            operator, field.logical_name
        )));
    }
    // The new value is only known once the statement has run, and a backend
    // without RETURNING finds the updated rows by the key it captured before
    // it: a moving key would leave the read-back looking for a row that no
    // longer exists.
    if model
        .primary_key
        .fields()
        .iter()
        .any(|name| *name == field.logical_name || *name == field.db_name)
    {
        return Err(ProtocolError::InvalidParams(format!(
            "'{}' cannot be applied to primary-key field '{}'",
            operator, field.logical_name
        )));
    }
    let decimal_operand = match (&field.field_type, operand.as_str()) {
        (ResolvedFieldType::Scalar(ScalarType::Decimal { .. }), Some(_)) => {
            json_to_value_field(operand, &field.field_type).ok()
        }
        _ => None,
    };
    if !operand.is_number() && decimal_operand.is_none() {
        return Err(ProtocolError::InvalidParams(format!(
            "'{}' on field '{}' takes a number",
            operator, field.logical_name
        )));
    }

    let operand = match decimal_operand {
        Some(value) => value,
        None => json_to_value_field(operand, &field.field_type)?,
    };
    if op == BinaryOp::Div
        && match &operand {
            Value::I32(0) | Value::I64(0) => true,
            Value::F32(number) => *number == 0.0,
            Value::F64(number) => *number == 0.0,
            Value::Decimal(number) => number.is_zero(),
            _ => false,
        }
    {
        return Err(ProtocolError::InvalidParams(format!(
            "'divide' on field '{}' requires a nonzero divisor",
            field.logical_name
        )));
    }
    let op = if op == BinaryOp::Div && matches!(operand, Value::I32(_) | Value::I64(_)) {
        BinaryOp::IntDiv
    } else {
        op
    };
    // SQLite stores a whole decimal as an integer and divides two integers as
    // integers, so `10.00 / 3` gave `3`.
    let operand = match operand {
        Value::Decimal(divisor)
            if op == BinaryOp::Div && state.provider() == DatabaseProvider::Sqlite =>
        {
            f64::try_from(divisor).map_or(Value::Decimal(divisor), Value::F64)
        }
        Value::WideDecimal(divisor)
            if op == BinaryOp::Div && state.provider() == DatabaseProvider::Sqlite =>
        {
            divisor
                .parse()
                .map_or(Value::WideDecimal(divisor), Value::F64)
        }
        operand => operand,
    };
    let result = Expr::Binary {
        left: Box::new(Expr::column(&field.db_name)),
        op,
        right: Box::new(Expr::param(operand)),
    };
    let result = if state.provider() == DatabaseProvider::Sqlite
        && let ResolvedFieldType::Scalar(scalar) = field.field_type
    {
        checked_sqlite_result(result, scalar)
    } else {
        result
    };
    Ok(Some(Assignment::Expr(result)))
}

/// Abort the statement when an arithmetic result is one the column cannot
/// hold: an integer past its declared width or promoted to a float, or a
/// decimal past its precision or at [`SQLITE_DECIMAL_LIMIT`].
///
/// A decimal result is rounded to the column's scale first, as PostgreSQL and
/// MySQL store it. An integer result is left as it is, since `ROUND` would
/// turn it into a float and drop the digits of a whole number past 2^53.
fn checked_sqlite_result(result: Expr, scalar: ScalarType) -> Expr {
    let result = match scalar {
        ScalarType::Decimal { scale, .. } => Expr::function_call(
            "COALESCE",
            vec![
                Expr::case_when(
                    Expr::function_call("TYPEOF", vec![result.clone()]).eq(Expr::param("integer")),
                    result.clone(),
                ),
                Expr::function_call("ROUND", vec![result, Expr::param(i64::from(scale))]),
            ],
        ),
        _ => result,
    };
    let non_integer = || {
        Expr::function_call("TYPEOF", vec![result.clone()])
            .ne(Expr::param("integer"))
            .and(result.clone().is_not_null())
    };
    let outside = |minimum: i32, maximum: i32| {
        non_integer()
            .or(result.clone().lt(Expr::param(minimum)))
            .or(result.clone().gt(Expr::param(maximum)))
    };
    let invalid = match scalar {
        ScalarType::SmallInt => outside(i16::MIN.into(), i16::MAX.into()),
        ScalarType::Int => outside(i32::MIN, i32::MAX),
        ScalarType::BigInt => non_integer(),
        ScalarType::Decimal { precision, scale } => {
            let bound = 10_f64
                .powi(
                    precision
                        .saturating_sub(scale)
                        .try_into()
                        .unwrap_or(i32::MAX),
                )
                .min(SQLITE_DECIMAL_LIMIT);
            Expr::function_call("ABS", vec![result.clone()]).ge(Expr::param(bound))
        }
        _ => return result,
    };
    // SQLite promotes integer overflow to REAL. ABS of its least signed
    // integer aborts the whole statement even when the target accepts NULL.
    let overflow = Expr::function_call("ABS", vec![Expr::param(i64::MIN)]);
    Expr::function_call("COALESCE", vec![Expr::case_when(invalid, overflow), result])
}

/// The current time to the microsecond, the precision PostgreSQL and MySQL
/// store: SQLite keeps the text as written, and nine fractional digits are
/// more than Python 3.9 and 3.10 read.
fn updated_at_now_value(field: &FieldIr) -> Value {
    let now = time::OffsetDateTime::now_utc();
    let now = now.replace_microsecond(now.microsecond()).unwrap_or(now);
    match field.field_type {
        ResolvedFieldType::Scalar(ScalarType::DateTimeTz) => Value::DateTimeTz(now),
        _ => Value::DateTime(time::PrimitiveDateTime::new(now.date(), now.time())),
    }
}

/// Whether a field is being written by an insert or by an update, which is
/// what decides where `updatedAt` and a function default take their value.
#[derive(Clone, Copy)]
pub(super) enum FieldInputMode {
    Create,
    Update,
}

pub(super) fn field_input_value(
    state: &EngineState,
    model: &ModelIr,
    data_obj: &JsonMap<String, JsonValue>,
    field: &FieldIr,
    mode: FieldInputMode,
) -> Result<Option<Value>, ProtocolError> {
    if field.is_updated_at {
        return match row_field_json(model, data_obj, field) {
            Some(json_val) if !json_val.is_null() => {
                Ok(Some(convert_field_input(state, json_val, field)?))
            }
            // On insert the column's `now()` default supplies the
            // value, so it comes from the same clock and the same statement as
            // a `@default(now())` sibling. Computing it here instead made
            // `updatedAt` older than `createdAt` on every row.
            _ => match mode {
                FieldInputMode::Create => Ok(None),
                FieldInputMode::Update => Ok(Some(updated_at_now_value(field))),
            },
        };
    }

    let Some(json_val) = row_field_json(model, data_obj, field) else {
        return Ok(None);
    };

    let operator = match list_operator(json_val, field)? {
        Some(list_operator) => Some(list_operator),
        None => atomic_operator(json_val, field)?,
    };
    let json_val = match operator {
        Some(("set", operand)) => operand,
        Some((operator, _)) => {
            return Err(ProtocolError::InvalidParams(match mode {
                FieldInputMode::Create => format!(
                    "'{}' derives the new value from the current one, and a create has none; write the value directly",
                    operator
                ),
                FieldInputMode::Update => format!(
                    "'{}' on field '{}' cannot be resolved here",
                    operator, field.logical_name
                ),
            }));
        }
        None => json_val,
    };

    if matches!(mode, FieldInputMode::Create)
        && json_val.is_null()
        && matches!(&field.default_value, Some(DefaultValue::Function(_)))
    {
        return Ok(None);
    }

    Ok(Some(convert_field_input(state, json_val, field)?))
}

/// Convert a single field's JSON input into a [`Value`], routing PostgreSQL
/// native composite-type fields through [`json_to_value_composite`](crate::conversion::json_to_value_composite) so they bind
/// as a record literal instead of an untyped text/JSON value. On backends that
/// store composites as JSON, the regular [`json_to_value_field`] path is used.
pub(super) fn convert_field_input(
    state: &EngineState,
    json_val: &JsonValue,
    field: &FieldIr,
) -> Result<Value, ProtocolError> {
    if field.is_array && !json_val.is_array() && !json_val.is_null() {
        return Err(list_input_error(field));
    }
    crate::conversion::ensure_scalar_input(
        json_val,
        &field.field_type,
        field.is_array,
        &field.logical_name,
    )?;
    if let ResolvedFieldType::CompositeType { type_name, .. } = &field.field_type
        && state.uses_native_composite_types()
        && field.storage_strategy != Some(StorageStrategy::Json)
        && !json_val.is_null()
        && let Some(composite) = state.schema().get_composite_type(type_name)
    {
        if field.is_array
            && let JsonValue::Array(items) = json_val
        {
            return items
                .iter()
                .map(|item| crate::conversion::json_to_value_composite(item, composite))
                .collect::<Result<_, _>>()
                .map(Value::Array);
        }
        return crate::conversion::json_to_value_composite(json_val, composite);
    }
    // Any JSON value is a document, a string or a number included. Converted on
    // its own, an array became a native array, which a `json` column rejects,
    // and a string raw text, which SQLite stored unquoted and could not read
    // back. A list field (`Json[]`) keeps the element-wise conversion.
    if !field.is_array
        && !json_val.is_null()
        && matches!(
            field.field_type,
            ResolvedFieldType::Scalar(ScalarType::Json | ScalarType::Jsonb)
        )
    {
        return Ok(Value::Json(json_val.clone()));
    }
    if let ResolvedFieldType::CompositeType { type_name, .. } = &field.field_type {
        ensure_composite_documents(json_val, field, type_name)?;
    }
    // A native array binds as an array of its element type, so each element is
    // converted as a value of the field. Converted as a whole, the list kept
    // decimals, timestamps and enum labels as text and turned a UUID-shaped
    // string into a `Uuid`, so it was bound as `text[]` or as JSON text. An
    // enum list stored as JSON is converted the same way, which checks each
    // label against the variants and stores the same text.
    if let (JsonValue::Array(items), ResolvedFieldType::Scalar(_) | ResolvedFieldType::Enum { .. }) =
        (json_val, &field.field_type)
        && field.is_array
        && (field.storage_strategy != Some(StorageStrategy::Json)
            || matches!(field.field_type, ResolvedFieldType::Enum { .. }))
    {
        return items
            .iter()
            .map(|item| {
                if !item.is_null()
                    && matches!(
                        field.field_type,
                        ResolvedFieldType::Scalar(ScalarType::Json | ScalarType::Jsonb)
                    )
                {
                    Ok(Value::Json(item.clone()))
                } else {
                    json_to_value_field(item, &field.field_type)
                }
            })
            .collect::<Result<_, _>>()
            .map(Value::Array);
    }
    let value = json_to_value_field(json_val, &field.field_type)?;
    if state.provider() == DatabaseProvider::Sqlite
        && let ResolvedFieldType::Scalar(ScalarType::Decimal { precision, scale }) =
            field.field_type
    {
        return sqlite_decimal(value, precision, scale, field);
    }
    Ok(value)
}

/// The magnitude from which a SQLite `Decimal` column may hold a value the
/// engine cannot read back. The column stores a 64-bit float, which reads
/// back as a decimal, a 96-bit integer with a scale, only below 2^96. SQLite
/// does not always round text to the nearest float, so the limit is the float
/// just below 2^96 rather than 2^96 itself.
const SQLITE_DECIMAL_LIMIT: f64 = 79_228_162_514_264_328_797_450_928_128.0;

/// A decimal written to a SQLite `Decimal(precision, scale)` column, which
/// the database stores as an integer or a float without applying the
/// precision or the scale.
///
/// The value is rounded to the scale, half away from zero, and refused past
/// the precision, as PostgreSQL and MySQL do. A value the column would not
/// keep as written is refused, where SQLite would round it to 15 significant
/// digits. What remains stays below [`SQLITE_DECIMAL_LIMIT`].
///
/// A [`Value::WideDecimal`] is rounded the same way from its text, and
/// refused if it is still too wide for `rust_decimal`.
fn sqlite_decimal(
    value: Value,
    precision: u32,
    scale: u32,
    field: &FieldIr,
) -> Result<Value, ProtocolError> {
    let whole_digits = precision.saturating_sub(scale);
    let written = |value: &Value| match value {
        Value::Decimal(decimal) => decimal.to_string(),
        Value::WideDecimal(text) => text.clone(),
        _ => String::new(),
    };
    let out_of_range = |value: &Value| {
        ProtocolError::InvalidParams(format!(
            "{} is out of range for Decimal({precision}, {scale}) field '{}': it must round to an absolute value less than 10^{whole_digits}",
            written(value),
            field.logical_name
        ))
    };
    let too_many_digits = |value: &Value| {
        ProtocolError::InvalidParams(format!(
            "{} has more digits than SQLite keeps for Decimal field '{}': it stores a decimal as a 64-bit float, which holds {} significant digits, unless it is a whole number that fits in 64 bits",
            written(value),
            field.logical_name,
            f64::DIGITS
        ))
    };
    let rounded = match &value {
        Value::Decimal(decimal) => {
            decimal.round_dp_with_strategy(scale, RoundingStrategy::MidpointAwayFromZero)
        }
        Value::WideDecimal(text) => match round_decimal_text(text, scale as usize) {
            Some(Value::Decimal(rounded)) => rounded,
            Some(Value::WideDecimal(rounded)) => {
                let whole = rounded.trim_start_matches('-').split('.').next();
                return Err(if whole.unwrap_or_default().len() > whole_digits as usize {
                    out_of_range(&value)
                } else {
                    too_many_digits(&value)
                });
            }
            _ => return Err(out_of_range(&value)),
        },
        _ => return Ok(value),
    };
    if let Some(bound) = 10_i128
        .checked_pow(whole_digits)
        .filter(|bound| *bound <= Decimal::MAX.mantissa())
        && rounded.abs() >= Decimal::from_i128_with_scale(bound, 0)
    {
        return Err(out_of_range(&value));
    }
    if !nautilus_connector::sqlite_keeps_decimal(&rounded) {
        return Err(too_many_digits(&value));
    }
    Ok(Value::Decimal(rounded))
}

/// Plain decimal text rounded to `scale` fractional digits, half away from
/// zero, as [`parse_decimal`] reads it.
///
/// Only the first dropped digit decides the rounding, so the text is rounded
/// exactly, where `rust_decimal` would round it to 28 digits first.
fn round_decimal_text(text: &str, scale: usize) -> Option<Value> {
    let (negative, unsigned) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    if fraction.len() <= scale {
        return parse_decimal(text);
    }

    let mut digits: Vec<u8> = whole.bytes().chain(fraction[..scale].bytes()).collect();
    if fraction.as_bytes()[scale] >= b'5' {
        match digits.iter().rposition(|digit| *digit != b'9') {
            Some(at) => {
                digits[at] += 1;
                digits[at + 1..].fill(b'0');
            }
            None => {
                digits.fill(b'0');
                digits.insert(0, b'1');
            }
        }
    }
    let split = digits.len() - scale;
    let mut rounded = String::with_capacity(digits.len() + 3);
    if negative {
        rounded.push('-');
    }
    if split == 0 {
        rounded.push('0');
    }
    rounded.extend(digits[..split].iter().map(|digit| char::from(*digit)));
    if scale > 0 {
        rounded.push('.');
        rounded.extend(digits[split..].iter().map(|digit| char::from(*digit)));
    }
    parse_decimal(&rounded)
}

/// Refuse a value of a composite field stored as JSON that is not an object of
/// the type, or a list of them.
///
/// Converted untyped, a string was bound as raw text, which SQLite stored
/// unquoted and then failed to read back on every query of the table.
fn ensure_composite_documents(
    json_val: &JsonValue,
    field: &FieldIr,
    type_name: &str,
) -> Result<(), ProtocolError> {
    let documents = match json_val {
        JsonValue::Null => return Ok(()),
        JsonValue::Array(items) if field.is_array => items.as_slice(),
        single => std::slice::from_ref(single),
    };
    match documents
        .iter()
        .find(|document| !document.is_object() && !document.is_null())
    {
        None => Ok(()),
        Some(document) => Err(ProtocolError::InvalidParams(format!(
            "Composite type '{type_name}' of field '{}' expects a JSON object, got {document}",
            field.logical_name
        ))),
    }
}

/// The generator of a field whose `@default` is one the engine fills in.
fn id_generator(field: &FieldIr) -> Option<IdGenerator> {
    match &field.default_value {
        Some(DefaultValue::Function(call)) => call.id_generator(),
        _ => None,
    }
}

/// The data of one inserted row with the identifiers the engine generates:
/// a `cuid()`, `nanoid()` or `ulid()` field the row leaves out or writes as
/// `null` gets a fresh value, under its field name.
///
/// It runs once per row, before anything reads the data, so the insert and
/// the read-back of a backend without `RETURNING` agree on the value.
pub(super) fn with_generated_ids<'a>(
    model: &ModelIr,
    data_obj: &'a JsonMap<String, JsonValue>,
) -> Cow<'a, JsonMap<String, JsonValue>> {
    let mut data = Cow::Borrowed(data_obj);
    for field in &model.fields {
        let Some(generator) = id_generator(field) else {
            continue;
        };
        if row_field_json(model, &data, field).is_some_and(|value| !value.is_null()) {
            continue;
        }
        let data = data.to_mut();
        data.remove(&field.db_name);
        data.insert(
            field.logical_name.clone(),
            JsonValue::String(crate::ids::generate(generator)),
        );
    }
    data
}

/// The rows of a `createMany` with [`with_generated_ids`] applied to each,
/// borrowed as they are when the model generates none.
pub(super) fn rows_with_generated_ids<'a>(
    model: &ModelIr,
    rows: &'a [JsonValue],
) -> Cow<'a, [JsonValue]> {
    if !model
        .fields
        .iter()
        .any(|field| id_generator(field).is_some())
    {
        return Cow::Borrowed(rows);
    }
    Cow::Owned(
        rows.iter()
            .map(|row| match row.as_object() {
                Some(data_obj) => {
                    JsonValue::Object(with_generated_ids(model, data_obj).into_owned())
                }
                None => row.clone(),
            })
            .collect(),
    )
}

/// The columns and bound values of one inserted row.
///
/// A field this leaves out is one the database fills itself, so its column
/// never reaches the statement at all.
pub(super) fn insert_columns(
    state: &EngineState,
    model: &ModelIr,
    data_obj: &JsonMap<String, JsonValue>,
) -> Result<(Vec<ColumnMarker>, Vec<Value>), ProtocolError> {
    let mut columns = Vec::with_capacity(model.fields.len());
    let mut values = Vec::with_capacity(model.fields.len());

    for field in &model.fields {
        if matches!(field.field_type, ResolvedFieldType::Relation(_)) {
            continue;
        }
        if let Some(value) =
            field_input_value(state, model, data_obj, field, FieldInputMode::Create)?
        {
            columns.push(field_marker(model, field));
            values.push(value);
        }
    }

    Ok((columns, values))
}

/// The `SET` entries of one update, including the `updatedAt` the caller did
/// not write.
pub(super) fn update_assignments(
    state: &EngineState,
    model: &ModelIr,
    data_obj: &JsonMap<String, JsonValue>,
) -> Result<Vec<(ColumnMarker, Assignment)>, ProtocolError> {
    let mut assignments = Vec::with_capacity(model.fields.len());

    for field in &model.fields {
        if matches!(field.field_type, ResolvedFieldType::Relation(_)) {
            continue;
        }
        if let Some(assignment) = field_assignment(state, model, data_obj, field)? {
            assignments.push((field_marker(model, field), assignment));
        }
    }

    Ok(assignments)
}
