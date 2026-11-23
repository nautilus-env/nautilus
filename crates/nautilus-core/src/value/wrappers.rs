//! Textual PostGIS and network scalar wrappers.

use serde::{Deserialize, Serialize};

/// A textual scalar whose serde representation stays a plain string.
macro_rules! string_newtype {
    ($(#[$meta:meta])* $name:ident, $what:literal) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            #[doc = concat!("Create a ", $what, " value from its textual representation.")]
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            /// Borrow the underlying textual representation.
            pub fn as_str(&self) -> &str {
                &self.0
            }

            /// Consume the wrapper and return the underlying textual representation.
            pub fn into_inner(self) -> String {
                self.0
            }
        }

        impl From<String> for $name {
            fn from(value: String) -> Self {
                Self(value)
            }
        }

        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self(value.to_string())
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                self.as_str()
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

string_newtype!(
    /// PostGIS `geometry` value represented as textual WKT/EWKT or EWKB hex.
    Geometry,
    "geometry"
);

string_newtype!(
    /// PostGIS `geography` value represented as textual WKT/EWKT or EWKB hex.
    Geography,
    "geography"
);

string_newtype!(
    /// PostgreSQL `inet` value: an IP host address with an optional netmask,
    /// in the text PostgreSQL writes (`192.168.0.1/24`, `::1`).
    Inet,
    "inet"
);

string_newtype!(
    /// PostgreSQL `cidr` value: an IP network, such as `10.0.0.0/8`.
    Cidr,
    "cidr"
);

/// The network scalars bind as text cast to their own type, as an extension
/// scalar does: PostgreSQL has no implicit cast from `text` to `inet`.
macro_rules! network_value {
    ($name:ident, $type_name:literal) => {
        impl From<$name> for super::Value {
            fn from(value: $name) -> Self {
                super::Value::Extension {
                    value: value.0,
                    type_name: $type_name.to_string(),
                }
            }
        }

        impl crate::FromValue for $name {
            fn from_value(value: &super::Value) -> crate::Result<Self> {
                match value {
                    super::Value::String(text) | super::Value::Extension { value: text, .. } => {
                        Ok(Self(text.clone()))
                    }
                    super::Value::Null => Err(crate::Error::TypeError(
                        concat!("NULL value for ", stringify!($name)).to_string(),
                    )),
                    other => Err(crate::Error::TypeError(format!(
                        concat!("expected ", stringify!($name), ", got {:?}"),
                        other
                    ))),
                }
            }
        }

        impl crate::ExtensionScalar for $name {}
    };
}

network_value!(Inet, "inet");
network_value!(Cidr, "cidr");
