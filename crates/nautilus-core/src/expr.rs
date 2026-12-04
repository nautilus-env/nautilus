//! Expression AST for building WHERE clauses and filters.

use crate::column::ColumnRef;
use crate::select::Select;
use crate::table::TableName;
use crate::value::Value;

/// Internal expression function marker rendered as pgvector `<->`.
pub const VECTOR_L2_DISTANCE_FUNCTION: &str = "__nautilus_vector_l2_distance";
/// Internal expression function marker rendered as pgvector `<#>`.
pub const VECTOR_INNER_PRODUCT_FUNCTION: &str = "__nautilus_vector_inner_product";
/// Internal expression function marker rendered as pgvector `<=>`.
pub const VECTOR_COSINE_DISTANCE_FUNCTION: &str = "__nautilus_vector_cosine_distance";

/// The function [`Expr::lower`] calls, which every supported database spells
/// `LOWER`.
pub const LOWER_FUNCTION: &str = "LOWER";

/// Internal function marker for the number of elements of a list column, with
/// a NULL list (one never written, which reads back empty) counted as empty.
///
/// PostgreSQL renders `COALESCE(cardinality(list), 0)`; SQLite and MySQL,
/// which store lists as JSON, measure the JSON array.
pub const LIST_LENGTH_FUNCTION: &str = "__nautilus_list_length";
/// Internal function marker for a list column with elements appended, as the
/// `SET` of an update writes it. The second argument is the bound array of the
/// elements.
///
/// PostgreSQL renders `(list || $1)`; MySQL merges the JSON arrays and SQLite
/// inserts each element at the end of the JSON array. A NULL list becomes the
/// appended elements.
pub const LIST_APPEND_FUNCTION: &str = "__nautilus_list_append";

/// Compare two JSON documents using the dialect's structural equality.
pub const JSON_EQUAL_FUNCTION: &str = "__nautilus_json_equal";

/// Internal aggregate marker for `MIN` over a UUID column.
///
/// PostgreSQL orders `uuid` values but has no `min` or `max` for them, so its
/// dialect aggregates their text, which sorts in the same order. The other
/// providers store UUIDs as text and render a plain `MIN`.
pub const UUID_MIN_FUNCTION: &str = "__nautilus_uuid_min";
/// Internal aggregate marker for `MAX` over a UUID column; see
/// [`UUID_MIN_FUNCTION`].
pub const UUID_MAX_FUNCTION: &str = "__nautilus_uuid_max";
/// Internal aggregate marker for `MIN` over a boolean column.
///
/// PostgreSQL has no `min` or `max` for `boolean` and renders `BOOL_AND`. The
/// other providers store booleans as integers and render a plain `MIN`.
pub const BOOLEAN_MIN_FUNCTION: &str = "__nautilus_boolean_min";
/// Internal aggregate marker for `MAX` over a boolean column, rendered as
/// `BOOL_OR` on PostgreSQL; see [`BOOLEAN_MIN_FUNCTION`].
pub const BOOLEAN_MAX_FUNCTION: &str = "__nautilus_boolean_max";

/// Cast applied when a nested composite field is rendered through JSON storage.
///
/// PostgreSQL stores composite fields natively and ignores this value. SQLite's
/// `json_extract` preserves scalar number types, so it also ignores this value.
/// MySQL JSON extraction returns JSON/text, so the dialect uses this hint to
/// keep numeric ordering numeric instead of lexicographic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsonPathCast {
    /// No cast; keep the extracted scalar as text/native JSON scalar.
    None,
    /// Cast to a signed integer.
    Signed,
    /// Cast to a floating-point number.
    Double,
    /// Cast to a wide decimal value.
    Decimal,
}

/// Relation filter operator used by generated relation helpers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelationFilterOp {
    /// At least one related row matches the child filter.
    Some,
    /// No related row matches the child filter.
    None,
    /// Every related row matches the child filter.
    Every,
}

/// Metadata needed to render or serialize a relation predicate.
#[derive(Debug, Clone, PartialEq)]
pub struct RelationFilter {
    /// Logical relation field name on the parent model.
    pub field: String,
    /// Database table name of the parent model.
    pub parent_table: String,
    /// Database table name of the related child model.
    pub target_table: TableName,
    /// Child-side foreign-key column name.
    pub fk_db: String,
    /// Parent-side referenced key column name.
    pub pk_db: String,
    /// Remaining (parent column, child column) pairs for a compound key.
    pub additional_key_columns: Vec<(String, String)>,
    /// Child filter to apply inside the relation predicate.
    pub filter: Box<Expr>,
    /// The join table, when the relation is an implicit many-to-many.
    ///
    /// `None` for every relation whose child rows carry the foreign key, where
    /// [`fk_db`](Self::fk_db) names that column. When set, `fk_db` names the
    /// child's own key instead, and the predicate reaches the children through
    /// the table described here.
    pub via: Option<RelationJoinTable>,
}

