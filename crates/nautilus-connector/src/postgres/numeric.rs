//! `NUMERIC` as decimal text, which keeps every digit a column holds where
//! `rust_decimal::Decimal` rounds past 28 fractional digits and fails at 2^96.

use nautilus_core::Value;
use sqlx::encode::IsNull;
use sqlx::error::BoxDynError;
use sqlx::postgres::{
    PgArgumentBuffer, PgHasArrayType, PgTypeInfo, PgValueFormat, PgValueRef, Postgres,
};

use super::binary::decode_pg_numeric_text;

/// PostgreSQL's largest display scale, the most fractional digits a binary
/// `NUMERIC` carries.
const MAX_DISPLAY_SCALE: usize = 0x3FFF;

/// A PostgreSQL `NUMERIC` value as plain decimal text, such as `-12.50`.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct PgNumericText(pub(super) String);

impl PgNumericText {
    /// The value it reads as: a [`Value::Decimal`] when `rust_decimal` holds
    /// it exactly, a [`Value::WideDecimal`] otherwise, including `NaN`,
    /// `Infinity` and `-Infinity`.
    pub(super) fn into_value(self) -> Result<Value, String> {
        if matches!(self.0.as_str(), "NaN" | "Infinity" | "-Infinity") {
            return Ok(Value::WideDecimal(self.0));
        }
        nautilus_core::parse_decimal(&self.0)
            .ok_or_else(|| format!("'{}' is not a decimal number", self.0))
    }
}

impl sqlx::Type<Postgres> for PgNumericText {
    fn type_info() -> PgTypeInfo {
        <rust_decimal::Decimal as sqlx::Type<Postgres>>::type_info()
    }
}

impl PgHasArrayType for PgNumericText {
    fn array_type_info() -> PgTypeInfo {
        <rust_decimal::Decimal as PgHasArrayType>::array_type_info()
    }
}

impl sqlx::Decode<'_, Postgres> for PgNumericText {
    fn decode(value: PgValueRef<'_>) -> Result<Self, BoxDynError> {
        match value.format() {
            PgValueFormat::Binary => Ok(Self(decode_pg_numeric_text(value.as_bytes()?)?)),
            PgValueFormat::Text => Ok(Self(value.as_str()?.to_owned())),
        }
    }
}

impl sqlx::Encode<'_, Postgres> for PgNumericText {
    fn encode_by_ref(&self, buf: &mut PgArgumentBuffer) -> Result<IsNull, BoxDynError> {
        buf.extend(encode_pg_numeric(&self.0)?);
        Ok(IsNull::No)
    }
}

/// The binary `NUMERIC` form of plain decimal text: a digit count, the
/// weight of the first base-10000 digit, the sign, the display scale, then
/// the base-10000 digits without leading or trailing zero groups.
fn encode_pg_numeric(text: &str) -> Result<Vec<u8>, String> {
    let invalid = || format!("'{text}' is not plain decimal text");
    let (negative, unsigned) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    if whole.is_empty() && fraction.is_empty()
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return Err(invalid());
    }
    if fraction.len() > MAX_DISPLAY_SCALE {
        return Err(format!(
            "'{text}' has more than {MAX_DISPLAY_SCALE} fractional digits"
        ));
    }

    let whole = whole.trim_start_matches('0');
    let whole_groups = whole.len().div_ceil(4);
    let mut digits = Vec::with_capacity(whole_groups + fraction.len().div_ceil(4));
    let head = whole.len() - (whole_groups.saturating_sub(1)) * 4;
    if !whole.is_empty() {
        digits.push(group_value(&whole[..head]));
        digits.extend(whole.as_bytes()[head..].chunks(4).map(group_bytes));
    }
    digits.extend(fraction.as_bytes().chunks(4).map(|chunk| {
        let value = group_bytes(chunk);
        value * 10_i16.pow(4 - chunk.len() as u32)
    }));

    let mut weight = i64::try_from(whole_groups).map_err(|_| invalid())? - 1;
    let leading = digits.iter().take_while(|digit| **digit == 0).count();
    digits.drain(..leading);
    weight -= leading as i64;
    while digits.last() == Some(&0) {
        digits.pop();
    }
    if digits.is_empty() {
        weight = 0;
    }

    let count = i16::try_from(digits.len())
        .map_err(|_| format!("'{text}' has too many digits for a NUMERIC"))?;
    let weight =
        i16::try_from(weight).map_err(|_| format!("'{text}' has too many digits for a NUMERIC"))?;
    let sign: u16 = if negative && !digits.is_empty() {
        0x4000
    } else {
        0x0000
    };

    let mut out = Vec::with_capacity(8 + digits.len() * 2);
    out.extend(count.to_be_bytes());
    out.extend(weight.to_be_bytes());
    out.extend(sign.to_be_bytes());
    out.extend((fraction.len() as u16).to_be_bytes());
    for digit in digits {
        out.extend(digit.to_be_bytes());
    }
    Ok(out)
}

fn group_value(digits: &str) -> i16 {
    group_bytes(digits.as_bytes())
}

fn group_bytes(digits: &[u8]) -> i16 {
    digits
        .iter()
        .fold(0, |value, digit| value * 10 + i16::from(digit - b'0'))
}

#[cfg(test)]
mod tests {
    use super::{decode_pg_numeric_text, encode_pg_numeric};

    fn header(bytes: &[u8]) -> (i16, i16, u16, u16, Vec<i16>) {
        let word = |at: usize| [bytes[at], bytes[at + 1]];
        let count = i16::from_be_bytes(word(0));
        let digits = (0..count as usize)
            .map(|index| i16::from_be_bytes(word(8 + index * 2)))
            .collect();
        (
            count,
            i16::from_be_bytes(word(2)),
            u16::from_be_bytes(word(4)),
            u16::from_be_bytes(word(6)),
            digits,
        )
    }

    #[test]
    fn decimal_text_encodes_as_postgres_lays_out_a_numeric() {
        assert_eq!(
            header(&encode_pg_numeric("12345.678").unwrap()),
            (3, 1, 0x0000, 3, vec![1, 2345, 6780])
        );
        assert_eq!(
            header(&encode_pg_numeric("-0.00012").unwrap()),
            (2, -1, 0x4000, 5, vec![1, 2000])
        );
        assert_eq!(
            header(&encode_pg_numeric("100000000").unwrap()),
            (1, 2, 0x0000, 0, vec![1])
        );
        assert_eq!(
            header(&encode_pg_numeric("-0.000").unwrap()),
            (0, 0, 0x0000, 3, vec![])
        );
    }

    #[test]
    fn every_digit_survives_a_round_trip() {
        for text in [
            "0",
            "7",
            "-7",
            "12.50",
            "0.5",
            "1000",
            "10000",
            "0.0001",
            "-0.00000001",
            "79228162514264337593543950336",
            "123456789012345678901234567890123",
            "12345678901234567890.1234567891",
            "-123456789012345678901234567890.0000000000",
            "0.00000000000000000000000000000000000000015",
        ] {
            let encoded = encode_pg_numeric(text).unwrap();
            assert_eq!(decode_pg_numeric_text(&encoded).unwrap(), text);
        }
    }

    #[test]
    fn text_that_is_not_plain_decimal_is_refused() {
        for text in ["", "-", ".", "1e5", "+1", "1.2.3", "NaN", " 1"] {
            assert!(encode_pg_numeric(text).is_err(), "{text:?}");
        }
    }
}
