//! The individual schema changes a diff produces, their risk classification,
//! and how they are described to the user.

use nautilus_schema::ir::{
    FieldIr, FunctionIr, IndexColumnOrder, IndexKind, JobIr, ModelIr, PolicyIr, PolicyKind,
    RowLevelSecurity, TriggerIr,
};

use nautilus_core::TableName;

use crate::functions::{LiveFunction, RoutineRef, normalize_body};
use crate::jobs::LiveJob;
use crate::privileges::{
    DefaultPrivileges, TablePrivileges, describe_privileges, plan_privileges, takes_away,
};
use crate::triggers::{LiveTrigger, TriggerMode};

/// A single schema change between the live database and the target schema.
#[derive(Debug, Clone)]
pub enum Change {
    /// A model exists in the target schema but has no corresponding table in
    /// the live database.
    NewTable(ModelIr),

    /// A table exists in the live database but has no corresponding model in
    /// the target schema.
    DroppedTable {
        /// DB table name.
        name: TableName,
    },

    /// A scalar field exists in the target model but the corresponding column
    /// is missing from the live table.
    AddedColumn {
        /// DB table name.
        table: TableName,
        /// Target field IR (contains `db_name`, type info, etc.).
        field: FieldIr,
    },

    /// A column exists in the live table but has no corresponding scalar field
    /// in the target model.
    DroppedColumn {
        /// DB table name.
        table: TableName,
        /// DB column name.
        column: String,
    },

    /// The SQL type of an existing column does not match the target field type.
    TypeChanged {
        /// DB table name.
        table: TableName,
        /// DB column name.
        column: String,
        /// Current live SQL type (normalised, lower-cased).
        from: String,
        /// Target SQL type (from schema, normalised, lower-cased).
        to: String,
    },

    /// The nullability of an existing column differs from the target field.
    NullabilityChanged {
        /// DB table name.
        table: TableName,
        /// DB column name.
        column: String,
        /// `true` when the target requires `NOT NULL` (column is becoming
        /// required); `false` when the target allows `NULL`.
        now_required: bool,
    },

    /// The column's database-generated identity differs from the target.
    ///
    /// MySQL only: `AUTO_INCREMENT` is a column attribute there, so a table
    /// created before the generator emitted it keeps a plain integer key that
    /// rejects every insert without an explicit id.
    AutoIncrementChanged {
        /// DB table name.
        table: TableName,
        /// DB column name.
        column: String,
        /// `true` when the target wants the database to generate the values.
        enabled: bool,
    },

    /// The DEFAULT expression of an existing column differs from the target.
    DefaultChanged {
        /// DB table name.
        table: TableName,
        /// DB column name.
        column: String,
        /// Current live default (lower-cased), or `None`.
        from: Option<String>,
        /// Target default (lower-cased), or `None`.
        to: Option<String>,
    },

    /// The primary-key columns, or their order, have changed.
    PrimaryKeyChanged {
        /// DB table name.
        table: TableName,
    },

    /// A new index (defined in the target schema) is not present in the live
    /// database.
    IndexAdded {
        /// DB table name.
        table: TableName,
        /// DB column names that form the index key, in key order.
        columns: Vec<String>,
        /// Key order of each column, at the same position; a missing entry
        /// is the default order.
        orders: Vec<IndexColumnOrder>,
        /// Whether the index enforces uniqueness.
        unique: bool,
        /// Access method + extension payload (BTree, pgvector HNSW, ...).
        kind: IndexKind,
        /// Optional DDL name override (from `@@index(map: "...")` or `name:`).
        index_name: Option<String>,
        /// Partial-index predicate (from `@@index(where: ...)`), already
        /// rendered against physical column names.
        predicate: Option<String>,
    },

    /// An index that exists in the live database is not present in the target
    /// schema.
    IndexDropped {
        /// DB table name.
        table: TableName,
        /// DB column names that form the index key, in key order.
        columns: Vec<String>,
        /// Key order of each column, at the same position; a missing entry
        /// is the default order.
        orders: Vec<IndexColumnOrder>,
        /// Whether the index enforces uniqueness.
        unique: bool,
        /// Physical name of the index as it exists in the database.
        index_name: String,
    },