/// The table an implicit many-to-many keeps its links in, as a relation
/// predicate needs it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RelationJoinTable {
    /// Physical name of the join table.
    pub table: TableName,
    /// Join-table column holding the parent's key.
    pub parent_column: String,
    /// Join-table column holding the child's key.
    pub child_column: String,
}

/// Binary operators for expressions.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum BinaryOp {
    /// Equality (`=`).
    Eq,
    /// Not equal (`!=`).
    Ne,
    /// Less than (`<`).
    Lt,
    /// Less than or equal (`<=`).
    Le,
    /// Greater than (`>`).
    Gt,
    /// Greater than or equal (`>=`).
    Ge,
    /// Logical AND.
    And,
    /// Logical OR.
    Or,
    /// LIKE pattern matching.
    Like,
    /// LIKE pattern matching with an explicit `ESCAPE '\'` clause.
    ///
    /// Used by the substring operators (`contains` / `startsWith` / `endsWith`),
    /// whose search term is literal text: the engine escapes `%`, `_` and `\`
    /// in the term and this operator makes the escape character explicit, which
    /// SQLite requires and which MySQL and PostgreSQL accept.
    LikeEscape,
    /// Array contains (`@>` in PostgreSQL).
    ArrayContains,
    /// Array is contained by (`<@` in PostgreSQL).
    ArrayContainedBy,
    /// Array overlaps (`&&` in PostgreSQL).
    ArrayOverlaps,
    /// IN list membership.
    In,
    /// NOT IN list membership.
    NotIn,
    /// Arithmetic addition (`+`), as an atomic `increment` renders to.
    Add,
    /// Arithmetic subtraction (`-`), as an atomic `decrement` renders to.
    Sub,
    /// Arithmetic multiplication (`*`), as an atomic `multiply` renders to.
    Mul,
    /// Arithmetic division (`/`), as an atomic `divide` renders to.
    Div,
    /// Integer division truncated toward zero.
    IntDiv,
}

/// A SQL fragment emitted verbatim into the query text, **not** bound as a
/// parameter (e.g. literal key names in `json_build_object`).
///
/// Because the contained text bypasses parameter binding, it must never carry
/// untrusted user input. This newtype makes that contract explicit: a value can
/// only be created through [`LiteralSql::from_static`] (compile-time safe) or
/// [`LiteralSql::trusted`] (a deliberately-named, greppable assertion that the
/// caller vetted the string). The inner `String` is private, so an
/// `Expr::Literal` can never be built directly from a bare runtime string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiteralSql(String);

impl LiteralSql {
    /// Build from a compile-time string. Always safe: a `&'static str` baked into
    /// the binary can never be untrusted user input.
    #[must_use]
    pub fn from_static(text: &'static str) -> Self {
        Self(text.to_string())
    }

