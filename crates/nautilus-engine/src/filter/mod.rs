//! Query arguments: the components the planner consumes and the two ways a
//! request produces them.
//!
//! `types` holds the shapes, `json_args` reads the JSON `args` object of a
//! request and `typed_args` adapts the Rust client's typed arguments; the
//! remaining modules own one argument each — `where`, `orderBy`, `include` and
//! `select` — plus the checks that span several of them.

mod context;
mod enum_order;
mod include;
mod json_args;
mod ordering;
#[cfg(test)]
mod tests;
mod typed_args;
mod types;
mod validate;
mod where_filter;

pub use types::{
    IncludeNode, JoinTableInfo, OmitMap, QueryArgs, RelationInfo, RelationJoin, RelationMap,
    SourceSpec, VectorNearestQuery,
};

pub(crate) use context::SchemaContext;
pub(crate) use enum_order::EnumOrder;
pub(crate) use include::{RELATION_COUNT_KEY, parse_omit};
pub(crate) use json_args::{ensure_known_arg_keys, parse_source};
pub(crate) use ordering::{
    GroupByOrderItem, aggregate_call, parse_group_by_order_by, parse_having, parse_int,
};
pub(crate) use typed_args::selected_fields;
pub(crate) use types::{FieldTypeMap, FilterFieldType};
pub(crate) use validate::ensure_xml_comparable;
pub(crate) use where_filter::{balanced_conditions, parse_where_filter, qualify_filter_columns};
