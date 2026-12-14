//! The query components the planner consumes.
//!
//! [`QueryArgs`] is filled either from the JSON `args` object or from the typed
//! `FindManyArgs` of the Rust client; the relation and include descriptions
//! here are what both forms produce.

use std::collections::{HashMap, HashSet};

use nautilus_core::{
    Expr, FunctionSource, JoinClause, OrderBy, PartitionWindow, RelationCounts, TableName, Value,
    VectorMetric,
};
use nautilus_protocol::FunctionSourceArgs;
use nautilus_schema::ir::ResolvedFieldType;

use crate::conversion::ValueHint;

/// Field metadata by logical or database name. Filter parsing needs both the
/// element type and the list flag to avoid comparing lists as scalar values.
pub(crate) type FieldTypeMap = HashMap<String, FilterFieldType>;

#[derive(Debug, Clone)]
pub(crate) struct FilterFieldType {
    pub(crate) field_type: ResolvedFieldType,
    /// Only set on a physical-name entry that is not itself a logical name.
    pub(crate) alias_for: Option<String>,
    pub(crate) is_array: bool,
    /// A list kept as a JSON array (`@store(json)`, on SQLite and MySQL)
    /// rather than a native PostgreSQL array: its filter operands are
    /// converted as a write converts the whole list.
    pub(crate) stored_as_json: bool,
}

/// Metadata needed to compile EXISTS / NOT EXISTS subqueries for a single relation field.
#[derive(Debug, Clone)]
pub struct RelationInfo {
    /// Database table name of the parent model (the one being queried).
    pub parent_table: String,
    /// Logical model name of the target / child model (key in SchemaIr.models).
    pub target_logical_name: String,
    /// Database table name of the target / child model.
    pub target_table: TableName,
    /// DB-level column name of the FK in the **child** table (e.g. `"user_id"`).
    pub fk_db: String,
    /// DB-level column name of the PK in the **parent** table (e.g. `"id"`).
    pub pk_db: String,
    /// Remaining (parent column, child column) pairs for a compound key.
    pub additional_key_columns: Vec<(String, String)>,
    /// Whether this relation is one-to-many (`true`) or one-to-one / FK-side (`false`).
    pub is_array: bool,
    /// The join table, when the relation is an implicit many-to-many.
    ///
    /// Neither side holds a foreign key then, so `fk_db` names the target's own
    /// key column and every query reaches the children through the table
    /// described here instead of a column on one of the two models.
    pub via: Option<JoinTableInfo>,
}

impl RelationInfo {
    pub(crate) fn key_columns(&self) -> impl Iterator<Item = (&str, &str)> {
        std::iter::once((self.pk_db.as_str(), self.fk_db.as_str())).chain(
            self.additional_key_columns
                .iter()
                .map(|(parent, child)| (parent.as_str(), child.as_str())),
        )
    }

    pub(crate) fn correlate_child(&self, child_table: &str) -> Expr {
        if let Some(via) = &self.via {
            return Expr::qualified_column(&via.table.name, &via.parent_column)
                .eq(Expr::qualified_column(&self.parent_table, &self.pk_db));
        }
        self.key_columns()
            .map(|(parent, child)| {
                Expr::qualified_column(child_table, child)
                    .eq(Expr::qualified_column(&self.parent_table, parent))
            })
            .reduce(Expr::and)
            .expect("a relation has at least one key column")
    }
}

/// The join table of an implicit many-to-many, as the query planner needs it.
#[derive(Debug, Clone)]
pub struct JoinTableInfo {
    /// Physical name of the join table.
    pub table: TableName,
    /// Join-table column holding the parent's key.
    pub parent_column: String,
    /// Join-table column holding the child's key.
    pub child_column: String,
}

/// A map from relation *field* name, as a `where` or `include` payload names it, to its
/// join metadata. Each relation is keyed by the snake_case form of its name and, when
/// that differs, also by the name as the schema spells it (`order_items` and
/// `orderItems`). Pass an empty map when no schema context is available.
pub type RelationMap = HashMap<String, RelationInfo>;