    /// Build from a runtime string the caller asserts is trusted (e.g. a schema
    /// column name), never raw user input. Prefer [`Self::from_static`] when the
    /// value is known at compile time.
    #[must_use]
    pub fn trusted(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    /// The underlying SQL text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Expression node for WHERE clauses and filters.
#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    /// Column reference.
    Column(ColumnRef),
    /// Field inside a composite value.
    ///
    /// Rendered as a native composite attribute on PostgreSQL and as JSON-path
    /// extraction on JSON-backed providers.
    CompositeField {
        /// Database table name.
        table: String,
        /// Database column name containing the composite/JSON value.
        column: String,
        /// Database field name inside the PostgreSQL composite type.
        field: String,
        /// JSON object key used by JSON-backed composite storage.
        json_key: String,
        /// Optional cast hint for JSON-backed providers.
        json_cast: JsonPathCast,
    },
    /// Parameter placeholder.
    Param(Value),
    /// Binary operation.
    Binary {
        /// Left operand.
        left: Box<Expr>,
        /// Operator.
        op: BinaryOp,
        /// Right operand.
        right: Box<Expr>,
    },
    /// Logical NOT.
    Not(Box<Expr>),
    /// Function call (e.g., json_agg, COALESCE).
    FunctionCall {
        /// Function name.
        name: String,
        /// Function arguments.
        args: Vec<Expr>,
    },
    /// SQL FILTER clause for aggregate functions (PostgreSQL).
    Filter {
        /// The aggregation expression.
        expr: Box<Expr>,
        /// The filter predicate.
        predicate: Box<Expr>,
    },
    /// EXISTS subquery predicate — compiles to `EXISTS (SELECT ...)`.
    Exists(Box<Select>),
    /// NOT EXISTS subquery predicate — compiles to `NOT EXISTS (SELECT ...)`.
    NotExists(Box<Select>),
    /// Relation predicate (`some` / `none` / `every`) with explicit relation metadata.
    Relation {
        /// Which relation operator to apply.
        op: RelationFilterOp,
        /// Relation metadata and nested child filter.
        relation: Box<RelationFilter>,
    },
    /// Scalar subquery — compiles to `(SELECT ...)`.
    ///
    /// The inner SELECT must return exactly one row and one column.  Used for
    /// correlated aggregate sub‑queries (e.g. relation includes) that must not
    /// produce a cartesian product when two or more relations are joined.
    ScalarSubquery(Box<Select>),
    /// IS NULL check — compiles to `expr IS NULL`.
    IsNull(Box<Expr>),
    /// IS NOT NULL check — compiles to `expr IS NOT NULL`.
    IsNotNull(Box<Expr>),
    /// A raw SQL string literal emitted verbatim (no parameter binding).
    ///
    /// Use this sparingly — only for values that must appear as SQL literals
    /// rather than positional parameters (e.g. keys in `json_build_object`).
    /// The [`LiteralSql`] newtype enforces that the text is trusted, never raw
    /// user input.
    Literal(LiteralSql),
    /// An ordered list of expressions for use in IN / NOT IN clauses.
    ///
    /// Rendered as a comma-separated sequence; the surrounding parentheses are
    /// added by the IN/NOT IN rendering path in each dialect.
    List(Vec<Expr>),
    /// CASE WHEN … THEN … ELSE NULL END.
    CaseWhen {
        /// The condition.
        condition: Box<Expr>,
        /// The THEN result.
        then: Box<Expr>,
    },
    /// `CASE operand WHEN w1 THEN r1 … END`: the result of the first branch
    /// whose value equals `operand`, or NULL when none does.
    Case {
        /// The value the branches are matched against.
        operand: Box<Expr>,
        /// `(WHEN value, THEN result)` pairs, tried in order.
        branches: Vec<(Expr, Expr)>,
    },
    /// An integer written into the SQL text rather than bound.
    Integer(i64),
    /// SQL wildcard `*` — used inside aggregate functions like `COUNT(*)`.
    Star,
}

impl Expr {
    /// Creates a reference to a bare column name, without a table qualifier.
    pub fn column(name: impl Into<String>) -> Self {
        Expr::Column(ColumnRef::new(name))
    }

    /// Creates a reference to `table.column`.
    pub fn qualified_column(table: impl Into<String>, name: impl Into<String>) -> Self {
        Expr::Column(ColumnRef::qualified(table, name))
    }

    /// Creates a reference to a field inside a composite column.
    pub fn composite_field(
        table: impl Into<String>,
        column: impl Into<String>,
        field: impl Into<String>,
        json_key: impl Into<String>,
        json_cast: JsonPathCast,
    ) -> Self {
        Expr::CompositeField {
            table: table.into(),
            column: column.into(),
            field: field.into(),
            json_key: json_key.into(),
            json_cast,
        }
    }

    /// Creates a parameter placeholder.
    pub fn param(value: impl Into<Value>) -> Self {
        Expr::Param(value.into())
    }

    /// Creates an equality comparison (`=`).
    #[must_use]
    pub fn eq(self, other: Expr) -> Self {
        Expr::Binary {
            left: Box::new(self),
            op: BinaryOp::Eq,
            right: Box::new(other),
        }
    }

    /// Creates a not-equal comparison (`!=`).
    #[must_use]
    pub fn ne(self, other: Expr) -> Self {
        Expr::Binary {
            left: Box::new(self),
            op: BinaryOp::Ne,
            right: Box::new(other),
        }
    }

    /// Creates a less-than comparison (`<`).
    #[must_use]
    pub fn lt(self, other: Expr) -> Self {
        Expr::Binary {
            left: Box::new(self),
            op: BinaryOp::Lt,
            right: Box::new(other),
        }
    }

    /// Creates a less-than-or-equal comparison (`<=`).
    #[must_use]
    pub fn le(self, other: Expr) -> Self {
        Expr::Binary {
            left: Box::new(self),
            op: BinaryOp::Le,
            right: Box::new(other),
        }
    }

    /// Creates a greater-than comparison (`>`).
    #[must_use]
    pub fn gt(self, other: Expr) -> Self {
        Expr::Binary {
            left: Box::new(self),
            op: BinaryOp::Gt,
            right: Box::new(other),
        }
    }

