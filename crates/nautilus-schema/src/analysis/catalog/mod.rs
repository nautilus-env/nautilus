//! What the language offers, described once for every reader.
//!
//! Completion and hover answer about the same scalar types, attributes and
//! configuration keys. Each of them is described here once — the label a
//! completion offers, the snippet it inserts, its one-line detail and the
//! documentation hover shows — so adding, renaming or documenting one touches
//! a single entry.
//!
//! These are descriptions of syntax and documentation. They carry no relation
//! rules and no SQL generation; where a capability is already decided
//! elsewhere, such as which provider supports a type, the catalog reads that
//! answer instead of restating it.

mod attributes;
mod config;
mod functions;
mod jobs;
mod types;

pub(super) use attributes::{
    AttributeDoc, FIELD_ATTRIBUTES, MODEL_ATTRIBUTES, field_attribute, model_attribute,
    type_attribute_map,
};
pub(super) use config::{CONFIG_FIELDS, ConfigBlock, config_field};
pub(super) use functions::{
    BUILTIN_LANGUAGES, FUNCTION_ATTRIBUTES, SECURITY_VALUES, SPECIAL_RETURN_TYPES,
    VOLATILITY_VALUES, ValueDoc, function_attribute, function_attribute_value, routine_keyword_doc,
    special_return_type,
};
pub(super) use jobs::{JOB_ATTRIBUTES, JOB_KEYWORD_DOC, SCHEDULE_EXAMPLES, job_attribute};
pub(super) use types::{SCALAR_TYPES, scalar_doc};
