//! The text form of dates and times, shared by the wire codecs, the connector
//! and the migration history.
//!
//! The spellings, written and read, are the ones chrono produced and accepted
//! before Nautilus moved to `time`, so clients and stored values see no change.

use std::fmt;

use time::{Date, Duration, Month, PrimitiveDateTime, Time};

/// `YYYY-MM-DD`, with a sign before the year only when it is negative.
#[derive(Debug, Clone, Copy)]
pub struct IsoDate(pub Date);

/// `HH:MM:SS`, followed by a fraction only when there is one: the shortest of
/// 3, 6 or 9 digits that keeps every nanosecond.
#[derive(Debug, Clone, Copy)]
pub struct IsoTime(pub Time);

/// [`IsoDate`] and [`IsoTime`] joined by `T`.
#[derive(Debug, Clone, Copy)]
pub struct IsoDateTime(pub PrimitiveDateTime);

impl fmt::Display for IsoDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let year = self.0.year();
        if year < 0 {
            write!(f, "-{:04}", -year)?;
        } else {
            write!(f, "{year:04}")?;
        }
        write!(f, "-{:02}-{:02}", u8::from(self.0.month()), self.0.day())
    }
}

impl fmt::Display for IsoTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (hour, minute, second, nanos) = self.0.as_hms_nano();
        write!(f, "{hour:02}:{minute:02}:{second:02}")?;
        if nanos == 0 {
            Ok(())
        } else if nanos % 1_000_000 == 0 {
            write!(f, ".{:03}", nanos / 1_000_000)
        } else if nanos % 1_000 == 0 {
            write!(f, ".{:06}", nanos / 1_000)
        } else {
            write!(f, ".{nanos:09}")
        }
    }
}

impl fmt::Display for IsoDateTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}T{}", IsoDate(self.0.date()), IsoTime(self.0.time()))
    }
}

/// Parse the datetime spellings accepted across the stack: RFC-3339, or an
/// ISO-8601 date and time separated by `T` or a space, with an optional
/// fractional part.
///
/// An RFC-3339 offset is applied, so the result is the UTC time. Both the wire
/// codec and the schema-aware row normalizers read the same spellings, so this
/// is the single place that decides which ones are valid.
pub fn parse_datetime(raw: &str) -> Option<PrimitiveDateTime> {
    parse_rfc3339(raw)
        .or_else(|| parse_naive(raw, Separator::T))
        .or_else(|| parse_naive(raw, Separator::Whitespace))
}

/// RFC-3339 as chrono read it: a fixed `YYYY-MM-DD?HH:MM:SS` whose separator is
/// `T`, `t` or a space, an optional fraction of any length (digits past the
/// ninth are dropped), then `Z`, `z` or a `±HH:MM` offset below a day.
fn parse_rfc3339(raw: &str) -> Option<PrimitiveDateTime> {
    let bytes = raw.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    let digit = |index: usize| {
        let byte = bytes[index];
        byte.is_ascii_digit().then(|| byte - b'0')
    };
    let pair = |index: usize| Some(digit(index)? * 10 + digit(index + 1)?);
    let year = i32::from(pair(0)?) * 100 + i32::from(pair(2)?);
    let separators = [(4, b'-'), (7, b'-'), (13, b':'), (16, b':')];
    if separators.iter().any(|&(index, byte)| bytes[index] != byte)
        || !matches!(bytes[10], b'T' | b't' | b' ')
    {
        return None;
    }
    let date = calendar_date(i64::from(year), pair(5)?, pair(8)?)?;
    let (hour, minute, second) = (pair(11)?, pair(14)?, pair(17)?);

    // The first 19 bytes are ASCII once their digits are checked, so the
    // slice cannot split a character.
    let mut rest = &raw[19..];
    let mut nanos = 0;
    if let Some(fraction) = rest.strip_prefix('.') {
        (nanos, rest) = parse_fraction(fraction)?;
    }
    let time = Time::from_hms_nano(hour, minute, second, nanos).ok()?;
    let (offset_seconds, rest) = parse_offset(rest)?;
    if !rest.is_empty() {
        return None;
    }
    PrimitiveDateTime::new(date, time).checked_sub(Duration::seconds(offset_seconds))
}