    /// Creates a greater-than-or-equal comparison (`>=`).
    #[must_use]
    pub fn ge(self, other: Expr) -> Self {
        Expr::Binary {
            left: Box::new(self),
            op: BinaryOp::Ge,
            right: Box::new(other),
        }
    }

    /// Creates a logical AND.
    #[must_use]
    pub fn and(self, other: Expr) -> Self {
        Expr::Binary {
            left: Box::new(self),
            op: BinaryOp::And,
            right: Box::new(other),
        }
    }

    /// Creates a logical OR.
    #[must_use]
    pub fn or(self, other: Expr) -> Self {
        Expr::Binary {
            left: Box::new(self),
            op: BinaryOp::Or,
            right: Box::new(other),
        }
    }

    /// Creates a LIKE pattern match.
    #[must_use]
    pub fn like(self, pattern: Expr) -> Self {
        Expr::Binary {
            left: Box::new(self),
            op: BinaryOp::Like,
            right: Box::new(pattern),
        }
    }

    /// Creates a LIKE pattern match whose pattern uses `\` as escape character.
    #[must_use]
    pub fn like_escape(self, pattern: Expr) -> Self {
        Expr::Binary {
            left: Box::new(self),
            op: BinaryOp::LikeEscape,
            right: Box::new(pattern),
        }
    }

    /// Creates an IN list membership check.
    #[must_use]
    pub fn in_list(self, exprs: Vec<Expr>) -> Self {
        Expr::Binary {
            left: Box::new(self),
            op: BinaryOp::In,
            right: Box::new(Expr::List(exprs)),
        }
    }

    /// Creates a NOT IN list membership check.
    #[must_use]
    pub fn not_in_list(self, exprs: Vec<Expr>) -> Self {
        Expr::Binary {
            left: Box::new(self),
            op: BinaryOp::NotIn,
            right: Box::new(Expr::List(exprs)),
        }
    }

    /// Creates a function call expression.
    pub fn function_call(name: impl Into<String>, args: Vec<Expr>) -> Self {
        Expr::FunctionCall {
            name: name.into(),
            args,
        }
    }

    /// Folds a text operand to lower case: `LOWER(expr)`.
    ///
    /// A comparison whose two operands are both folded is case-insensitive,
    /// and the filter wire format writes it as the operator with
    /// `"mode": "insensitive"`. An `IN` list folds each of its items.
    pub fn lower(expr: Expr) -> Self {
        Expr::FunctionCall {
            name: LOWER_FUNCTION.to_string(),
            args: vec![expr],
        }
    }

    /// The operand of a [`lower`](Self::lower) call, or `None` for any other
    /// expression.
    #[must_use]
    pub fn lowered_operand(&self) -> Option<&Expr> {
        match self {
            Expr::FunctionCall { name, args } if name == LOWER_FUNCTION => match args.as_slice() {
                [operand] => Some(operand),
                _ => None,
            },
            _ => None,
        }
    }

    /// Rows whose list holds every element of `items` (`@>` on PostgreSQL).
    ///
    /// A list never written is NULL in the database and reads back empty, and
    /// the predicate treats it as empty: false for it, so its negation is
    /// true. With no `items` it holds for every row.
    pub fn list_has_every(list: Expr, items: Vec<Value>) -> Self {
        if items.is_empty() {
            return Expr::list_length(list).ge(Expr::param(0));
        }
        Expr::list_element_predicate(list, BinaryOp::ArrayContains, items)
    }

    /// Rows whose list holds at least one element of `items` (`&&` on
    /// PostgreSQL). A NULL list counts as empty, as for
    /// [`list_has_every`](Self::list_has_every). With no `items` it holds for
    /// no row.
    pub fn list_has_some(list: Expr, items: Vec<Value>) -> Self {
        if items.is_empty() {
            return Expr::list_length(list).lt(Expr::param(0));
        }
        Expr::list_element_predicate(list, BinaryOp::ArrayOverlaps, items)
    }

    /// `list <op> items AND list IS NOT NULL`: the test alone is NULL for a
    /// NULL list on PostgreSQL and MySQL, and so is its negation, which would
    /// leave the row out of a `NOT`. The second test keeps the index on
    /// `list` usable, where a `COALESCE` around the list would not.
    fn list_element_predicate(list: Expr, op: BinaryOp, items: Vec<Value>) -> Self {
        Expr::Binary {
            left: Box::new(list.clone()),
            op,
            right: Box::new(Expr::Param(Value::Array(items))),
        }
        .and(list.is_not_null())
    }

