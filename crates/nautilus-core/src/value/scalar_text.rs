//! Scalar text shared by the tagged and plain codecs.

use serde::{Serialize, Serializer};

use super::datetime::IsoDateTime;

/// The wire spelling of a datetime: [`IsoDateTime`] marked as UTC.
pub(super) fn format_datetime(value: time::PrimitiveDateTime) -> String {
    format!("{}Z", IsoDateTime(value))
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