/// `Z`, `z`, or a sign (`+`, `-` or U+2212), two hour digits, `:` and two minute
/// digits; the offset must stay below one day.
fn parse_offset(raw: &str) -> Option<(i64, &str)> {
    if let Some(rest) = raw.strip_prefix(['Z', 'z']) {
        return Some((0, rest));
    }
    let (negative, rest) = match raw.strip_prefix('+') {
        Some(rest) => (false, rest),
        None => (true, raw.strip_prefix(['-', '\u{2212}'])?),
    };
    let bytes = rest.as_bytes();
    if bytes.len() < 5 || bytes[2] != b':' {
        return None;
    }
    let digits = [bytes[0], bytes[1], bytes[3], bytes[4]];
    if !digits.iter().all(u8::is_ascii_digit) || digits[2] > b'5' {
        return None;
    }
    let [h1, h2, m1, m2] = digits.map(|byte| i64::from(byte - b'0'));
    let seconds = (h1 * 10 + h2) * 3600 + (m1 * 10 + m2) * 60;
    if seconds >= 86_400 {
        return None;
    }
    Some((if negative { -seconds } else { seconds }, &rest[5..]))
}

/// One to nine digits scaled to nanoseconds; further digits are skipped.
fn parse_fraction(raw: &str) -> Option<(u32, &str)> {
    let (value, consumed, rest) = parse_digits(raw, 1, 9)?;
    let nanos = u32::try_from(value).ok()? * 10u32.pow(9 - consumed as u32);
    Some((nanos, rest.trim_start_matches(|c: char| c.is_ascii_digit())))
}

#[derive(Clone, Copy)]
enum Separator {
    T,
    Whitespace,
}

/// `%Y-%m-%dT%H:%M:%S%.f` (or with a space for `T`) as chrono's `strftime`
/// parser read it: whitespace is skipped before every number, a field takes
/// one or two digits (one to four for an unsigned year, any number after a
/// sign), and the fraction is optional.
fn parse_naive(raw: &str, separator: Separator) -> Option<PrimitiveDateTime> {
    let (year, rest) = parse_year(raw)?;
    let rest = rest.strip_prefix('-')?;
    let (month, rest) = parse_field(rest)?;
    let rest = rest.strip_prefix('-')?;
    let (day, rest) = parse_field(rest)?;
    let rest = match separator {
        Separator::T => rest.strip_prefix('T')?,
        Separator::Whitespace => rest.trim_start(),
    };
    let (hour, rest) = parse_field(rest)?;
    let rest = rest.strip_prefix(':')?;
    let (minute, rest) = parse_field(rest)?;
    let rest = rest.strip_prefix(':')?;
    let (second, mut rest) = parse_field(rest)?;
    let mut nanos = 0;
    if let Some(fraction) = rest.strip_prefix('.') {
        (nanos, rest) = parse_fraction(fraction)?;
    }
    if !rest.is_empty() {
        return None;
    }
    let date = calendar_date(year, month, day)?;
    let time = Time::from_hms_nano(hour, minute, second, nanos).ok()?;
    Some(PrimitiveDateTime::new(date, time))
}

fn parse_year(raw: &str) -> Option<(i64, &str)> {
    let raw = raw.trim_start();
    if let Some(digits) = raw.strip_prefix('-') {
        let (value, _, rest) = parse_digits(digits, 1, usize::MAX)?;
        Some((-value, rest))
    } else if let Some(digits) = raw.strip_prefix('+') {
        let (value, _, rest) = parse_digits(digits, 1, usize::MAX)?;
        Some((value, rest))
    } else {
        let (value, _, rest) = parse_digits(raw, 1, 4)?;
        Some((value, rest))
    }
}