    /// The list, operator and elements of a predicate built by
    /// [`list_has_every`](Self::list_has_every) or
    /// [`list_has_some`](Self::list_has_some) with elements, or `None` for
    /// any other expression.
    #[must_use]
    pub fn list_element_parts(&self) -> Option<(&Expr, &BinaryOp, &[Value])> {
        let Expr::Binary {
            left,
            op: BinaryOp::And,
            right,
        } = self
        else {
            return None;
        };
        let (
            Expr::Binary {
                left: list,
                op: op @ (BinaryOp::ArrayContains | BinaryOp::ArrayOverlaps),
                right: items,
            },
            Expr::IsNotNull(checked),
        ) = (left.as_ref(), right.as_ref())
        else {
            return None;
        };
        match items.as_ref() {
            Expr::Param(Value::Array(items)) if checked == list => Some((list, op, items)),
            _ => None,
        }
    }

    /// The number of elements of a list, 0 for a NULL list. See
    /// [`LIST_LENGTH_FUNCTION`].
    pub fn list_length(list: Expr) -> Self {
        Expr::function_call(LIST_LENGTH_FUNCTION, vec![list])
    }

    /// `list` with `items` appended, the right-hand side of an update's `SET`.
    /// With no `items`, `list` itself. See [`LIST_APPEND_FUNCTION`].
    pub fn list_append(list: Expr, items: Vec<Value>) -> Self {
        if items.is_empty() {
            return list;
        }
        Expr::function_call(
            LIST_APPEND_FUNCTION,
            vec![list, Expr::Param(Value::Array(items))],
        )
    }

    /// Creates an internal vector-distance expression for pgvector ordering.
    pub fn vector_distance(metric: crate::args::VectorMetric, left: Expr, right: Expr) -> Self {
        let function = match metric {
            crate::args::VectorMetric::L2 => VECTOR_L2_DISTANCE_FUNCTION,
            crate::args::VectorMetric::InnerProduct => VECTOR_INNER_PRODUCT_FUNCTION,
            crate::args::VectorMetric::Cosine => VECTOR_COSINE_DISTANCE_FUNCTION,
        };
        Expr::function_call(function, vec![left, right])
    }

    /// Creates a json_agg() aggregate function.
    pub fn json_agg(expr: Expr) -> Self {
        Expr::FunctionCall {
            name: "json_agg".to_string(),
            args: vec![expr],
        }
    }

    /// Creates a json_build_object() function with key-value pairs.
    ///
    /// Keys are emitted as SQL string literals (not bound parameters) because
    /// `json_build_object` requires literal key names in all supported dialects.
    ///
    /// # Safety
    ///
    /// Keys must be static/compile-time strings. Never pass untrusted input as
    /// a key — use [`Expr::param`] for that and handle it in application logic.
    pub fn json_build_object(pairs: Vec<(String, Expr)>) -> Self {
        let args: Vec<Expr> = pairs
            .into_iter()
            .flat_map(|(key, value)| vec![Expr::Literal(LiteralSql::trusted(key)), value])
            .collect();

        Expr::FunctionCall {
            name: "json_build_object".to_string(),
            args,
        }
    }

    /// Creates a COALESCE() function to return first non-NULL value.
    pub fn coalesce(exprs: Vec<Expr>) -> Self {
        Expr::FunctionCall {
            name: "COALESCE".to_string(),
            args: exprs,
        }
    }

    /// Creates an IS NOT NULL check — compiles to `expr IS NOT NULL`.
    #[must_use]
    pub fn is_not_null(self) -> Self {
        Expr::IsNotNull(Box::new(self))
    }

    /// Creates an IS NULL check — compiles to `expr IS NULL`.
    #[must_use]
    pub fn is_null(self) -> Self {
        Expr::IsNull(Box::new(self))
    }

    /// Adds a FILTER clause to an aggregate expression (PostgreSQL).
    #[must_use]
    pub fn filter(self, predicate: Expr) -> Self {
        Expr::Filter {
            expr: Box::new(self),
            predicate: Box::new(predicate),
        }
    }

    /// Creates an EXISTS subquery predicate.
    pub fn exists(subquery: Select) -> Self {
        Expr::Exists(Box::new(subquery))
    }

    /// Creates a NOT EXISTS subquery predicate.
    pub fn not_exists(subquery: Select) -> Self {
        Expr::NotExists(Box::new(subquery))
    }