    /// A column gained or lost a generation expression, or the expression changed.
    ComputedExprChanged {
        /// DB table name.
        table: TableName,
        /// DB column name.
        column: String,
        /// Whether the live column had a generation expression.
        was_computed: bool,
        /// Target field IR (needed to regenerate the column definition).
        field: FieldIr,
    },

    /// A CHECK constraint was added, removed, or changed.
    CheckChanged {
        /// DB table name.
        table: TableName,
        /// DB column name (`None` for table-level checks).
        column: Option<String>,
        /// Old expression, or `None` if being added.
        from: Option<String>,
        /// New expression, or `None` if being dropped.
        to: Option<String>,
    },

    /// The PostgreSQL row-level security of an existing table differs from the
    /// model's `@@rls`. Never emitted for a model without the attribute.
    RowLevelSecurityChanged {
        /// DB table name.
        table: TableName,
        /// What the live table has.
        from: RowLevelSecurity,
        /// What the model declares.
        to: RowLevelSecurity,
    },

    /// A policy the model declares with `@@policy` is missing from its table.
    PolicyAdded {
        /// DB table name.
        table: TableName,
        /// The declared policy.
        policy: PolicyIr,
    },

    /// A policy of a table whose model declares `@@rls` is not among the
    /// model's `@@policy` attributes. Never emitted for a model without
    /// `@@rls`.
    PolicyDropped {
        /// DB table name.
        table: TableName,
        /// The live policy, kept so a down migration can create it again.
        policy: PolicyIr,
    },

    /// A declared policy differs from the table's policy of the same name.
    PolicyChanged {
        /// DB table name.
        table: TableName,
        /// The live policy.
        from: PolicyIr,
        /// The declared policy.
        to: PolicyIr,
    },

    /// A trigger the model declares with `@@trigger` is missing from its
    /// table.
    TriggerAdded {
        /// DB table name.
        table: TableName,
        /// The declared trigger.
        trigger: TriggerIr,
    },

    /// A trigger of a managed table that no `@@trigger` declares, or of the
    /// table of an `@@external` model when it runs a function of a managed
    /// schema. Emitted only when the datasource sets `manage_triggers`.
    TriggerDropped {
        /// DB table name.
        table: TableName,
        /// The live trigger, kept so a down migration can create it again.
        trigger: LiveTrigger,
    },

    /// A declared trigger differs from the table's trigger of the same name.
    TriggerChanged {
        /// DB table name.
        table: TableName,
        /// The live trigger, kept so a down migration can put it back.
        from: LiveTrigger,
        /// The declared trigger.
        to: TriggerIr,
        /// Whether it is dropped and created again; otherwise only whether it
        /// fires changes.
        recreate: bool,
    },

    /// A job the schema declares with a `job` block is missing from pg_cron.
    JobAdded {
        /// The declared job.
        job: JobIr,
    },

    /// A named pg_cron job of the role, in its database, that no `job` block
    /// declares. Emitted only when the datasource sets `manage_jobs`.
    JobDropped {
        /// The live job, kept so a down migration can schedule it again.
        job: LiveJob,
    },

    /// A declared job differs from the pg_cron job of the same name.
    JobChanged {
        /// The live job, kept so a down migration can put it back.
        from: LiveJob,
        /// The declared job.
        to: JobIr,
    },

    /// What the datasource's `roles` hold on a table differs from the model's
    /// `@@grant`s. Never emitted without `roles`.
    PrivilegesChanged {
        /// DB table name.
        table: TableName,
        /// What the live table gives the roles, cut down to the target's
        /// columns and sequences; `None` for a table this plan creates.
        from: Option<TablePrivileges>,
        /// What the model declares.
        to: TablePrivileges,
    },

    /// Roles that receive a privilege on a table cannot use its schema.
    SchemaUsageGranted {
        /// Schema name.
        schema: String,
        /// The roles, sorted.
        roles: Vec<String>,
    },

    /// The datasource's `roles` receive privileges by default on one kind of
    /// object the connection's role creates in a managed schema. Emitted only
    /// when the datasource sets `manage_default_privileges`.
    DefaultPrivilegesRevoked {
        /// What they receive, kept so a down migration can give it back.
        from: DefaultPrivileges,
    },

    /// A PostgreSQL composite type exists in the target schema but not in the live
    /// database.
    CreateCompositeType {
        /// DB type name (lower-cased).
        name: String,
    },