fn parse_field(raw: &str) -> Option<(u8, &str)> {
    let (value, _, rest) = parse_digits(raw.trim_start(), 1, 2)?;
    Some((u8::try_from(value).ok()?, rest))
}

/// Between `min` and `max` leading ASCII digits: their value, how many were
/// read and what follows them.
fn parse_digits(raw: &str, min: usize, max: usize) -> Option<(i64, usize, &str)> {
    let consumed = raw.bytes().take(max).take_while(u8::is_ascii_digit).count();
    if consumed < min {
        return None;
    }
    let value = raw[..consumed].bytes().try_fold(0i64, |value, byte| {
        value.checked_mul(10)?.checked_add(i64::from(byte - b'0'))
    })?;
    Some((value, consumed, &raw[consumed..]))
}

fn calendar_date(year: i64, month: u8, day: u8) -> Option<Date> {
    Date::from_calendar_date(i32::try_from(year).ok()?, Month::try_from(month).ok()?, day).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> PrimitiveDateTime {
        parse_datetime(text).unwrap_or_else(|| panic!("{text:?} should parse"))
    }

    #[test]
    fn fractions_use_the_shortest_of_three_six_or_nine_digits() {
        let base = at("2026-01-02T03:04:05");
        let cases = [
            (0, "2026-01-02T03:04:05"),
            (120_000_000, "2026-01-02T03:04:05.120"),
            (123_456_000, "2026-01-02T03:04:05.123456"),
            (1, "2026-01-02T03:04:05.000000001"),
        ];
        for (nanos, text) in cases {
            let value = base.replace_nanosecond(nanos).unwrap();
            assert_eq!(IsoDateTime(value).to_string(), text);
        }
    }

    #[test]
    fn years_before_one_carry_a_sign() {
        assert_eq!(
            IsoDate(at("-0044-03-15 12:00:00").date()).to_string(),
            "-0044-03-15"
        );
        assert_eq!(
            IsoDate(at("0000-01-01T00:00:00").date()).to_string(),
            "0000-01-01"
        );
    }

    #[test]
    fn rfc3339_offsets_are_applied() {
        assert_eq!(at("2026-01-02T03:04:05+02:30"), at("2026-01-02T00:34:05"));
        assert_eq!(at("2026-01-02t03:04:05.5z"), at("2026-01-02T03:04:05.500"));
        assert_eq!(
            at("2026-01-02 23:30:00\u{2212}01:00"),
            at("2026-01-03T00:30:00")
        );
        assert_eq!(
            at("2026-01-02T03:04:05.1234567891234Z"),
            at("2026-01-02T03:04:05.123456789")
        );
    }

    #[test]
    fn naive_spellings_are_lenient_like_strftime() {
        assert_eq!(at("2026-1-2 3:4:5"), at("2026-01-02T03:04:05"));
        assert_eq!(at(" 2026-01-02T 03:04:05"), at("2026-01-02T03:04:05"));
        assert_eq!(
            at("2026-01-02   03:04:05.25"),
            at("2026-01-02T03:04:05.250")
        );
    }

    #[test]
    fn malformed_or_impossible_values_are_rejected() {
        for text in [
            "",
            "2026-01-02",
            "2026-01-02T03:04",
            "2026-02-30T00:00:00",
            "2026-01-02T24:00:00",
            "2026-01-02T23:59:60Z",
            "2026-01-02T03:04:05+24:00",
            "2026-01-02T03:04:05+0200",
            "2026-01-02T03:04:05.",
            "2026-01-02T03:04:05 ",
            "2026-01-02t03:04:05",
            "20260-01-02T03:04:05",
            "+99999-01-01T00:00:00",
            "2026-01-02T03:04:0\u{2212}01:00",
        ] {
            assert_eq!(parse_datetime(text), None, "{text:?}");
        }
    }
}
