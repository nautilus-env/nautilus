//! CRUD query handlers: findMany, findFirst, findUnique, create, createMany, update, delete
//! and their `*OrThrow` variants.

mod aggregation;
mod common;
pub(crate) mod include;
mod nested;
mod raw;
mod read;
mod routine;
mod source;
mod write;

pub(super) use aggregation::{
    handle_aggregate, handle_aggregate_typed, handle_group_by, handle_group_by_embedded,
    handle_group_by_typed,
};
pub(super) use raw::{handle_execute_raw, handle_query_raw};
pub(super) use read::{
    execute_explain_typed as handle_explain_typed,
    execute_find_many_typed as handle_find_many_typed,
    execute_find_unique_typed as handle_find_unique_typed, handle_count, handle_count_embedded,
    handle_count_typed, handle_explain, handle_find_first, handle_find_first_or_throw,
    handle_find_many, handle_find_many_embedded, handle_find_unique, handle_find_unique_or_throw,
};
pub(super) use routine::{handle_call_function, handle_call_procedure};
pub(super) use write::{
    handle_create, handle_create_embedded, handle_create_many, handle_create_many_embedded,
    handle_create_many_typed, handle_create_typed, handle_delete, handle_delete_many,
    handle_delete_many_typed, handle_update, handle_update_embedded, handle_update_many,
    handle_update_many_typed, handle_update_typed, handle_upsert, handle_upsert_embedded,
    handle_upsert_typed,
};
