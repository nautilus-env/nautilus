//! Live-schema snapshot — the DB state as seen at inspection time.

use std::collections::HashMap;

use nautilus_core::TableName;
pub use nautilus_schema::ComputedKind;
use nautilus_schema::ir::{
    BasicIndexType, IndexColumnOrder, IndexKind, ModelIr, PgvectorIndex, PolicyIr, RowLevelSecurity,
};

/// The physical table a model owns, qualified by `@@schema("...")` when the
/// model declares one.
pub fn model_table(model: &ModelIr) -> TableName {
    TableName::with_schema(model.schema.clone(), model.db_name.clone())
}

/// A snapshot of the tables currently present in the live database.
#[derive(Debug, Clone, Default)]
pub struct LiveSchema {
    /// Keyed on the *DB* table name (as returned by the database), qualified by
    /// its schema when the datasource spans several.
    pub tables: HashMap<TableName, LiveTable>,
    /// PostgreSQL's `current_schema()` when inspection leaves its tables
    /// unqualified. An external model may explicitly name that same schema.
    pub unqualified_schema: Option<String>,
    /// SQLite created its internal `sqlite_sequence` table for AUTOINCREMENT.
    pub has_sqlite_sequence: bool,
    /// Read-only relations (SQL views) present in the live database.
    ///
    /// Keyed on the *DB* view name. A view is never created, altered or dropped
    /// by Nautilus, so only its columns are collected: the primary key, index,
    /// CHECK and foreign-key fields of [`LiveTable`] are always empty here.
    pub views: HashMap<TableName, LiveTable>,
    /// PostgreSQL enum types present in the live database.
    ///
    /// Keyed on the *DB* type name (lower-case), value is the ordered list of
    /// variant labels as stored in `pg_enum`. Empty for non-Postgres providers.
    pub enums: HashMap<String, Vec<String>>,
    /// PostgreSQL composite types present in the live database.
    ///
    /// Keyed on the *DB* type name (lower-case). Empty for non-Postgres providers.
    pub composite_types: HashMap<String, LiveCompositeType>,
    /// PostgreSQL schemas (namespaces) that exist in the live database.
    ///
    /// Only populated when the datasource declares a `schemas` list, which is
    /// also the only case where the diff has a schema to create. Empty for
    /// non-Postgres providers.
    pub schemas: std::collections::HashSet<String>,
    /// PostgreSQL extensions currently installed in the live database.
    ///
    /// Keyed on the extension name (lower-case). The built-in `plpgsql`
    /// extension is excluded because it is present in every cluster by default
    /// and not something users declare. Empty for non-Postgres providers.
    pub extensions: HashMap<String, LiveExtension>,
    /// Database names of the table-level CHECK constraints, keyed on the table
    /// and then on the expression in the comparison form the diff reports in
    /// [`Change::CheckChanged`](crate::Change::CheckChanged).
    ///
    /// A dropped check is removed by its real name, whichever convention
    /// created it: earlier releases named every table-level check
    /// `chk_<table>`. Empty for SQLite, whose checks are unnamed.
    pub check_constraint_names: HashMap<TableName, HashMap<String, String>>,
    /// PostgreSQL row-level security of each table that has it on or forced
    /// (`pg_class.relrowsecurity`, `relforcerowsecurity`); a table missing here
    /// has both off. Empty for non-Postgres providers.
    pub row_level_security: HashMap<TableName, RowLevelSecurity>,
    /// PostgreSQL row-level security policies of each table that has any,
    /// ordered by name, with the expressions as `pg_get_expr` prints them.
    /// Empty for non-Postgres providers.
    pub policies: HashMap<TableName, Vec<PolicyIr>>,
    /// The policy expressions the target schema declares on existing tables,
    /// as PostgreSQL rewrites them: by table, then by the declared SQL text.
    /// Filled when the inspector is given the target schema
    /// ([`SchemaInspector::with_target_policies`](crate::SchemaInspector::with_target_policies));
    /// an expression missing here compares as written.
    pub policy_expressions: HashMap<TableName, HashMap<String, String>>,
    /// What the datasource's `roles` hold on the inspected tables and schemas.
    /// `None` when the inspector was given no roles
    /// ([`SchemaInspector::with_roles`](crate::SchemaInspector::with_roles)),
    /// and for non-Postgres providers.
    pub privileges: Option<crate::privileges::LivePrivileges>,
    /// PostgreSQL UNIQUE constraints by table and backing index name.
    pub unique_constraint_names: HashMap<TableName, HashMap<String, String>>,
    /// MySQL index sizing information for the inspected database.
    pub mysql_key_limits: Option<MysqlKeyLimits>,
    /// Names reserved by SQLite indexes whose keys the schema cannot represent.
    pub sqlite_expression_indexes: std::collections::HashSet<String>,
    /// PostgreSQL functions and procedures of the inspected schemas, outside
    /// any extension, ordered by schema, name and arguments. Empty for
    /// non-Postgres providers.
    pub functions: Vec<crate::functions::LiveFunction>,
    /// PostgreSQL column defaults that depend on each inspected routine.
    pub routine_defaults:
        HashMap<crate::functions::RoutineRef, Vec<crate::functions::RoutineDefault>>,
    /// The signatures the target schema's routines declare, as PostgreSQL
    /// spells them, by declared header. Filled when the inspector is given the
    /// target schema
    /// ([`SchemaInspector::with_target_functions`](crate::SchemaInspector::with_target_functions));
    /// a routine missing here is compared as Nautilus spells it.
    pub function_signatures: HashMap<String, crate::functions::ProbedSignature>,
    /// Whether the datasource sets `manage_functions`, for `db pull` to write
    /// back. The inspector never sets it.
    pub manage_functions: bool,
    /// PostgreSQL triggers of each table that has any, other than the
    /// internal ones of foreign keys, ordered by name. Empty for non-Postgres
    /// providers.
    pub triggers: HashMap<TableName, Vec<crate::triggers::LiveTrigger>>,
    /// The `when:` conditions the target schema declares on existing tables,
    /// as PostgreSQL rewrites them: by table, then by the declared SQL text.
    /// Filled when the inspector is given the target schema
    /// ([`SchemaInspector::with_target_triggers`](crate::SchemaInspector::with_target_triggers));
    /// a condition missing here compares as written.
    pub trigger_conditions: HashMap<TableName, HashMap<String, String>>,
    /// Whether the datasource sets `manage_triggers`, for `db pull` to write
    /// back. The inspector never sets it.
    pub manage_triggers: bool,
    /// The tables of the target's `@@external` models, and those foreign keys
    /// reference outside the inspected schemas, by whether the connection's
    /// role holds `TRIGGER` on them (`false` for one that does not exist).
    /// Their entries in [`triggers`](Self::triggers) are only the triggers
    /// that run a function of an inspected schema or that the target declares
    /// by name: the others belong to whoever owns the table. Empty for
    /// non-Postgres providers.
    pub external_tables: HashMap<TableName, bool>,
    /// What `ALTER DEFAULT PRIVILEGES` gives the datasource's `roles` on the
    /// objects the connection's role creates in each inspected schema. Empty
    /// without roles and for non-Postgres providers.
    pub default_privileges: Vec<crate::privileges::DefaultPrivileges>,
    /// Whether the datasource sets `manage_default_privileges`, for `db pull`
    /// to write back. The inspector never sets it.
    pub manage_default_privileges: bool,
    /// The pg_cron jobs of the role the inspector connected with, in every
    /// database, ordered by name with the unnamed ones last. Empty without
    /// pg_cron, when the role cannot read `cron.job`, and for non-Postgres
    /// providers.
    pub jobs: Vec<crate::jobs::LiveJob>,
    /// Whether the datasource sets `manage_jobs`, for `db pull` to write back.
    /// The inspector never sets it.
    pub manage_jobs: bool,
}