    /// A PostgreSQL composite type exists in the live database but has been removed
    /// from the target schema.
    DropCompositeType {
        /// DB type name (lower-cased).
        name: String,
    },

    /// A PostgreSQL composite type exists in both live and target but its field
    /// list has changed.
    AlterCompositeType {
        /// DB type name (lower-cased).
        name: String,
        /// Fields present in target but not in live: `(db_name, sql_type)`.
        added_fields: Vec<(String, String)>,
        /// Field DB names present in live but not in target.
        dropped_fields: Vec<String>,
        /// Fields whose SQL type changed: `(db_name, from_type, to_type)`.
        type_changed_fields: Vec<(String, String, String)>,
    },

    /// A PostgreSQL enum type exists in the target schema but not in the live
    /// database.
    CreateEnum {
        /// DB type name (lower-cased).
        name: String,
        /// Ordered variant labels.
        variants: Vec<String>,
    },

    /// A PostgreSQL enum type exists in the live database but has been removed
    /// from the target schema.
    DropEnum {
        /// DB type name (lower-cased).
        name: String,
    },

    /// A PostgreSQL schema is declared in the target datasource but does not
    /// exist in the live database.
    ///
    /// Nautilus creates schemas but never drops them: a schema can hold objects
    /// Nautilus does not manage, and dropping it would take them with it.
    CreateSchema {
        /// Schema name, as written in the datasource `schemas` list.
        name: String,
    },

    /// A PostgreSQL extension is declared in the target datasource but is not
    /// currently installed in the live database.
    CreateExtension {
        /// Extension name (lower-cased, as it appears in `pg_extension.extname`).
        name: String,
        /// Optional schema qualifier. When `Some`, the emitted DDL will include
        /// `WITH SCHEMA "<schema>"`.
        schema: Option<String>,
    },

    /// A PostgreSQL extension is installed in the live database but is no
    /// longer declared in the target datasource.
    DropExtension {
        /// Extension name (lower-cased).
        name: String,
    },

    /// A PostgreSQL enum type exists in both live and target but its variant
    /// list has changed.
    AlterEnum {
        /// DB type name (lower-cased).
        name: String,
        /// Variants present in target but not in live (to be added).
        added_variants: Vec<String>,
        /// Variants present in live but not in target (to be removed).
        removed_variants: Vec<String>,
        /// Retained variants changed their relative order.
        reordered: bool,
    },

    /// PostgreSQL enum labels renamed in place, as `--rename-enum-label`
    /// declared them. Rows and defaults keep their variant.
    RenameEnumLabels {
        /// DB type name.
        name: String,
        /// `(old, new)` label pairs, in the order they run.
        renames: Vec<(String, String)>,
    },

    /// Enum labels rewritten in the rows of one column, as
    /// `--rename-enum-label` declared them: a MySQL `ENUM`, a SQLite column, or
    /// a list stored as JSON.
    RelabelEnumColumn {
        /// DB table name.
        table: TableName,
        /// DB column name.
        column: String,
        /// The column stores a JSON list of labels.
        list: bool,
        /// `(old, new)` label pairs.
        renames: Vec<(String, String)>,
    },

    /// A foreign-key constraint is present in the target schema but absent from
    /// the live database (or its referential actions have changed and the old
    /// constraint was already emitted as `ForeignKeyDropped`).
    ForeignKeyAdded {
        /// DB table name.
        table: TableName,
        /// Constraint name to create (auto-derived from table + columns).
        constraint_name: String,
        /// Local FK column names, in declaration order.
        columns: Vec<String>,
        /// Referenced table name.
        referenced_table: TableName,
        /// Referenced column names, in declaration order.
        referenced_columns: Vec<String>,
        /// ON DELETE action, or `None` for the database default (NO ACTION).
        on_delete: Option<String>,
        /// ON UPDATE action, or `None` for the database default (NO ACTION).
        on_update: Option<String>,
    },

    /// A foreign-key constraint exists in the live database but has no
    /// corresponding relation field in the target schema (or its referential
    /// actions changed and a replacement `ForeignKeyAdded` follows).
    ForeignKeyDropped {
        /// DB table name.
        table: TableName,
        /// Live constraint name to drop.
        constraint_name: String,
    },

    /// A function or procedure the schema declares is missing from the
    /// database.
    FunctionCreated {
        /// The declared routine.
        function: FunctionIr,
    },

