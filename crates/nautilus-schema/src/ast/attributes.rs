//! The attributes written on a field or on a declaration, including the
//! relation they define and the referential actions it takes.

use std::fmt;

use crate::span::Span;

use super::{
    ComputedKind, Expr, GrantAttribute, Ident, PolicyAttribute, StorageStrategy, TriggerAttribute,
};

/// A field-level attribute (@id, @unique, etc.).
#[derive(Debug, Clone, PartialEq)]
pub enum FieldAttribute {
    /// @id attribute.
    Id,
    /// @unique attribute.
    Unique,
    /// @default(value) attribute.
    /// The `Span` covers the full `@default(...)` token range.
    Default(Expr, Span),
    /// @map("name") attribute.
    Map(String),
    /// @store(json) attribute for array storage strategy.
    Store {
        /// Storage strategy (currently only "json" supported).
        strategy: StorageStrategy,
        /// Span of the entire attribute.
        span: Span,
    },
    /// @relation(...) attribute.
    Relation {
        /// name: "relationName" (optional, required for multiple relations)
        name: Option<String>,
        /// fields: [field1, field2]
        fields: Option<Vec<Ident>>,
        /// references: [field1, field2]
        references: Option<Vec<Ident>>,
        /// onDelete: Cascade | SetNull | ...
        on_delete: Option<ReferentialAction>,
        /// onUpdate: Cascade | SetNull | ...
        on_update: Option<ReferentialAction>,
        /// Span of the entire attribute.
        span: Span,
    },
    /// @updatedAt — auto-set to current timestamp on every write.
    UpdatedAt {
        /// Span covering `@updatedAt`.
        span: Span,
    },
    /// @computed(expr, Stored | Virtual) — database-generated column.
    Computed {
        /// Parsed SQL expression (e.g. `price * quantity`).
        expr: crate::sql_expr::SqlExpr,
        /// Whether the value is stored on disk or computed on every read.
        kind: ComputedKind,
        /// Span of the entire `@computed(...)` attribute.
        span: Span,
    },
    /// @check(bool_expr) — column-level CHECK constraint.
    Check {
        /// Parsed boolean expression (e.g. `age >= 0 AND age <= 150`).
        expr: crate::bool_expr::BoolExpr,
        /// Span of the entire `@check(...)` attribute.
        span: Span,
    },
    /// @ignore — the column exists in the database but Nautilus does not
    /// manage it: it is left out of the generated client and of every
    /// migration.
    Ignore {
        /// Span covering `@ignore`.
        span: Span,
    },
    /// @omit — the column is left out of every result unless a query asks
    /// for it, with `omit: {field: false}` or by naming it in `select`.
    Omit {
        /// Span covering `@omit`.
        span: Span,
    },
}

/// Referential actions for foreign key constraints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferentialAction {
    /// CASCADE action.
    Cascade,
    /// RESTRICT action.
    Restrict,
    /// NO ACTION.
    NoAction,
    /// SET NULL.
    SetNull,
    /// SET DEFAULT.
    SetDefault,
}

impl fmt::Display for ReferentialAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReferentialAction::Cascade => write!(f, "Cascade"),
            ReferentialAction::Restrict => write!(f, "Restrict"),
            ReferentialAction::NoAction => write!(f, "NoAction"),
            ReferentialAction::SetNull => write!(f, "SetNull"),
            ReferentialAction::SetDefault => write!(f, "SetDefault"),
        }
    }
}

/// Key direction of an indexed column: `sort:` in `@@index([field(sort: Desc)])`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SortOrder {
    /// Ascending, the default.
    #[default]
    Asc,
    /// Descending.
    Desc,
}

impl SortOrder {
    /// The spelling the schema language uses.
    pub fn as_str(self) -> &'static str {
        match self {
            SortOrder::Asc => "Asc",
            SortOrder::Desc => "Desc",
        }
    }
}

impl fmt::Display for SortOrder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Where NULLs sort in an indexed column: `nulls:` in
/// `@@index([field(nulls: Last)])`. PostgreSQL only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NullsOrder {
    /// `NULLS FIRST`.
    First,
    /// `NULLS LAST`.
    Last,
}

impl NullsOrder {
    /// The spelling the schema language uses.
    pub fn as_str(self) -> &'static str {
        match self {
            NullsOrder::First => "First",
            NullsOrder::Last => "Last",
        }
    }
}

impl fmt::Display for NullsOrder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The `(sort: …, nulls: …)` arguments written after one field of `@@index`,
/// as written: an argument left out stays `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IndexFieldOrder {
    /// `sort:` argument.
    pub sort: Option<SortOrder>,
    /// `nulls:` argument.
    pub nulls: Option<NullsOrder>,
    /// Span of the parenthesised arguments; `None` for a bare field.
    pub span: Option<Span>,
}