    /// Creates a relation predicate that reaches the children through a join
    /// table, for an implicit many-to-many.
    ///
    /// `fk_db` names the child's own key column here, not a foreign key: the
    /// link between parent and child is a row of `via`, not a column of either.
    #[allow(clippy::too_many_arguments)]
    pub fn relation_through(
        op: RelationFilterOp,
        field: impl Into<String>,
        parent_table: impl Into<String>,
        target_table: impl Into<TableName>,
        fk_db: impl Into<String>,
        pk_db: impl Into<String>,
        via: RelationJoinTable,
        filter: Expr,
    ) -> Self {
        Expr::Relation {
            op,
            relation: Box::new(RelationFilter {
                field: field.into(),
                parent_table: parent_table.into(),
                target_table: target_table.into(),
                fk_db: fk_db.into(),
                pk_db: pk_db.into(),
                additional_key_columns: Vec::new(),
                filter: Box::new(filter),
                via: Some(via),
            }),
        }
    }

    /// Creates a relation predicate using the given (parent, child) key pairs.
    pub fn relation_on(
        op: RelationFilterOp,
        field: impl Into<String>,
        parent_table: impl Into<String>,
        target_table: impl Into<TableName>,
        first_key: (impl Into<String>, impl Into<String>),
        additional_keys: &[(&str, &str)],
        filter: Expr,
    ) -> Self {
        Self::Relation {
            op,
            relation: Box::new(RelationFilter {
                field: field.into(),
                parent_table: parent_table.into(),
                target_table: target_table.into(),
                fk_db: first_key.1.into(),
                pk_db: first_key.0.into(),
                additional_key_columns: additional_keys
                    .iter()
                    .map(|&(parent, child)| (parent.to_owned(), child.to_owned()))
                    .collect(),
                filter: Box::new(filter),
                via: None,
            }),
        }
    }

    /// Creates a relation `some` predicate.
    pub fn relation_some(
        field: impl Into<String>,
        parent_table: impl Into<String>,
        target_table: impl Into<TableName>,
        fk_db: impl Into<String>,
        pk_db: impl Into<String>,
        filter: Expr,
    ) -> Self {
        Self::relation_on(
            RelationFilterOp::Some,
            field,
            parent_table,
            target_table,
            (pk_db, fk_db),
            &[],
            filter,
        )
    }

    /// Creates a relation `none` predicate.
    pub fn relation_none(
        field: impl Into<String>,
        parent_table: impl Into<String>,
        target_table: impl Into<TableName>,
        fk_db: impl Into<String>,
        pk_db: impl Into<String>,
        filter: Expr,
    ) -> Self {
        Self::relation_on(
            RelationFilterOp::None,
            field,
            parent_table,
            target_table,
            (pk_db, fk_db),
            &[],
            filter,
        )
    }

    /// Creates a relation `every` predicate.
    pub fn relation_every(
        field: impl Into<String>,
        parent_table: impl Into<String>,
        target_table: impl Into<TableName>,
        fk_db: impl Into<String>,
        pk_db: impl Into<String>,
        filter: Expr,
    ) -> Self {
        Self::relation_on(
            RelationFilterOp::Every,
            field,
            parent_table,
            target_table,
            (pk_db, fk_db),
            &[],
            filter,
        )
    }

    /// Creates a scalar subquery expression `(SELECT ...)`.
    ///
    /// The inner SELECT must return exactly one column and at most one row.
    pub fn scalar_subquery(subquery: Select) -> Self {
        Expr::ScalarSubquery(Box::new(subquery))
    }

    /// Creates a `CASE WHEN condition THEN result ELSE NULL END` expression.
    pub fn case_when(condition: Expr, then: Expr) -> Self {
        Expr::CaseWhen {
            condition: Box::new(condition),
            then: Box::new(then),
        }
    }

    /// Creates a `CASE operand WHEN … THEN … END` expression from its
    /// `(WHEN value, THEN result)` branches.
    pub fn case(operand: Expr, branches: Vec<(Expr, Expr)>) -> Self {
        Expr::Case {
            operand: Box::new(operand),
            branches,
        }
    }

    /// Creates an integer written into the SQL text.
    pub fn integer(value: i64) -> Self {
        Expr::Integer(value)
    }

    /// The position of `value` among `labels`, from 0, or NULL when it is
    /// none of them: `CASE value WHEN 'a' THEN 0 WHEN 'b' THEN 1 … END`.
    ///
    /// Sorting by it orders the labels as `labels` lists them, whatever order
    /// the database gives their text: it orders an enum by declaration where
    /// the database compares its values as text.
    pub fn label_rank(value: Expr, labels: &[&str]) -> Self {
        Self::case(
            value,
            labels
                .iter()
                .zip(0_i64..)
                .map(|(label, position)| {
                    (
                        Expr::Literal(LiteralSql::trusted(*label)),
                        Expr::integer(position),
                    )
                })
                .collect(),
        )
    }