/// Character widths and key sizes reported by MySQL for index preflight.
#[derive(Debug, Clone)]
pub struct MysqlKeyLimits {
    pub(crate) default_character_width: u32,
    pub(crate) default_key_bytes: u32,
    pub(crate) tables: HashMap<TableName, MysqlTableKeyLimits>,
}

#[derive(Debug, Clone)]
pub(crate) struct MysqlTableKeyLimits {
    pub(crate) character_width: u32,
    pub(crate) column_widths: HashMap<String, u32>,
    pub(crate) key_bytes: u32,
}

impl LiveSchema {
    /// The catalog key of a model, including an external table in the
    /// connection's current schema. A different schema stays qualified.
    pub(crate) fn table_key(
        &self,
        provider: crate::DatabaseProvider,
        model: &ModelIr,
    ) -> TableName {
        let mut table = model_table(model);
        if table.schema == self.unqualified_schema {
            table.schema = None;
        }
        if provider == crate::DatabaseProvider::Sqlite
            && (model.is_external || model.is_ignored)
            && !self.tables.contains_key(&table)
            && let Some(key) = self
                .tables
                .keys()
                .find(|key| key.name.eq_ignore_ascii_case(&table.name))
        {
            return key.clone();
        }
        table
    }

    pub(crate) fn unique_constraint_name(&self, table: &TableName, index: &str) -> Option<&str> {
        self.unique_constraint_names
            .get(table)?
            .get(index)
            .map(String::as_str)
    }

