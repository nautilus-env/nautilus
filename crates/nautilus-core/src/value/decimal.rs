//! Decimal text read exactly, into [`Value::Decimal`] when it fits and
//! [`Value::WideDecimal`] when it does not.

use rust_decimal::Decimal;

use super::Value;

/// The largest exponent magnitude [`parse_decimal`] expands, as many digits
/// as PostgreSQL's widest declared `NUMERIC(1000, s)` holds.
const MAX_EXPONENT: i64 = 1000;

/// Read decimal text such as `"12.50"`, `"-3"`, `".5"` or `"1.5e-3"` exactly.
///
/// The value is a [`Value::Decimal`] when `rust_decimal` holds it without
/// rounding, and a [`Value::WideDecimal`] in plain notation otherwise: past
/// 28 fractional digits, or at 2^96 or more. Fractional zeros past the 28th
/// are dropped first, so `"1.5"` followed by 40 zeros is a `Decimal`.
///
/// `None` for text that is not a decimal number, and for an exponent past
/// ±1000.
pub fn parse_decimal(text: &str) -> Option<Value> {
    let (negative, unsigned) = match text.as_bytes().first()? {
        b'-' => (true, &text[1..]),
        b'+' => (false, &text[1..]),
        _ => (false, text),
    };
    let (mantissa, exponent) = match unsigned.find(['e', 'E']) {
        Some(at) => (&unsigned[..at], parse_exponent(&unsigned[at + 1..])?),
        None => (unsigned, 0),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if whole.is_empty() && fraction.is_empty()
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }

    let mut digits = String::with_capacity(whole.len() + fraction.len());
    digits.push_str(whole);
    digits.push_str(fraction);
    let digits = digits.trim_start_matches('0');
    let scale = fraction.len() as i64 - exponent;
    Some(exact_decimal(negative, digits, scale))
}

fn parse_exponent(text: &str) -> Option<i64> {
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let exponent: i64 = text.parse().ok()?;
    (-MAX_EXPONENT..=MAX_EXPONENT)
        .contains(&exponent)
        .then_some(exponent)
}

/// The value `digits × 10^-scale`, where `digits` has no leading zeros.
fn exact_decimal(negative: bool, digits: &str, scale: i64) -> Value {
    let max_scale = i64::from(Decimal::MAX_SCALE);
    if digits.is_empty() {
        return Value::Decimal(Decimal::new(0, scale.clamp(0, max_scale) as u32));
    }

    let mut digits = digits.to_owned();
    if scale < 0 {
        digits.extend(std::iter::repeat_n('0', scale.unsigned_abs() as usize));
    }
    let mut scale = scale.max(0);
    while scale > max_scale && digits.ends_with('0') {
        digits.pop();
        scale -= 1;
    }

    if scale <= max_scale
        && let Ok(mantissa) = digits.parse::<i128>()
        && let Ok(decimal) = Decimal::try_from_i128_with_scale(
            if negative { -mantissa } else { mantissa },
            scale as u32,
        )
    {
        return Value::Decimal(decimal);
    }

    let scale = scale as usize;
    let mut text = String::with_capacity(digits.len().max(scale) + 3);
    if negative {
        text.push('-');
    }
    if digits.len() > scale {
        let (whole, fraction) = digits.split_at(digits.len() - scale);
        text.push_str(whole);
        if !fraction.is_empty() {
            text.push('.');
            text.push_str(fraction);
        }
    } else {
        text.push_str("0.");
        text.extend(std::iter::repeat_n('0', scale - digits.len()));
        text.push_str(&digits);
    }
    Value::WideDecimal(text)
}

#[cfg(test)]
mod tests {
    use rust_decimal::Decimal;

    use super::parse_decimal;
    use crate::Value;

    fn decimal(text: &str) -> Value {
        Value::Decimal(text.parse::<Decimal>().unwrap())
    }

    fn wide(text: &str) -> Value {
        Value::WideDecimal(text.to_owned())
    }

    #[test]
    fn values_rust_decimal_holds_are_decimals() {
        for (text, expected) in [
            ("12.50", "12.50"),
            ("-3", "-3"),
            ("+7", "7"),
            (".5", "0.5"),
            ("5.", "5"),
            ("007.10", "7.10"),
            ("1.5e3", "1500"),
            ("1.5E-3", "0.0015"),
            ("-0.00", "0.00"),
            (
                "79228162514264337593543950335",
                "79228162514264337593543950335",
            ),
            (
                "0.1234567890123456789012345678",
                "0.1234567890123456789012345678",
            ),
        ] {
            let parsed = parse_decimal(text);
            assert_eq!(parsed, Some(decimal(expected)), "{text}");
            assert_eq!(parsed.unwrap().to_json_plain(), expected, "{text}");
        }
    }

    #[test]
    fn fractional_zeros_past_the_28th_are_dropped() {
        let text = format!("1.5{}", "0".repeat(40));
        assert_eq!(
            parse_decimal(&text),
            Some(decimal("1.5000000000000000000000000000"))
        );
        assert_eq!(
            parse_decimal(&format!("0.{}", "0".repeat(40))),
            Some(decimal("0"))
        );
    }

    #[test]
    fn values_past_rust_decimal_keep_every_digit() {
        for (text, expected) in [
            (
                "79228162514264337593543950336",
                "79228162514264337593543950336",
            ),
            (
                "12345678901234567890.1234567891",
                "12345678901234567890.1234567891",
            ),
            ("-1e30", "-1000000000000000000000000000000"),
            ("1e-29", "0.00000000000000000000000000001"),
            (
                "0.12345678901234567890123456789",
                "0.12345678901234567890123456789",
            ),
            (
                "123456789012345678901234567890.0000000000",
                "123456789012345678901234567890.0000000000",
            ),
            ("1.5e-40", "0.00000000000000000000000000000000000000015"),
        ] {
            assert_eq!(parse_decimal(text), Some(wide(expected)), "{text}");
        }
    }

    #[test]
    fn text_that_is_not_a_decimal_is_refused() {
        for text in [
            "",
            "-",
            "+",
            ".",
            "e5",
            "1e",
            "1e+",
            "1.2.3",
            "1_000",
            " 1",
            "1 ",
            "abc",
            "0x10",
            "NaN",
            "Infinity",
            "1e1001",
            "1e-1001",
            "1e-9223372036854775808",
            "--1",
        ] {
            assert_eq!(parse_decimal(text), None, "{text:?}");
        }
        assert!(parse_decimal("1e1000").is_some());
    }
}