    /// The label at position `rank` among `labels`, the inverse of
    /// [`Expr::label_rank`].
    pub fn label_at(rank: Expr, labels: &[&str]) -> Self {
        Self::case(
            rank,
            labels
                .iter()
                .zip(0_i64..)
                .map(|(label, position)| {
                    (
                        Expr::integer(position),
                        Expr::Literal(LiteralSql::trusted(*label)),
                    )
                })
                .collect(),
        )
    }

    /// Creates the SQL wildcard `*` (for use in `COUNT(*)`).
    pub fn star() -> Self {
        Expr::Star
    }

    /// Qualifies with `alias` the columns this expression qualifies with
    /// `table`, as it has to read once `table` goes by `alias` in its query.
    ///
    /// A subquery's filter and join conditions are followed unless the
    /// subquery reads `table` under its own name (in its `FROM` or a join),
    /// where the name means the subquery's rows. A relation predicate whose
    /// parent is `table` takes `alias` as its parent; its child filter names
    /// the child table and is left alone.
    pub fn requalify_table(&mut self, table: &str, alias: &str) {
        match self {
            Expr::Column(column) => {
                if column.table() == Some(table) {
                    column.table = Some(std::borrow::Cow::Owned(alias.to_string()));
                }
            }
            Expr::CompositeField {
                table: column_table,
                ..
            } => {
                if column_table == table {
                    *column_table = alias.to_string();
                }
            }
            Expr::Binary { left, right, .. }
            | Expr::Filter {
                expr: left,
                predicate: right,
            }
            | Expr::CaseWhen {
                condition: left,
                then: right,
            } => {
                left.requalify_table(table, alias);
                right.requalify_table(table, alias);
            }
            Expr::Not(inner) | Expr::IsNull(inner) | Expr::IsNotNull(inner) => {
                inner.requalify_table(table, alias);
            }
            Expr::Case { operand, branches } => {
                operand.requalify_table(table, alias);
                for (when, then) in branches {
                    when.requalify_table(table, alias);
                    then.requalify_table(table, alias);
                }
            }
            Expr::FunctionCall { args: items, .. } | Expr::List(items) => {
                for item in items {
                    item.requalify_table(table, alias);
                }
            }
            Expr::Exists(select) | Expr::NotExists(select) | Expr::ScalarSubquery(select) => {
                let reads_table = (select.table.name == table && select.table_alias.is_none())
                    || select.joins.iter().any(|join| join.table.name == table);
                if !reads_table {
                    if let Some(filter) = select.filter.as_mut() {
                        filter.requalify_table(table, alias);
                    }
                    for join in &mut select.joins {
                        join.on.requalify_table(table, alias);
                    }
                }
            }
            Expr::Relation { relation, .. } => {
                if relation.parent_table == table {
                    relation.parent_table = alias.to_string();
                }
            }
            Expr::Param(_) | Expr::Literal(_) | Expr::Integer(_) | Expr::Star => {}
        }
    }
}

/// Implements the `!` operator for expressions, producing a SQL `NOT` clause.
impl std::ops::Not for Expr {
    type Output = Self;

