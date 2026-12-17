//! # Nautilus Migrate
//!
//! Schema migrations for Nautilus ORM.
//!
//! This crate provides tools for:
//! - Converting schema IR to SQL DDL
//! - Tracking applied migrations
//! - Applying and rolling back migrations
//! - Generating migration files

#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![warn(unreachable_pub)]

mod applier;
mod apply;
mod change;
mod composite_fields;
mod ddl;
mod enum_labels;
mod error;
mod executor;
mod file_store;
mod functions;
mod jobs;
mod lock;
mod migration;
mod mysql_keys;
mod normalize;
mod plan;
mod privileges;
mod provider;
mod reverse;
mod serializer;
mod tracker;
mod triggers;
mod utils;

pub mod diff;
pub mod inspector;
pub mod live;

pub use applier::DiffApplier;
pub use apply::{ApplyFailure, ApplyOutcome, ApplyPhase, GroupStatus, plan_apply_phases};
pub use ddl::{DatabaseProvider, DdlGenerator};
pub use diff::{
    Change, ChangeDescription, ChangeRisk, SchemaDiff, change_risk, order_changes_for_apply,
};
pub use enum_labels::{
    EnumLabelRename, EnumRenamePlan, RenameDestination, StrayEnumLabels, plan_enum_label_renames,
    unrenamed_stray_labels, validate_enum_label_renames,
};
pub use error::{MigrationError, Result};
pub use executor::{MigrationExecutor, MigrationSession};
pub use file_store::MigrationFileStore;
pub use functions::{
    LiveFunction, LiveFunctionArg, ProbedSignature, RoutineDefault, RoutineRef, normalize_body,
};
pub use inspector::SchemaInspector;
pub use jobs::{LiveJob, check_pg_cron_jobs};
pub use live::{
    LiveColumn, LiveCompositeField, LiveCompositeType, LiveExtension, LiveIndex, LiveSchema,
    LiveTable, model_table,
};
pub use migration::{Migration, MigrationDirection, MigrationStatus};
pub use mysql_keys::check_mysql_key_widths;
pub use plan::{
    ApplyPlan, ChangeSqlPlan, PlannedChange, PlannedPhase, ReversalPlan, RollbackBehavior,
    TransactionRequirement,
};
pub use privileges::{
    DefaultPrivileges, LivePrivileges, PgPrivilege, RolePrivileges, SequencePrivileges,
    TablePrivileges,
};
pub use serializer::{
    PullNameCase, PullNamingOptions, serialize_live_schema, serialize_live_schema_with_options,
};
pub use tracker::{MigrationDrift, MigrationTracker};
pub use triggers::{LiveTrigger, TriggerMode};
pub use utils::requires_own_transaction;
