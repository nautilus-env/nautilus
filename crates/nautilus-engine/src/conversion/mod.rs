//! Conversion between the wire JSON and the internal [`nautilus_core::Value`].
//!
//! Each direction has its own module: `input` builds query values from the
//! request, `normalize` applies the schema hints to a decoded row,
//! `serialize` writes every result back out as JSON, from rows and the
//! include children `hydrated` keeps with them, and `composite` owns the
//! PostgreSQL record literal on both sides. This file is only the facade.

mod composite;
mod extension;
pub(crate) mod hydrated;
mod input;
mod normalize;
mod serialize;

pub use composite::normalize_composite_value;
pub(crate) use composite::{CompositeSite, composite_document, json_to_value_composite};
pub(crate) use input::{compares_list_elements, list_element_values, raw_param_value};
pub use input::{ensure_scalar_input, holds_structured_json, json_to_value, json_to_value_field};
pub use normalize::{ValueHint, normalize_row_with_hints, normalize_rows_with_hints};
pub use serialize::{ResultRows, data_result};
pub(crate) use serialize::{count_result, mutation_result, result_json};

pub use crate::metadata::to_snake_case;
pub use nautilus_protocol::check_protocol_version;
