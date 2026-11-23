//! A PostgreSQL `interval` and its ISO 8601 duration spelling.

use std::fmt;
use std::str::FromStr;

const MICROS_PER_SECOND: i64 = 1_000_000;
const MICROS_PER_MINUTE: i64 = 60 * MICROS_PER_SECOND;
const MICROS_PER_HOUR: i64 = 60 * MICROS_PER_MINUTE;

/// A span of time as PostgreSQL stores it: months, days and microseconds.
///
/// The three parts stay separate because a month has no fixed number of days
/// and a day no fixed number of hours across a daylight-saving change:
/// `1 month` added to a date is not `30 days` added to it.
///
/// `Display` writes the ISO 8601 duration PostgreSQL prints with
/// `IntervalStyle = iso_8601` (`P1Y2M3DT4H5M6.5S`, `PT0S` for zero), and
/// `FromStr` reads that spelling back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Interval {
    /// Whole months; years are twelve of them.
    pub months: i32,
    /// Whole days; weeks are seven of them.
    pub days: i32,
    /// Hours, minutes, seconds and the fraction of a second, in microseconds.
    pub microseconds: i64,
}

impl Interval {
    /// An interval from its three stored parts.
    pub const fn new(months: i32, days: i32, microseconds: i64) -> Self {
        Self {
            months,
            days,
            microseconds,
        }
    }
}

/// Why a string is not an ISO 8601 interval.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseIntervalError(String);

impl fmt::Display for ParseIntervalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "'{}' is not an ISO 8601 interval such as P1Y2M3DT4H5M6S",
            self.0
        )
    }
}

impl std::error::Error for ParseIntervalError {}

impl fmt::Display for Interval {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Interval {
            months,
            days,
            microseconds,
        } = *self;
        if months == 0 && days == 0 && microseconds == 0 {
            return f.write_str("PT0S");
        }

        f.write_str("P")?;
        write_part(f, i64::from(months / 12), 'Y')?;
        write_part(f, i64::from(months % 12), 'M')?;
        write_part(f, i64::from(days), 'D')?;
        if microseconds == 0 {
            return Ok(());
        }

        f.write_str("T")?;
        write_part(f, microseconds / MICROS_PER_HOUR, 'H')?;
        write_part(f, microseconds % MICROS_PER_HOUR / MICROS_PER_MINUTE, 'M')?;
        let seconds = microseconds % MICROS_PER_MINUTE;
        if seconds != 0 {
            if seconds < 0 {
                f.write_str("-")?;
            }
            let seconds = seconds.unsigned_abs();
            let (whole, fraction) = (seconds / 1_000_000, seconds % 1_000_000);
            write!(f, "{whole}")?;
            if fraction != 0 {
                let digits = format!("{fraction:06}");
                write!(f, ".{}", digits.trim_end_matches('0'))?;
            }
            f.write_str("S")?;
        }
        Ok(())
    }
}

/// Serialized as its ISO 8601 text, the spelling it has on the wire.
impl serde::Serialize for Interval {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> serde::Deserialize<'de> for Interval {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

fn write_part(f: &mut fmt::Formatter<'_>, value: i64, unit: char) -> fmt::Result {
    if value == 0 {
        Ok(())
    } else {
        write!(f, "{value}{unit}")
    }
}

impl FromStr for Interval {
    type Err = ParseIntervalError;

    /// Read `P[nY][nM][nW][nD][T[nH][nM][n[.f]S]]`, each number optionally
    /// signed, as PostgreSQL accepts it. Only the seconds take a fraction,
    /// and digits past the microsecond are an error rather than rounded.
    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        parse_iso8601(raw).ok_or_else(|| ParseIntervalError(raw.to_string()))
    }
}

fn parse_iso8601(raw: &str) -> Option<Interval> {
    let body = raw.strip_prefix(['P', 'p'])?;
    let (date_part, time_part) = match body.find(['T', 't']) {
        Some(index) => (&body[..index], Some(&body[index + 1..])),
        None => (body, None),
    };
    if date_part.is_empty() && time_part.is_none_or(str::is_empty) {
        return None;
    }

    let mut months: i64 = 0;
    let mut days: i64 = 0;
    let mut order = 0;
    for (value, unit) in components(date_part)? {
        let (rank, value) = match unit {
            'Y' => (0, value.whole()?.checked_mul(12)?),
            'M' => (1, value.whole()?),
            'W' => (2, value.whole()?.checked_mul(7)?),
            'D' => (3, value.whole()?),
            _ => return None,
        };
        if rank < order {
            return None;
        }
        order = rank + 1;
        if rank < 2 {
            months = months.checked_add(value)?;
        } else {
            days = days.checked_add(value)?;
        }
    }

    let mut microseconds: i64 = 0;
    if let Some(time_part) = time_part {
        if time_part.is_empty() {
            return None;
        }
        let mut order = 0;
        for (value, unit) in components(time_part)? {
            let (rank, micros) = match unit {
                'H' => (0, value.whole()?.checked_mul(MICROS_PER_HOUR)?),
                'M' => (1, value.whole()?.checked_mul(MICROS_PER_MINUTE)?),
                'S' => (2, value.micros()?),
                _ => return None,
            };
            if rank < order {
                return None;
            }
            order = rank + 1;
            microseconds = microseconds.checked_add(micros)?;
        }
    }

    Some(Interval {
        months: i32::try_from(months).ok()?,
        days: i32::try_from(days).ok()?,
        microseconds,
    })
}

