//! `timestamp`, `timestamptz` and `date`, including `infinity` and `-infinity`.
//!
//! sqlx reads `infinity` as an out-of-range error, or with `time`'s
//! `large-dates` as a date in the year 294,277. Here it reads as the latest
//! value `time` holds, and `-infinity` as the earliest: no PostgreSQL column
//! holds either as a finite value, and the wire writes them back as
//! `infinity` and `-infinity`.

use sqlx::error::BoxDynError;
use sqlx::postgres::{PgTypeInfo, PgValueFormat, PgValueRef};
use sqlx::{Decode, Postgres, Type};
use time::{Date, Duration, PrimitiveDateTime};

use super::binary::PG_EPOCH;

/// A `timestamp`, or a `timestamptz` as its UTC time.
pub(super) struct PgTimestamp(pub(super) PrimitiveDateTime);

/// A `date`.
pub(super) struct PgDate(pub(super) Date);

impl Type<Postgres> for PgTimestamp {
    fn type_info() -> PgTypeInfo {
        PgTypeInfo::with_name("timestamp")
    }
}

impl Type<Postgres> for PgDate {
    fn type_info() -> PgTypeInfo {
        PgTypeInfo::with_name("date")
    }
}

impl<'r> Decode<'r, Postgres> for PgTimestamp {
    fn decode(value: PgValueRef<'r>) -> Result<Self, BoxDynError> {
        if value.format() == PgValueFormat::Text {
            return match value.as_str()? {
                "infinity" => Ok(Self(PrimitiveDateTime::MAX)),
                "-infinity" => Ok(Self(PrimitiveDateTime::MIN)),
                _ => <PrimitiveDateTime as Decode<Postgres>>::decode(value).map(Self),
            };
        }
        let micros = <i64 as Decode<Postgres>>::decode(value)?;
        timestamp_from_micros(micros).map(Self).map_err(Into::into)
    }
}

impl<'r> Decode<'r, Postgres> for PgDate {
    fn decode(value: PgValueRef<'r>) -> Result<Self, BoxDynError> {
        if value.format() == PgValueFormat::Text {
            return match value.as_str()? {
                "infinity" => Ok(Self(Date::MAX)),
                "-infinity" => Ok(Self(Date::MIN)),
                _ => <Date as Decode<Postgres>>::decode(value).map(Self),
            };
        }
        let days = <i32 as Decode<Postgres>>::decode(value)?;
        date_from_days(days).map(Self).map_err(Into::into)
    }
}

/// The binary `timestamp`: microseconds from 2000-01-01, with `i64::MAX` and
/// `i64::MIN` for `infinity` and `-infinity`.
pub(super) fn timestamp_from_micros(micros: i64) -> Result<PrimitiveDateTime, String> {
    match micros {
        i64::MAX => Ok(PrimitiveDateTime::MAX),
        i64::MIN => Ok(PrimitiveDateTime::MIN),
        _ => PG_EPOCH
            .midnight()
            .checked_add(Duration::microseconds(micros))
            .ok_or_else(|| format!("timestamp value is out of range: {micros} microseconds")),
    }
}

/// The binary `date`: days from 2000-01-01, with `i32::MAX` and `i32::MIN`
/// for `infinity` and `-infinity`.
///
/// A finite date past the year 999,999, or on its last day, which stands for
/// `infinity`, is out of range.
pub(super) fn date_from_days(days: i32) -> Result<Date, String> {
    match days {
        i32::MAX => Ok(Date::MAX),
        i32::MIN => Ok(Date::MIN),
        _ => PG_EPOCH
            .checked_add(Duration::days(i64::from(days)))
            .filter(|date| *date != Date::MAX)
            .ok_or_else(|| format!("date value is out of range: {days} days")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::{date, datetime};

    #[test]
    fn infinities_read_as_the_bounds_of_time() {
        assert_eq!(timestamp_from_micros(i64::MAX), Ok(PrimitiveDateTime::MAX));
        assert_eq!(timestamp_from_micros(i64::MIN), Ok(PrimitiveDateTime::MIN));
        assert_eq!(date_from_days(i32::MAX), Ok(Date::MAX));
        assert_eq!(date_from_days(i32::MIN), Ok(Date::MIN));
    }

    #[test]
    fn years_past_9999_and_before_one_are_read() {
        assert_eq!(
            timestamp_from_micros(252_455_616_000_000_000),
            Ok(datetime!(+10000-01-01 00:00))
        );
        assert_eq!(date_from_days(2_921_940), Ok(date!(+10000-01-01)));
        assert_eq!(date_from_days(-730_485), Ok(date!(0000 - 01 - 01)));
    }

    #[test]
    fn dates_time_cannot_hold_or_that_stand_for_infinity_are_out_of_range() {
        let last_day = i32::try_from((Date::MAX - PG_EPOCH).whole_days()).unwrap();
        for days in [last_day, last_day + 1, i32::MAX - 1] {
            assert_eq!(
                date_from_days(days),
                Err(format!("date value is out of range: {days} days"))
            );
        }
        assert_eq!(date_from_days(last_day - 1), Ok(date!(+999999-12-30)));
    }
}
