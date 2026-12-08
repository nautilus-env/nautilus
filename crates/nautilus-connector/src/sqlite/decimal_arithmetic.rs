//! SQLite's arithmetic operators coerce fractional values to binary floats.
//! Keep the arithmetic and rounding in base ten, then return a value SQLite
//! can store as a 64-bit integer or a round-trippable float.

use std::ffi::c_int;
use std::ptr;
use std::str::FromStr;

use bigdecimal::num_bigint::BigInt;
use bigdecimal::{BigDecimal, RoundingMode, Signed, Zero};
use libsqlite3_sys as ffi;
use nautilus_core::{Value, parse_decimal};
use rust_decimal::Decimal;
use sqlx::SqliteConnection;

/// SQLite function used for checked atomic Decimal updates.
pub const SQLITE_DECIMAL_ARITHMETIC: &str = "nautilus_decimal_arithmetic";

pub(super) async fn register(conn: &mut SqliteConnection) -> Result<(), sqlx::Error> {
    let mut handle = conn.lock_handle().await?;
    // SAFETY: SQLx holds the worker lock while this handle is borrowed.
    // The callback is static and needs neither user data nor a destructor.
    let code = unsafe {
        ffi::sqlite3_create_function_v2(
            handle.as_raw_handle().as_ptr(),
            c"nautilus_decimal_arithmetic".as_ptr(),
            5,
            ffi::SQLITE_UTF8 | ffi::SQLITE_DETERMINISTIC | ffi::SQLITE_DIRECTONLY,
            ptr::null_mut(),
            Some(arithmetic),
            None,
            None,
            None,
        )
    };
    if code == ffi::SQLITE_OK {
        Ok(())
    } else {
        Err(sqlx::Error::Protocol(format!(
            "Could not register SQLite decimal arithmetic: {code}"
        )))
    }
}

unsafe extern "C" fn arithmetic(
    context: *mut ffi::sqlite3_context,
    count: c_int,
    values: *mut *mut ffi::sqlite3_value,
) {
    if count != 5 {
        return;
    }
    // SAFETY: SQLite owns the five values and the context for this invocation.
    // The Rust calculation stays inside catch_unwind at the C boundary.
    unsafe {
        let [left, right, op, precision, scale] = *values.cast::<[*mut ffi::sqlite3_value; 5]>();
        if ffi::sqlite3_value_type(left) == ffi::SQLITE_NULL {
            ffi::sqlite3_result_null(context);
            return;
        }
        let result = std::panic::catch_unwind(|| {
            let left = match ffi::sqlite3_value_type(left) {
                ffi::SQLITE_INTEGER => BigDecimal::from(ffi::sqlite3_value_int64(left)),
                ffi::SQLITE_FLOAT => {
                    // Display the stored float at its shortest round-trip precision.
                    BigDecimal::from_str(&ffi::sqlite3_value_double(left).to_string()).ok()?
                }
                _ => return None,
            };
            let text = ffi::sqlite3_value_text(right);
            if text.is_null() {
                return None;
            }
            let len = ffi::sqlite3_value_bytes(right) as usize;
            let bytes = std::slice::from_raw_parts(text, len);
            let text = std::str::from_utf8(bytes).ok()?;
            // Apply the same exponent limit as decimal values on the wire.
            parse_decimal(text)?;
            let right = BigDecimal::from_str(text).ok()?;
            let op = ffi::sqlite3_value_int(op);
            let precision = ffi::sqlite3_value_int64(precision);
            let scale = ffi::sqlite3_value_int64(scale);
            calculate(left, right, op, precision, scale)
        });
        match result {
            Ok(Some(Stored::Integer(value))) => ffi::sqlite3_result_int64(context, value),
            Ok(Some(Stored::Real(value))) => ffi::sqlite3_result_double(context, value),
            _ => ffi::sqlite3_result_error(
                context,
                c"integer overflow or precision loss in SQLite Decimal arithmetic".as_ptr(),
                -1,
            ),
        }
    }
}

enum Stored {
    Integer(i64),
    Real(f64),
}

fn calculate(
    left: BigDecimal,
    right: BigDecimal,
    op: c_int,
    precision: i64,
    scale: i64,
) -> Option<Stored> {
    let whole_digits = precision.checked_sub(scale)?;
    if whole_digits < 0 || scale < 0 {
        return None;
    }
    let result = match op {
        0 => left + right,
        1 => left - right,
        2 => left * right,
        3 => divide(left, right, scale)?,
        _ => return None,
    };
    let result = if result.fractional_digit_count() > scale {
        result.with_scale_round(scale, RoundingMode::HalfUp)
    } else {
        result
    }
    .normalized();
    if !result.is_zero() && result.digits() as i64 - result.fractional_digit_count() > whole_digits
    {
        return None;
    }
    let text = result.to_plain_string();
    let Value::Decimal(decimal) = parse_decimal(&text)? else {
        return None;
    };
    if !super::sqlite_keeps_decimal(&decimal) {
        return None;
    }
    if decimal.is_integer()
        && let Ok(integer) = i64::try_from(decimal)
    {
        return Some(Stored::Integer(integer));
    }
    text.parse().ok().map(Stored::Real)
}

fn divide(left: BigDecimal, right: BigDecimal, scale: i64) -> Option<BigDecimal> {
    if right.is_zero() {
        return None;
    }
    if left.is_zero() {
        return Some(left);
    }

    // Bound the work for a very large declared scale. After the input scale
    // difference, four places per divisor digit suffice to distinguish a
    // terminating quotient (factors of 2 or 5 only) from a recurring one.
    let max_scale = i64::from(Decimal::MAX_SCALE)
        + (left.fractional_digit_count() - right.fractional_digit_count()).abs()
        + 4 * right.digits() as i64;
    let places = scale.min(max_scale);
    let (mut numerator, left_scale) = left.into_bigint_and_scale();
    let (mut denominator, right_scale) = right.into_bigint_and_scale();
    let shift = places + right_scale - left_scale;
    let factor = BigInt::from(10).pow(shift.unsigned_abs().try_into().ok()?);
    if shift >= 0 {
        numerator *= factor;
    } else {
        denominator *= factor;
    }
    let mut quotient = &numerator / &denominator;
    let remainder = numerator % &denominator;
    if !remainder.is_zero() {
        if places < scale {
            return None;
        }
        if remainder.abs() * 2 >= denominator.abs() {
            quotient += if remainder.sign() == denominator.sign() {
                1
            } else {
                -1
            };
        }
    }
    Some(BigDecimal::new(quotient, places))
}