    /// A declared routine differs from the live one with its name and
    /// argument types.
    FunctionReplaced {
        /// The live routine, kept so a down migration can create it again.
        from: LiveFunction,
        /// The declared routine.
        to: FunctionIr,
        /// Whether it is dropped and created again, which a different kind,
        /// return type or argument name, or a removed default, requires; then
        /// its privileges are set again too.
        recreate: bool,
    },

    /// A live routine the schema does not declare: another overload of a
    /// declared name, or with `manage_functions`, any routine of a managed
    /// schema.
    FunctionDropped {
        /// The live routine, kept so a down migration can create it again.
        function: LiveFunction,
        /// The schema declares the name with other arguments.
        replaced: bool,
    },

    /// The datasource's roles that may call a routine differ from its
    /// `#[execute]`. Never emitted without `roles`.
    FunctionPrivilegesChanged {
        /// The routine.
        routine: RoutineRef,
        /// The managed roles that may call it, sorted.
        from: Vec<String>,
        /// The roles `#[execute]` names, sorted.
        to: Vec<String>,
    },
}

/// Risk classification for a schema [`Change`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeRisk {
    /// Safe to apply — no data loss is possible.
    Safe,
    /// Requires confirmation — potential data loss or migration complexity.
    Destructive,
}

/// Presentation metadata for a schema [`Change`], as produced by
/// [`Change::describe`].
///
/// Carries only the text; rendering (colour, alignment, terminal width) is left
/// to the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeDescription {
    /// Single-character marker: `+` for additions, `-` for removals, `~` for
    /// in-place alterations.
    pub sigil: &'static str,
    /// The object the change applies to, e.g. `users.email`, `type:address`.
    pub subject: String,
    /// Human-readable summary of the operation and its risk.
    pub annotation: String,
}

/// Classify a [`Change`] by its risk level.
///
/// Retained for backwards compatibility; prefer [`Change::risk`].
pub fn change_risk(change: &Change) -> ChangeRisk {
    change.risk()
}

impl Change {
    /// Classify this change by its risk level.
    pub fn risk(&self) -> ChangeRisk {
        match self {
            Change::NewTable(_)
            | Change::DefaultChanged { .. }
            | Change::IndexAdded { .. }
            | Change::IndexDropped { .. }
            | Change::CheckChanged { .. } => ChangeRisk::Safe,

            Change::ComputedExprChanged {
                was_computed,
                field,
                ..
            } => {
                if *was_computed == field.computed.is_some() {
                    ChangeRisk::Safe
                } else {
                    ChangeRisk::Destructive
                }
            }

            Change::AddedColumn { field, .. } => {
                if field.is_required && field.default_value.is_none() && field.computed.is_none() {
                    ChangeRisk::Destructive
                } else {
                    ChangeRisk::Safe
                }
            }

            Change::NullabilityChanged {
                now_required: false,
                ..
            } => ChangeRisk::Safe,

            Change::AutoIncrementChanged { .. } => ChangeRisk::Safe,

            Change::DroppedTable { .. }
            | Change::DroppedColumn { .. }
            | Change::TypeChanged { .. }
            | Change::PrimaryKeyChanged { .. }
            | Change::NullabilityChanged {
                now_required: true, ..
            }
            | Change::DropEnum { .. }
            | Change::DropCompositeType { .. }
            | Change::DropExtension { .. } => ChangeRisk::Destructive,

            Change::CreateEnum { .. }
            | Change::CreateCompositeType { .. }
            | Change::CreateSchema { .. }
            | Change::CreateExtension { .. }
            | Change::RenameEnumLabels { .. }
            | Change::RelabelEnumColumn { .. } => ChangeRisk::Safe,

            Change::AlterEnum {
                removed_variants, ..
            } => {
                if removed_variants.is_empty() {
                    ChangeRisk::Safe
                } else {
                    ChangeRisk::Destructive
                }
            }

            Change::AlterCompositeType {
                dropped_fields,
                type_changed_fields,
                ..
            } => {
                if dropped_fields.is_empty() && type_changed_fields.is_empty() {
                    ChangeRisk::Safe
                } else {
                    ChangeRisk::Destructive
                }
            }

            Change::ForeignKeyAdded { .. } => ChangeRisk::Destructive,
            Change::ForeignKeyDropped { .. } => ChangeRisk::Safe,

            Change::RowLevelSecurityChanged { from, to, .. } => {
                if from.is_weakened_by(*to) {
                    ChangeRisk::Destructive
                } else {
                    ChangeRisk::Safe
                }
            }

            Change::PolicyAdded { .. } | Change::PolicyChanged { .. } => ChangeRisk::Safe,
            Change::PolicyDropped { .. } => ChangeRisk::Destructive,
            Change::TriggerAdded { .. } => ChangeRisk::Safe,
            Change::TriggerDropped { .. } => ChangeRisk::Destructive,
            Change::JobAdded { .. } | Change::JobChanged { .. } => ChangeRisk::Safe,
            Change::JobDropped { .. } => ChangeRisk::Destructive,
            Change::TriggerChanged { from, to, .. } => {
                if from.mode != TriggerMode::Disabled && !to.enabled {
                    ChangeRisk::Destructive
                } else {
                    ChangeRisk::Safe
                }
            }

            Change::PrivilegesChanged { from, to, .. } => {
                if takes_away(&plan_privileges(from.as_ref(), to)) {
                    ChangeRisk::Destructive
                } else {
                    ChangeRisk::Safe
                }
            }
            Change::SchemaUsageGranted { .. } | Change::DefaultPrivilegesRevoked { .. } => {
                ChangeRisk::Safe
            }

            Change::FunctionCreated { .. } | Change::FunctionReplaced { .. } => ChangeRisk::Safe,
            Change::FunctionDropped { replaced, .. } => {
                if *replaced {
                    ChangeRisk::Safe
                } else {
                    ChangeRisk::Destructive
                }
            }
            Change::FunctionPrivilegesChanged { from, to, .. } => {
                if from.iter().any(|role| !to.contains(role)) {
                    ChangeRisk::Destructive
                } else {
                    ChangeRisk::Safe
                }
            }
        }
    }