    fn not(self) -> Self::Output {
        Expr::Not(Box::new(self))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_column_expr() {
        let expr = Expr::column("email");
        match expr {
            Expr::Column(column) => assert_eq!(column, ColumnRef::new("email")),
            _ => panic!("Expected Column variant"),
        }
    }

    #[test]
    fn test_param_expr() {
        let expr = Expr::param(42i64);
        match expr {
            Expr::Param(Value::I64(42)) => {}
            _ => panic!("Expected Param with I64(42)"),
        }
    }

    #[test]
    fn test_binary_ops() {
        let col = Expr::column("age");
        let val = Expr::param(18i64);

        let expr = col.ge(val);
        match expr {
            Expr::Binary { op, .. } => assert_eq!(op, BinaryOp::Ge),
            _ => panic!("Expected Binary expression"),
        }
    }

    #[test]
    fn test_complex_expr() {
        let expr = Expr::column("age")
            .ge(Expr::param(18i64))
            .and(Expr::column("email").like(Expr::param("%@gmail.com")));

        match expr {
            Expr::Binary { op, .. } => assert_eq!(op, BinaryOp::And),
            _ => panic!("Expected Binary AND expression"),
        }
    }

    #[test]
    fn test_not_expr() {
        let expr = !Expr::column("active").eq(Expr::param(true));
        match expr {
            Expr::Not(_) => {}
            _ => panic!("Expected Not expression"),
        }
    }

    #[test]
    fn test_in_list() {
        let expr = Expr::column("status").in_list(vec![
            Expr::param(Value::String("active".to_string())),
            Expr::param(Value::String("pending".to_string())),
        ]);
        match expr {
            Expr::Binary { op, .. } => assert_eq!(op, BinaryOp::In),
            _ => panic!("Expected Binary IN expression"),
        }
    }

    #[test]
    fn test_not_in_list() {
        let expr = Expr::column("role").not_in_list(vec![
            Expr::param(Value::String("admin".to_string())),
            Expr::param(Value::String("superuser".to_string())),
        ]);
        match expr {
            Expr::Binary { op, .. } => assert_eq!(op, BinaryOp::NotIn),
            _ => panic!("Expected Binary NOT IN expression"),
        }
    }

    #[test]
    fn test_relation_predicate() {
        let expr = Expr::relation_some(
            "posts",
            "users",
            "posts",
            "author_id",
            "id",
            Expr::qualified_column("posts", "published").eq(Expr::param(true)),
        );
        match expr {
            Expr::Relation { op, relation } => {
                assert_eq!(op, RelationFilterOp::Some);
                assert_eq!(relation.field, "posts");
                assert_eq!(relation.parent_table, "users");
                assert_eq!(relation.target_table, "posts");
                assert_eq!(relation.fk_db, "author_id");
                assert_eq!(relation.pk_db, "id");
            }
            _ => panic!("Expected relation predicate"),
        }
    }

    fn correlated(select: &Expr) -> &Expr {
        match select {
            Expr::Exists(select) => select.filter.as_ref().unwrap(),
            other => panic!("expected EXISTS, got {other:?}"),
        }
    }

    #[test]
    fn requalify_table_follows_only_the_subqueries_that_do_not_read_the_table() {
        let outer = || Expr::qualified_column("Node", "id");
        let mut filter = Expr::qualified_column("Node", "label")
            .eq(Expr::param("a"))
            .and(Expr::qualified_column("Other", "id").eq(Expr::column("x")))
            .and(Expr::exists(
                Select::from_table("Comment")
                    .filter(Expr::qualified_column("Comment", "node_id").eq(outer()))
                    .build()
                    .unwrap(),
            ))
            .and(Expr::exists(
                Select::from_table("Node")
                    .table_alias("deeper")
                    .filter(Expr::qualified_column("deeper", "parent_id").eq(outer()))
                    .build()
                    .unwrap(),
            ))
            .and(Expr::exists(
                Select::from_table("Node")
                    .filter(Expr::qualified_column("Node", "parent_id").eq(outer()))
                    .build()
                    .unwrap(),
            ))
            .and(Expr::exists(
                Select::from_table("_Links")
                    .inner_join("Node", outer().eq(Expr::column("b")), Vec::new())
                    .filter(Expr::qualified_column("_Links", "a").eq(outer()))
                    .build()
                    .unwrap(),
            ))
            .and(Expr::relation_some(
                "children",
                "Node",
                "Node",
                "parent_id",
                "id",
                Expr::qualified_column("Node", "label").eq(Expr::param("b")),
            ));

        filter.requalify_table("Node", "alias");

        let mut conjuncts = Vec::new();
        let mut rest = &filter;
        while let Expr::Binary {
            left,
            op: BinaryOp::And,
            right,
        } = rest
        {
            conjuncts.push(right.as_ref());
            rest = left;
        }
        conjuncts.push(rest);
        conjuncts.reverse();
        let [label, other, comment, deeper, own, joined, relation] = conjuncts[..] else {
            panic!("expected seven conjuncts, got {conjuncts:?}");
        };

        let aliased = Expr::qualified_column("alias", "id");
        assert_eq!(
            label,
            &Expr::qualified_column("alias", "label").eq(Expr::param("a"))
        );
        assert_eq!(
            other,
            &Expr::qualified_column("Other", "id").eq(Expr::column("x"))
        );
        assert_eq!(
            correlated(comment),
            &Expr::qualified_column("Comment", "node_id").eq(aliased.clone())
        );
        assert_eq!(
            correlated(deeper),
            &Expr::qualified_column("deeper", "parent_id").eq(aliased)
        );
        assert_eq!(
            correlated(own),
            &Expr::qualified_column("Node", "parent_id").eq(outer())
        );
        assert_eq!(
            correlated(joined),
            &Expr::qualified_column("_Links", "a").eq(outer())
        );
        let Expr::Relation { relation, .. } = relation else {
            panic!("expected a relation predicate");
        };
        assert_eq!(relation.parent_table, "alias");
        assert_eq!(
            *relation.filter,
            Expr::qualified_column("Node", "label").eq(Expr::param("b"))
        );
    }
}