/// A node in the include tree for one relation.
#[derive(Debug, Clone)]
pub struct IncludeNode {
    /// Optional WHERE filter applied to the child relation query.
    pub filter: Option<Expr>,
    /// Nested includes: child's relation field name -> its own IncludeNode.
    pub nested: HashMap<String, IncludeNode>,
    /// LIMIT to apply to the child relation subquery (array relations only).
    pub take: Option<i32>,
    /// OFFSET to apply to the child relation subquery (array relations only).
    pub skip: Option<u32>,
    /// ORDER BY clauses to apply to the child relation subquery.
    pub order_by: Vec<OrderBy>,
    /// Relation counts each child row carries under `_count`.
    pub counts: RelationCounts,
    /// The child fields `omit` leaves out or brings back; see [`QueryArgs::omit`].
    pub omit: OmitMap,
}

impl IncludeNode {
    /// An include that loads every child with no filter, paging or nesting.
    pub fn plain() -> Self {
        Self {
            filter: None,
            nested: HashMap::new(),
            take: None,
            skip: None,
            order_by: vec![],
            counts: RelationCounts::None,
            omit: OmitMap::new(),
        }
    }
}

/// An `omit` argument by field name: `true` leaves a scalar field out of the
/// result, `false` brings back one the schema marks `@omit`.
pub type OmitMap = HashMap<String, bool>;

/// pgvector nearest-neighbor search specification parsed from query args.
#[derive(Debug, Clone)]
pub struct VectorNearestQuery {
    /// Logical field name of the vector field.
    pub field: String,
    /// Query embedding.
    pub query: Vec<f32>,
    /// Distance metric used for ordering.
    pub metric: VectorMetric,
}

/// Parse query arguments from JSON into query components.
#[derive(Debug)]
pub struct QueryArgs {
    pub filter: Option<Expr>,
    pub order_by: Vec<OrderBy>,
    /// Absolute number of rows to fetch (direction is in `backward`).
    pub take: Option<i32>,
    /// Number of rows to skip (OFFSET); `None` for zero, so a first page runs
    /// the statement of the same query without `skip`, which PostgreSQL plans
    /// once rather than on every execution as it does a bound offset.
    pub skip: Option<u32>,
    /// Relation fields to eager-load. Key = logical field name.
    pub include: HashMap<String, IncludeNode>,
    /// Projection: set of logical field names to SELECT. Empty = select all
    /// columns. Holds `_count` too when `select` asks for relation counts, so a
    /// `select` of `_count` alone still projects only the primary key.
    pub select: HashSet<String>,
    /// The fields `omit` leaves out or brings back, when `select` is empty.
    /// Every other field follows the schema: an `@omit` field is left out.
    pub omit: OmitMap,
    /// Relation counts each row carries under `_count`, asked for in either
    /// `include` or `select`.
    pub counts: RelationCounts,
    /// Cursor for stable pagination: PK field name -> value, parsed from the `"cursor"` key.
    pub cursor: Option<HashMap<String, Value>>,
    /// True when the caller passed a negative `take`, requesting backward pagination.
    pub backward: bool,
    /// Columns to deduplicate on (maps to SELECT DISTINCT / DISTINCT ON).
    pub distinct: Vec<String>,
    /// Optional pgvector nearest-neighbor ordering.
    pub nearest: Option<VectorNearestQuery>,
    /// Optional per-partition row window, which makes `take`/`skip` apply once
    /// per group instead of once per result set. Set by the batched include
    /// path; never parsed from client args.
    pub partition: Option<PartitionWindow>,
    /// Optional extra table joined into the query. Set by the include path for
    /// an implicit many-to-many; never parsed from client args.
    pub join: Option<RelationJoin>,
    /// The function the read takes its rows from in place of the model's
    /// table, as the request names it.
    pub source: Option<SourceSpec>,
}

/// The `source` of a read as the request names it, before the read that runs
/// it finds the function in the schema.
#[derive(Debug, Clone)]
pub enum SourceSpec {
    /// From the JSON `source` argument, whose arguments still have to be
    /// converted.
    Json(FunctionSourceArgs),
    /// From the typed Rust arguments, whose values are converted already.
    Typed(FunctionSource),
}

/// A table joined into a `findMany` on top of the model's own, together with
/// the columns it contributes to every row.
///
/// Only the join table of an implicit many-to-many uses this: the relation has
/// no foreign key on either model, so the parent key each child belongs to has
/// to be read out of the join table and travel with the child row.
#[derive(Debug, Clone)]
pub struct RelationJoin {
    /// The joined table and its `ON` condition.
    pub clause: JoinClause,
    /// Decoding hint for each column of `clause.items`, in the same order.
    pub hints: Vec<Option<ValueHint>>,
}