impl fmt::Display for IndexFieldOrder {
    /// Renders `(sort: Desc, nulls: Last)`, or nothing for a bare field.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut args = Vec::new();
        if let Some(sort) = self.sort {
            args.push(format!("sort: {sort}"));
        }
        if let Some(nulls) = self.nulls {
            args.push(format!("nulls: {nulls}"));
        }
        if args.is_empty() {
            return Ok(());
        }
        write!(f, "({})", args.join(", "))
    }
}

/// Renders the field list of `@@index`, each field followed by its order:
/// `createdAt(sort: Desc), id`.
pub fn format_index_fields(fields: &[Ident], orders: &[IndexFieldOrder]) -> String {
    fields
        .iter()
        .enumerate()
        .map(|(i, field)| match orders.get(i) {
            Some(order) => format!("{}{order}", field.value),
            None => field.value.clone(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Renders `@@rls` in its shortest form: `@@rls`, `@@rls(force: true)`,
/// `@@rls(false)`.
pub fn format_rls(enabled: bool, force: bool) -> String {
    match (enabled, force) {
        (true, false) => "@@rls".to_string(),
        (true, true) => "@@rls(force: true)".to_string(),
        (false, false) => "@@rls(false)".to_string(),
        (false, true) => "@@rls(false, force: true)".to_string(),
    }
}

/// A model-level attribute (@@map, @@id, etc.).
#[derive(Debug, Clone, PartialEq)]
pub enum ModelAttribute {
    /// @@map("table_name") attribute.
    Map(String),
    /// @@id([field1, field2]) composite primary key.
    Id(Vec<Ident>),
    /// @@unique([field1, field2]) composite unique constraint.
    Unique(Vec<Ident>),
    /// @@index([field1, field2(sort: Desc)], type: Hash, opclass: vector_l2_ops, m: 16, ef_construction: 64, name: "idx_name", map: "db_idx", where: active = true) index.
    Index {
        /// Fields that form the index key.
        fields: Vec<Ident>,
        /// The `(sort: …, nulls: …)` written after each entry of `fields`, at
        /// the same position; a bare field has [`IndexFieldOrder::default`].
        orders: Vec<IndexFieldOrder>,
        /// Optional index type (`type:` argument). `None` -> let the DBMS choose.
        index_type: Option<Ident>,
        /// Optional pgvector operator class (`opclass:` argument).
        opclass: Option<Ident>,
        /// Optional pgvector HNSW parameter (`m:`).
        m: Option<u32>,
        /// Optional pgvector HNSW parameter (`ef_construction:`).
        ef_construction: Option<u32>,
        /// Optional pgvector IVFFlat parameter (`lists:`).
        lists: Option<u32>,
        /// Optional logical name (`name:` argument).
        name: Option<String>,
        /// Optional physical DB name (`map:` argument).
        map: Option<String>,
        /// Optional partial-index predicate (`where:` argument). When set, the
        /// index only covers the rows for which the predicate holds.
        predicate: Option<crate::bool_expr::BoolExpr>,
        /// Span of the entire `@@index(...)` attribute.
        span: Span,
    },
    /// @@check(bool_expr) — table-level CHECK constraint.
    Check {
        /// Parsed boolean expression (e.g. `start_date < end_date`).
        expr: crate::bool_expr::BoolExpr,
        /// Span of the entire `@@check(...)` attribute.
        span: Span,
    },
    /// @@ignore — the table exists in the database but Nautilus does not
    /// manage it: it is left out of the generated client and of every
    /// migration.
    Ignore {
        /// Span covering `@@ignore`.
        span: Span,
    },
    /// @@external — the table belongs to another system (e.g. Supabase's
    /// `auth.users`): migrations never create, alter or drop it and it is left
    /// out of the generated client, but managed models may point foreign keys
    /// at it.
    External {
        /// Span covering `@@external`.
        span: Span,
    },
    /// @@rls, @@rls(force: true), @@rls(false) — PostgreSQL row-level security
    /// of the table. Without the attribute Nautilus leaves the table's setting
    /// as the database has it.
    Rls {
        /// Whether row-level security is on (`false` only for `@@rls(false)`).
        enabled: bool,
        /// Whether it also applies to the table owner (`force: true`).
        force: bool,
        /// Span covering the whole attribute.
        span: Span,
    },
    /// @@policy("owner reads", for: Select, to: [authenticated], using: "…") —
    /// a PostgreSQL row-level security policy of the table. Only a model with
    /// `@@rls` may declare it.
    Policy(PolicyAttribute),
    /// @@grant([Select], to: [anon], fields: [title]) — PostgreSQL privileges
    /// on the table, or on some of its columns, for roles the datasource's
    /// `roles` lists.
    Grant(GrantAttribute),
    /// @@trigger("touch", before: [Update], execute: touch_updated_at) — a
    /// PostgreSQL trigger on the table.
    Trigger(TriggerAttribute),
    /// @@schema("analytics") — the PostgreSQL schema that owns the table.
    Schema {
        /// Schema name, which must appear in the datasource's `schemas` list.
        name: String,
        /// Span covering `@@schema(...)`.
        span: Span,
    },
}