/// A signed number written before a unit letter.
struct Number<'a> {
    negative: bool,
    whole: &'a str,
    fraction: Option<&'a str>,
}

impl Number<'_> {
    fn whole(&self) -> Option<i64> {
        if self.fraction.is_some() {
            return None;
        }
        let value: i64 = self.whole.parse().ok()?;
        Some(if self.negative { -value } else { value })
    }

    fn micros(&self) -> Option<i64> {
        let whole: i64 = self.whole.parse().ok()?;
        let fraction = match self.fraction {
            None => 0,
            Some(digits) if digits.is_empty() || digits.len() > 6 => return None,
            Some(digits) => digits.parse::<i64>().ok()? * 10i64.pow(6 - digits.len() as u32),
        };
        let micros = whole
            .checked_mul(MICROS_PER_SECOND)?
            .checked_add(fraction)?;
        Some(if self.negative { -micros } else { micros })
    }
}

/// Split `1Y-2M3D` into its numbers and unit letters, in order.
fn components(raw: &str) -> Option<Vec<(Number<'_>, char)>> {
    let mut parts = Vec::new();
    let mut rest = raw;
    while !rest.is_empty() {
        let (negative, unsigned) = match rest.strip_prefix('-') {
            Some(after) => (true, after),
            None => (false, rest.strip_prefix('+').unwrap_or(rest)),
        };
        let digits = unsigned.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        let whole = &unsigned[..digits];
        let mut after = &unsigned[digits..];
        let mut fraction = None;
        if let Some(tail) = after.strip_prefix(['.', ',']) {
            let fraction_digits = tail.bytes().take_while(u8::is_ascii_digit).count();
            fraction = Some(&tail[..fraction_digits]);
            after = &tail[fraction_digits..];
        }
        let unit = after.chars().next()?.to_ascii_uppercase();
        parts.push((
            Number {
                negative,
                whole,
                fraction,
            },
            unit,
        ));
        rest = &after[unit.len_utf8()..];
    }
    Some(parts)
}

#[cfg(test)]
mod tests {
    use super::Interval;

    const HOUR: i64 = 3_600_000_000;

    #[test]
    fn display_matches_postgres_iso_8601_style() {
        let cases = [
            (Interval::new(0, 0, 0), "PT0S"),
            (
                Interval::new(14, 3, 4 * HOUR + 5 * 60_000_000 + 6_500_000),
                "P1Y2M3DT4H5M6.5S",
            ),
            (Interval::new(1, 0, 0), "P1M"),
            (Interval::new(0, 7, 0), "P7D"),
            (Interval::new(0, 0, 1), "PT0.000001S"),
            (Interval::new(0, 0, 90 * 60_000_000), "PT1H30M"),
            (
                Interval::new(-14, -1, -(2 * HOUR + 3 * 60_000_000 + 4_500_000)),
                "P-1Y-2M-1DT-2H-3M-4.5S",
            ),
            (Interval::new(0, 0, -500_000), "PT-0.5S"),
            (Interval::new(0, 1, -HOUR), "P1DT-1H"),
        ];
        for (interval, text) in cases {
            assert_eq!(interval.to_string(), text);
        }
    }

    #[test]
    fn every_displayed_interval_parses_back() {
        let samples = [
            Interval::new(0, 0, 0),
            Interval::new(14, 3, 4 * HOUR + 6_500_000),
            Interval::new(-14, -1, -(2 * HOUR + 4_500_000)),
            Interval::new(i32::MAX, i32::MIN, i64::MAX),
            Interval::new(i32::MIN, i32::MAX, i64::MIN + 1),
            Interval::new(0, 0, -1),
        ];
        for interval in samples {
            assert_eq!(interval.to_string().parse::<Interval>(), Ok(interval));
        }
    }

    #[test]
    fn parses_weeks_lowercase_and_signs() {
        assert_eq!("P2W".parse(), Ok(Interval::new(0, 14, 0)));
        assert_eq!("p1y1dt1h".parse(), Ok(Interval::new(12, 1, HOUR)));
        assert_eq!("P+1M-2D".parse(), Ok(Interval::new(1, -2, 0)));
        assert_eq!("PT1,25S".parse(), Ok(Interval::new(0, 0, 1_250_000)));
    }

    #[test]
    fn serde_uses_the_iso_8601_text() {
        let interval = Interval::new(1, 2, 3_600_000_000);
        let json = serde_json::to_string(&interval).unwrap();
        assert_eq!(json, "\"P1M2DT1H\"");
        assert_eq!(serde_json::from_str::<Interval>(&json).unwrap(), interval);
        assert!(serde_json::from_str::<Interval>("\"1 day\"").is_err());
    }

    #[test]
    fn rejects_what_is_not_an_iso_8601_interval() {
        for text in [
            "",
            "P",
            "PT",
            "1 day",
            "P1",
            "P1X",
            "P1.5D",
            "PT1.1234567S",
            "P1D2Y",
            "PT1S2M",
            "P1DT",
            "P99999999999M",
            "PT1H 1M",
        ] {
            assert!(
                text.parse::<Interval>().is_err(),
                "{text:?} should be rejected"
            );
        }
    }
}