    /// The row-level security a live table has.
    pub(crate) fn table_row_level_security(&self, table: &TableName) -> RowLevelSecurity {
        self.row_level_security
            .get(table)
            .copied()
            .unwrap_or_default()
    }

    /// The policies of a live table.
    pub(crate) fn table_policies(&self, table: &TableName) -> &[PolicyIr] {
        self.policies
            .get(table)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    /// A declared policy expression as PostgreSQL stores it, or the declared
    /// text when it was not rewritten.
    pub(crate) fn stored_policy_expression<'a>(
        &'a self,
        table: &TableName,
        declared: &'a str,
    ) -> &'a str {
        self.policy_expressions
            .get(table)
            .and_then(|rewritten| rewritten.get(declared))
            .map_or(declared, String::as_str)
    }

    /// The triggers of a live table.
    pub(crate) fn table_triggers(&self, table: &TableName) -> &[crate::triggers::LiveTrigger] {
        self.triggers
            .get(table)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    /// A declared `when:` condition as PostgreSQL stores it, or the declared
    /// text when it was not rewritten.
    pub(crate) fn stored_trigger_condition<'a>(
        &'a self,
        table: &TableName,
        declared: &'a str,
    ) -> &'a str {
        self.trigger_conditions
            .get(table)
            .and_then(|rewritten| rewritten.get(declared))
            .map_or(declared, String::as_str)
    }

    /// The database name of a table-level CHECK constraint, given the
    /// expression the diff reported for it.
    pub(crate) fn table_check_name(&self, table: &TableName, expr: &str) -> Option<&str> {
        self.check_constraint_names
            .get(table)
            .and_then(|names| names.get(expr))
            .map(String::as_str)
    }
}

/// State of a single PostgreSQL extension as installed in the live database.
///
/// Populated from `pg_extension` joined with `pg_namespace`. We carry both the
/// version (from `extversion`) and the containing schema name (from
/// `extnamespace -> nspname`) so `db pull` can round-trip structured
/// declarations and the diff can reason about schema placement in future
/// iterations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveExtension {
    /// Installed version string (`pg_extension.extversion`).
    pub version: String,
    /// Schema in which the extension is installed
    /// (`pg_namespace.nspname` for `pg_extension.extnamespace`).
    pub schema: String,
}

/// A composite type in the live database.
#[derive(Debug, Clone)]
pub struct LiveCompositeType {
    /// DB type name (lower-case).
    pub name: String,
    /// Fields in declaration order.
    pub fields: Vec<LiveCompositeField>,
}

/// A single field within a live composite type.
#[derive(Debug, Clone)]
pub struct LiveCompositeField {
    /// DB field name.
    pub name: String,
    /// Canonical SQL type, lower-cased and normalised.
    pub col_type: String,
}

/// A single table in the live database.
#[derive(Debug, Clone)]
pub struct LiveTable {
    /// DB table name, qualified by its schema when the datasource spans several.
    pub name: TableName,
    /// Columns in declaration order.
    pub columns: Vec<LiveColumn>,
    /// Primary-key column names (DB names), in key order.
    pub primary_key: Vec<String>,
    /// Non-PK indexes.
    pub indexes: Vec<LiveIndex>,
    /// Table-level CHECK constraint expressions (normalised, lower-cased).
    pub check_constraints: Vec<String>,
    /// Foreign-key constraints on this table.
    pub foreign_keys: Vec<LiveForeignKey>,
}

/// A foreign-key constraint on a live table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveForeignKey {
    /// Constraint name as stored in the database.
    pub constraint_name: String,
    /// Local column names (FK side), in constraint key order.
    pub columns: Vec<String>,
    /// Referenced table name.
    pub referenced_table: TableName,
    /// Referenced column names, in constraint key order.
    pub referenced_columns: Vec<String>,
    /// ON DELETE action, upper-cased (e.g. `"CASCADE"`, `"SET NULL"`).
    /// `None` means the database default (NO ACTION).
    pub on_delete: Option<String>,
    /// ON UPDATE action, upper-cased (e.g. `"CASCADE"`, `"SET NULL"`).
    /// `None` means the database default (NO ACTION).
    pub on_update: Option<String>,
}