    /// Describe this change for display to the user.
    ///
    /// The wording of the annotation mirrors [`Change::risk`]: every change
    /// classified as [`ChangeRisk::Destructive`] says so, and explains why.
    pub fn describe(&self) -> ChangeDescription {
        let (sigil, subject, annotation) = match self {
            Change::NewTable(model) => (
                "+",
                model.db_name.clone(),
                match model.rls {
                    Some(rls) if rls.enabled => format!(
                        "CREATE TABLE, {} (safe)",
                        describe_row_level_security(RowLevelSecurity::default(), rls)
                    ),
                    _ => "CREATE TABLE (safe)".into(),
                },
            ),
            Change::DroppedTable { name } => (
                "-",
                name.to_string(),
                "DROP TABLE (destructive — data will be lost)".into(),
            ),
            Change::AddedColumn { table, field } => (
                "+",
                format!("{}.{}", table, field.db_name),
                if self.risk() == ChangeRisk::Destructive {
                    "ADD COLUMN (destructive — NOT NULL without a default may fail on a nonempty table)".into()
                } else {
                    "ADD COLUMN (safe)".into()
                },
            ),
            Change::DroppedColumn { table, column } => (
                "-",
                format!("{}.{}", table, column),
                "DROP COLUMN (destructive — data will be lost)".into(),
            ),
            Change::TypeChanged {
                table,
                column,
                from,
                to,
            } => (
                "~",
                format!("{}.{}", table, column),
                format!("TYPE {} -> {} (destructive — may truncate data)", from, to),
            ),
            Change::NullabilityChanged {
                table,
                column,
                now_required: true,
            } => (
                "~",
                format!("{}.{}", table, column),
                "NOT NULL (destructive — column may contain NULLs)".into(),
            ),
            Change::NullabilityChanged {
                table,
                column,
                now_required: false,
            } => ("~", format!("{}.{}", table, column), "NULL (safe)".into()),
            Change::AutoIncrementChanged {
                table,
                column,
                enabled: true,
            } => (
                "~",
                format!("{}.{}", table, column),
                "AUTO_INCREMENT (safe)".into(),
            ),
            Change::AutoIncrementChanged {
                table,
                column,
                enabled: false,
            } => (
                "~",
                format!("{}.{}", table, column),
                "DROP AUTO_INCREMENT (safe)".into(),
            ),
            Change::DefaultChanged {
                table,
                column,
                from,
                to,
            } => (
                "~",
                format!("{}.{}", table, column),
                format!(
                    "DEFAULT {} -> {} (safe)",
                    from.as_deref().unwrap_or("none"),
                    to.as_deref().unwrap_or("none"),
                ),
            ),
            Change::PrimaryKeyChanged { table } => (
                "~",
                table.to_string(),
                "PRIMARY KEY changed (destructive — requires rebuild)".into(),
            ),
            Change::IndexAdded {
                table,
                columns,
                orders,
                unique,
                kind,
                ..
            } => (
                "+",
                format!(
                    "{} ({})",
                    table,
                    crate::utils::index_columns_display(columns, orders, ", ")
                ),
                {
                    let mut words = vec!["ADD"];
                    if *unique {
                        words.push("UNIQUE");
                    }
                    words.extend(kind.as_type_str());
                    words.push("INDEX");
                    format!("{} (safe)", words.join(" "))
                },
            ),
            Change::IndexDropped {
                table,
                columns,
                orders,
                ..
            } => (
                "-",
                format!(
                    "{} ({})",
                    table,
                    crate::utils::index_columns_display(columns, orders, ", ")
                ),
                "DROP INDEX (safe)".into(),
            ),
            Change::ComputedExprChanged {
                table,
                column,
                was_computed,
                field,
            } => (
                "~",
                format!("{}.{}", table, column),
                match (was_computed, field.computed.is_some()) {
                    (false, true) => "COMPUTED expression added (destructive)",
                    (true, false) => "COMPUTED expression removed (destructive)",
                    _ => "COMPUTED expression changed (safe)",
                }
                .into(),
            ),
            Change::CheckChanged {
                table,
                column,
                from,
                to,
            } => (
                "~",
                match column {
                    Some(col) => format!("{}.{}", table, col),
                    None => table.to_string(),
                },
                format!(
                    "CHECK {} -> {} (safe)",
                    from.as_deref().unwrap_or("none"),
                    to.as_deref().unwrap_or("none"),
                ),
            ),
            Change::CreateCompositeType { name } => (
                "+",
                format!("type:{}", name),
                "CREATE TYPE composite (safe)".into(),
            ),
            Change::DropCompositeType { name } => (
                "-",
                format!("type:{}", name),
                "DROP TYPE composite (destructive — data will be lost)".into(),
            ),
            Change::AlterCompositeType {
                name,
                added_fields,
                dropped_fields,
                type_changed_fields,
            } => {
                let annotation = if dropped_fields.is_empty() && type_changed_fields.is_empty() {
                    format!("ADD ATTRIBUTE {} field(s) (safe)", added_fields.len())
                } else {
                    format!(
                        "ALTER TYPE: +{} ~{} -{} field(s) (destructive)",
                        added_fields.len(),
                        type_changed_fields.len(),
                        dropped_fields.len(),
                    )
                };
                ("~", format!("type:{}", name), annotation)
            }
            Change::CreateEnum { name, .. } => (
                "+",
                format!("enum:{}", name),
                "CREATE TYPE enum (safe)".into(),
            ),
            Change::DropEnum { name } => (
                "-",
                format!("enum:{}", name),
                "DROP TYPE enum (destructive — data will be lost)".into(),
            ),
            Change::AlterEnum {
                name,
                added_variants,
                removed_variants,
                reordered,
            } => {
                let annotation = if *reordered && removed_variants.is_empty() {
                    format!(
                        "REORDER ENUM: +{} variant(s) (recreate type)",
                        added_variants.len()
                    )
                } else if removed_variants.is_empty() {
                    format!("ADD VALUE {} variant(s) (safe)", added_variants.len())
                } else {
                    format!(
                        "ALTER ENUM: +{} -{} variant(s) (destructive — drop + recreate)",
                        added_variants.len(),
                        removed_variants.len(),
                    )
                };
                ("~", format!("enum:{}", name), annotation)
            }
            Change::RenameEnumLabels { name, renames } => (
                "~",
                format!("enum:{}", name),
                format!("RENAME VALUE {} (safe)", describe_renames(renames)),
            ),
            Change::RelabelEnumColumn {
                table,
                column,
                renames,
                ..
            } => (
                "~",
                format!("{}.{}", table, column),
                format!(
                    "RENAME LABEL {} (safe — rewrites stored values)",
                    describe_renames(renames)
                ),
            ),
            Change::CreateSchema { name } => (
                "+",
                format!("schema:{}", name),
                "CREATE SCHEMA (safe)".into(),
            ),
            Change::CreateExtension { name, schema } => {
                let annotation = match schema {
                    Some(s) => format!("CREATE EXTENSION ... WITH SCHEMA \"{}\" (safe)", s),
                    None => "CREATE EXTENSION (safe)".to_string(),
                };
                ("+", format!("ext:{}", name), annotation)
            }
            Change::DropExtension { name } => (
                "-",
                format!("ext:{}", name),
                "DROP EXTENSION (destructive — fails if objects still depend on it)".into(),
            ),
            Change::ForeignKeyAdded {
                table,
                columns,
                referenced_table,
                ..
            } => (
                "+",
                format!("{} ({})", table, columns.join(", ")),
                format!(
                    "ADD FOREIGN KEY -> {} (destructive — may fail on existing data)",
                    referenced_table,
                ),
            ),
            Change::ForeignKeyDropped {
                table,
                constraint_name,
            } => (
                "-",
                table.to_string(),
                format!("DROP FOREIGN KEY {} (safe)", constraint_name),
            ),
            Change::RowLevelSecurityChanged { table, from, to } => (
                "~",
                table.to_string(),
                format!(
                    "{} ({})",
                    describe_row_level_security(*from, *to),
                    if !from.is_weakened_by(*to) {
                        "safe"
                    } else if !to.enabled {
                        "destructive — policies stop filtering the rows"
                    } else {
                        "destructive — the table owner bypasses the policies"
                    }
                ),
            ),
            Change::PolicyAdded { table, policy } => (
                "+",
                table.to_string(),
                format!("CREATE POLICY {:?} (safe)", policy.name),
            ),
            Change::PolicyDropped { table, policy } => (
                "-",
                table.to_string(),
                format!(
                    "DROP POLICY {:?} (destructive — {})",
                    policy.name,
                    match policy.kind {
                        PolicyKind::Permissive => "the roles lose the rows it grants",
                        PolicyKind::Restrictive => "the rows it hides become visible",
                    }
                ),
            ),
            Change::PolicyChanged { table, from, to } => (
                "~",
                table.to_string(),
                if crate::provider::policy_needs_recreate(from, to) {
                    format!("DROP + CREATE POLICY {:?} (safe)", to.name)
                } else {
                    format!("ALTER POLICY {:?} (safe)", to.name)
                },
            ),
            Change::TriggerAdded { table, trigger } => (
                "+",
                table.to_string(),
                if trigger.enabled {
                    format!("CREATE TRIGGER {:?} (safe)", trigger.name)
                } else {
                    format!("CREATE TRIGGER {:?}, DISABLE TRIGGER (safe)", trigger.name)
                },
            ),
            Change::TriggerDropped { table, trigger } => (
                "-",
                table.to_string(),
                format!(
                    "DROP TRIGGER {:?} (destructive — the schema does not declare it and manage_triggers is on)",
                    trigger.trigger.name
                ),
            ),
            Change::TriggerChanged {
                table,
                from,
                to,
                recreate,
            } => {
                let action = if *recreate {
                    if to.enabled {
                        format!("DROP + CREATE TRIGGER {:?}", to.name)
                    } else {
                        format!("DROP + CREATE TRIGGER {:?}, DISABLE TRIGGER", to.name)
                    }
                } else if to.enabled {
                    format!("ENABLE TRIGGER {:?}", to.name)
                } else {
                    format!("DISABLE TRIGGER {:?}", to.name)
                };
                (
                    "~",
                    table.to_string(),
                    if from.mode != TriggerMode::Disabled && !to.enabled {
                        format!("{action} (destructive — the trigger stops firing)")
                    } else {
                        format!("{action} (safe)")
                    },
                )
            }
            Change::JobAdded { job } => (
                "+",
                format!("job:{}", job.name),
                if job.active {
                    "cron.schedule (safe)".to_string()
                } else {
                    "cron.schedule, paused (safe)".to_string()
                },
            ),
            Change::JobDropped { job } => (
                "-",
                format!("job:{}", job.name.as_deref().unwrap_or_default()),
                "cron.unschedule (destructive — the schema does not declare it and manage_jobs is on)".to_string(),
            ),
            Change::JobChanged { from, to } => {
                let mut parts = Vec::new();
                if from.schedule != to.schedule {
                    parts.push(format!("schedule {:?} -> {:?}", from.schedule, to.schedule));
                }
                if normalize_body(&from.command) != normalize_body(&to.command) {
                    parts.push("command".to_string());
                }
                let call = if parts.is_empty() {
                    "cron.alter_job"
                } else {
                    "cron.schedule"
                };
                if from.active != to.active {
                    parts.push(if to.active { "resume" } else { "pause" }.to_string());
                }
                (
                    "~",
                    format!("job:{}", to.name),
                    format!("{call}: {} (safe)", parts.join(", ")),
                )
            }
            Change::PrivilegesChanged { table, from, to } => (
                "~",
                table.to_string(),
                format!(
                    "{} ({})",
                    describe_privileges(from.as_ref(), to),
                    if self.risk() == ChangeRisk::Destructive {
                        "destructive — the roles lose these privileges"
                    } else {
                        "safe"
                    }
                ),
            ),
            Change::SchemaUsageGranted { schema, roles } => (
                "+",
                format!("schema:{schema}"),
                format!("GRANT USAGE TO {} (safe)", roles.join(", ")),
            ),
            Change::DefaultPrivilegesRevoked { from } => (
                "-",
                format!("schema:{}", from.schema),
                format!(
                    "ALTER DEFAULT PRIVILEGES REVOKE ALL ON {} FROM {} (safe)",
                    from.objects,
                    from.roles.keys().cloned().collect::<Vec<_>>().join(", ")
                ),
            ),
            Change::FunctionCreated { function } => (
                "+",
                RoutineRef::declared(function).to_string(),
                format!("CREATE {} (safe)", function.kind.sql_keyword()),
            ),
            Change::FunctionReplaced { to, recreate, .. } => (
                "~",
                RoutineRef::declared(to).to_string(),
                if *recreate {
                    format!(
                        "DROP + CREATE {} (safe — fails while a trigger, policy, default or view uses it)",
                        to.kind.sql_keyword()
                    )
                } else {
                    format!("CREATE OR REPLACE {} (safe)", to.kind.sql_keyword())
                },
            ),
            Change::FunctionDropped { function, replaced } => (
                "-",
                RoutineRef::live(function).to_string(),
                if *replaced {
                    format!(
                        "DROP {} (safe — the schema declares {} with other arguments)",
                        function.kind.sql_keyword(),
                        function.name
                    )
                } else {
                    format!(
                        "DROP {} (destructive — the schema does not declare it and manage_functions is on)",
                        function.kind.sql_keyword()
                    )
                },
            ),
            Change::FunctionPrivilegesChanged { routine, from, to } => {
                let granted: Vec<&str> = to
                    .iter()
                    .filter(|role| !from.contains(role))
                    .map(String::as_str)
                    .collect();
                let revoked: Vec<&str> = from
                    .iter()
                    .filter(|role| !to.contains(role))
                    .map(String::as_str)
                    .collect();
                let mut parts = Vec::new();
                if !granted.is_empty() {
                    parts.push(format!("GRANT EXECUTE TO {}", granted.join(", ")));
                }
                if !revoked.is_empty() {
                    parts.push(format!("REVOKE EXECUTE FROM {}", revoked.join(", ")));
                }
                (
                    "~",
                    routine.to_string(),
                    format!(
                        "{} ({})",
                        parts.join(", "),
                        if revoked.is_empty() {
                            "safe"
                        } else {
                            "destructive — the roles can no longer call it"
                        }
                    ),
                )
            }
        };

        ChangeDescription {
            sigil,
            subject,
            annotation,
        }
    }
}

/// `ENABLE, FORCE ROW LEVEL SECURITY`: the keywords of the statements that
/// take a table from `from` to `to`.
fn describe_row_level_security(from: RowLevelSecurity, to: RowLevelSecurity) -> String {
    let mut words = Vec::new();
    if from.enabled != to.enabled {
        words.push(if to.enabled { "ENABLE" } else { "DISABLE" });
    }
    if from.force != to.force {
        words.push(if to.force { "FORCE" } else { "NO FORCE" });
    }
    format!("{} ROW LEVEL SECURITY", words.join(", "))
}

fn describe_renames(renames: &[(String, String)]) -> String {
    renames
        .iter()
        .map(|(from, to)| format!("{from:?} -> {to:?}"))
        .collect::<Vec<_>>()
        .join(", ")
}
