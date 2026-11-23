//! Scalar text shared by the tagged and plain codecs.

use serde::{Serialize, Serializer};

use super::datetime::{IsoDateTime, utc_wall_time};

/// The wire spelling of a datetime: [`IsoDateTime`] marked as UTC.
pub(super) fn format_datetime(value: time::PrimitiveDateTime) -> String {
    format!("{}Z", IsoDateTime(value))
}

/// The wire spelling of an instant: its UTC time, as [`format_datetime`].
pub(super) fn format_datetime_tz(value: time::OffsetDateTime) -> String {
    format_datetime(utc_wall_time(value))
}

/// The `f64` written in the same decimal digits as `value`.
///
/// Widening the bits instead turns `0.1f32` into `0.10000000149011612`, a
/// number nobody wrote. `None` for NaN and the infinities, which JSON cannot
/// carry.
pub(super) fn widen_f32(value: f32) -> Option<f64> {
    if !value.is_finite() {
        return None;
    }
    value.to_string().parse().ok()
}

/// Serializes a `Display` value as a JSON string without an intermediate `String`.
pub(super) struct DisplayString<T>(pub(super) T);

impl<T: std::fmt::Display> Serialize for DisplayString<T> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.collect_str(&self.0)
    }
}

/// Serializes a datetime in the wire format of [`format_datetime`] without an
/// intermediate `String`.
pub(super) struct DateTimeString(pub(super) time::PrimitiveDateTime);

impl Serialize for DateTimeString {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.collect_str(&format_args!("{}Z", IsoDateTime(self.0)))
    }
}

/// Serializes bytes as a standard-alphabet base64 string without an
/// intermediate `String`.
pub(super) struct Base64String<'a>(pub(super) &'a [u8]);

impl Serialize for Base64String<'_> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.collect_str(&base64::display::Base64Display::new(
            self.0,
            &base64::engine::general_purpose::STANDARD,
        ))
    }
}