/// A single column in a live table.
#[derive(Debug, Clone)]
pub struct LiveColumn {
    /// DB column name.
    pub name: String,
    /// Canonical SQL type, lower-cased and normalised (e.g. `"text"`, `"integer"`,
    /// `"double precision"`, `"decimal(10, 2)"`).
    pub col_type: String,
    /// `true` if the column allows NULL.
    pub nullable: bool,
    /// Raw DEFAULT expression as returned by the database, lower-cased.
    pub default_value: Option<String>,
    /// Database SQL expression for a computed column.
    /// `None` for regular (non-generated) columns.
    pub generated_expr: Option<String>,
    /// Storage kind for computed columns. Always `Some` when `generated_expr` is `Some`.
    pub computed_kind: Option<ComputedKind>,
    /// Column-level CHECK constraint expression, lower-cased.
    /// `None` for unconstrained columns.
    pub check_expr: Option<String>,
    /// `true` when the database generates this column's values itself.
    ///
    /// Only MySQL reports it, because it is the only provider where the
    /// attribute lives on the column and can be added or removed by an
    /// `ALTER`. PostgreSQL carries the same idea in the column's `nextval(...)`
    /// default and SQLite in `INTEGER PRIMARY KEY AUTOINCREMENT`, neither of
    /// which is diffed through this flag.
    pub auto_increment: bool,
    /// `true` when the database refreshes this column on every UPDATE, which is
    /// what `@updatedAt` asks for.
    ///
    /// Only MySQL reports it: `ON UPDATE CURRENT_TIMESTAMP` is a column
    /// attribute it records in `information_schema`. PostgreSQL and SQLite give
    /// an `@updatedAt` column a plain `CURRENT_TIMESTAMP` default and nothing
    /// else, so there they are indistinguishable from `@default(now())`.
    pub self_updating: bool,
}

/// A non-PK index on a live table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveIndex {
    /// Physical index name as it exists in the database.
    pub name: String,
    /// DB column names that make up the index key, in index order.
    pub columns: Vec<String>,
    /// Key order of each column, at the same position; a missing entry is
    /// the default order (see [`IndexColumnOrder::at`]).
    pub orders: Vec<IndexColumnOrder>,
    /// Whether the index enforces uniqueness.
    pub unique: bool,
    /// Resolved access method + extension payload.
    pub kind: LiveIndexKind,
    /// Partial-index predicate as reported by the database, or `None` for a
    /// full index. MySQL has no partial indexes and always reports `None`.
    pub predicate: Option<String>,
}

/// Resolved access method for a live index.
///
/// Mirrors [`nautilus_schema::ir::IndexKind`] but admits an `Unknown(...)`
/// arm for cases where the inspector cannot map the database-reported access
/// method onto a known [`BasicIndexType`] (e.g. SQLite, which does not
/// expose access methods, or a Postgres method we don't handle yet).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveIndexKind {
    /// The provider did not report a recognised access method.
    /// The wrapped string carries the raw `am.amname` (when present) for
    /// diagnostics and round-tripping.
    Unknown(Option<String>),
    /// A built-in access method (`btree`, `hash`, ...).
    Basic(BasicIndexType),
    /// A pgvector index. The payload contains the method, opclass, and
    /// `WITH (...)` parameters parsed from the database.
    Pgvector(PgvectorIndex),
}

impl LiveIndexKind {
    /// Returns the raw access-method string the database reported, if any.
    /// Used for stable diagnostics.
    pub fn method_str(&self) -> Option<&str> {
        match self {
            LiveIndexKind::Unknown(s) => s.as_deref(),
            LiveIndexKind::Basic(b) => Some(b.as_ddl_str()),
            LiveIndexKind::Pgvector(p) => Some(p.method.as_ddl_str()),
        }
    }

    /// Returns `Some(&PgvectorIndex)` when this is a pgvector index.
    pub fn pgvector(&self) -> Option<&PgvectorIndex> {
        match self {
            LiveIndexKind::Pgvector(p) => Some(p),
            _ => None,
        }
    }

    /// Lossy conversion to a target-side [`IndexKind`].
    ///
    /// `Unknown(...)` collapses to [`IndexKind::Default`] because the
    /// information needed to round-trip an unrecognised method (the raw
    /// access-method string) is not part of the target IR vocabulary.
    pub fn to_index_kind(&self) -> IndexKind {
        match self {
            LiveIndexKind::Unknown(_) => IndexKind::Default,
            LiveIndexKind::Basic(b) => IndexKind::Basic(*b),
            LiveIndexKind::Pgvector(p) => IndexKind::Pgvector(p.clone()),
        }
    }
}
