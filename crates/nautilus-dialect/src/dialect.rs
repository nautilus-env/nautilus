//! The contract every dialect implements, and the rendered SQL it returns.

use nautilus_core::{Delete, Insert, Result, Select, Update, Value};

/// SQL query with bound parameters.
///
/// Separates the SQL text from parameter values for use with prepared statements.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
#[must_use]
pub struct Sql {
    /// The SQL query text with parameter placeholders.
    pub text: String,
    /// The parameter values to bind to the query.
    pub params: Vec<Value>,
    /// Whether the connector may keep the statement prepared on the
    /// connection and reuse it for later executions of the same text.
    ///
    /// The PostgreSQL dialect clears it for a SELECT whose offset is too deep
    /// to bind (see [`Dialect::binds_offset`]) and goes into the text: such a
    /// page is rarely asked for twice, and an unnamed statement is planned
    /// for the offset it carries without taking a place in the statement
    /// cache.
    pub persistent: bool,
}

impl Sql {
    /// A statement the connector may keep prepared.
    pub fn new(text: impl Into<String>, params: Vec<Value>) -> Self {
        Self {
            text: text.into(),
            params,
            persistent: true,
        }
    }

    /// A statement its caller wrote, which the connector does not keep
    /// prepared: its text is not one the ORM renders again, and a pooler such
    /// as PgBouncer in transaction mode may sit between the connections.
    pub fn raw(text: impl Into<String>, params: Vec<Value>) -> Self {
        Self {
            text: text.into(),
            params,
            persistent: false,
        }
    }
}

/// Rendered SQL with the original names of shortened result aliases.
///
/// Execute `sql`, then restore each returned SQL alias to its original name
/// before accessing or serializing the row. Raw SQL needs no such mapping.
#[derive(Debug, Clone, PartialEq)]
#[must_use]
pub struct SqlOutput {
    /// The statement and its bound values.
    pub sql: Sql,
    /// SQL alias and original result name, shared across returned rows.
    pub aliases: Vec<(String, std::sync::Arc<str>)>,
}

impl From<Sql> for SqlOutput {
    fn from(sql: Sql) -> Self {
        Self {
            sql,
            aliases: Vec::new(),
        }
    }
}

impl std::ops::Deref for SqlOutput {
    type Target = Sql;
    fn deref(&self) -> &Sql {
        &self.sql
    }
}

/// Trait for SQL dialect renderers.
///
/// Allows rendering AST queries into dialect-specific SQL strings.
pub trait Dialect {
    /// Render a SELECT with result-name metadata for provider alias limits.
    fn render_select_output_owned(&self, select: Select) -> Result<SqlOutput> {
        self.render_select_owned(select).map(Into::into)
    }

    /// Render an INSERT with result-name metadata for RETURNING columns.
    fn render_insert_output_owned(&self, insert: Insert) -> Result<SqlOutput> {
        self.render_insert_owned(insert).map(Into::into)
    }

    /// Render an UPDATE with result-name metadata for RETURNING columns.
    fn render_update_output_owned(&self, update: Update) -> Result<SqlOutput> {
        self.render_update_owned(update).map(Into::into)
    }

    /// Render a DELETE with result-name metadata for RETURNING columns.
    fn render_delete_output_owned(&self, delete: Delete) -> Result<SqlOutput> {
        self.render_delete_owned(delete).map(Into::into)
    }

    /// Whether this dialect natively supports the RETURNING clause
    /// on INSERT, UPDATE, and DELETE statements.
    ///
    /// Dialects that return `false` (e.g. MySQL) will have RETURNING
    /// emulated at the connector layer via separate queries.
    fn supports_returning(&self) -> bool {
        true
    }

    /// Whether a row of a multi-row INSERT can leave one of its columns to
    /// the default with `DEFAULT` ([`nautilus_core::InsertValue::Default`]).
    ///
    /// A dialect that returns `false` (SQLite) only writes the rows that leave
    /// the same columns out together, in a statement without those columns.
    fn supports_default_in_values(&self) -> bool {
        true
    }

    /// Whether this dialect can restrict a result set to one row per
    /// distinct-column combination on its own (PostgreSQL's `DISTINCT ON`).
    ///
    /// A dialect that returns `false` renders `SELECT DISTINCT`, which
    /// deduplicates whole rows and therefore cannot honour `distinct` by
    /// itself; the engine deduplicates the decoded rows instead.
    fn supports_distinct_on(&self) -> bool {
        false
    }

    /// Whether an ascending ORDER BY sorts NULL before non-NULL values.
    fn nulls_first_ascending(&self) -> bool {
        true
    }

    /// Whether the database orders the values of an enum column as the enum
    /// declares them, in comparisons and `MIN`/`MAX` as well as in ORDER BY.
    ///
    /// A dialect that returns `false` has the engine order an enum value by
    /// its position among the declared labels: SQLite stores the label as
    /// text, and MySQL sorts an `ENUM` column by declaration but compares its
    /// values, and takes their `MIN` and `MAX`, as text.
    fn orders_enums_by_declaration(&self) -> bool {
        false
    }

    /// Whether a SELECT that skips `skip` rows binds its offset, so the pages
    /// of a listing share one statement text, rather than writing it into the
    /// text. A statement with a written-in offset cannot be replayed for
    /// another one.
    fn binds_offset(&self, _skip: u32) -> bool {
        true
    }

    /// Whether an `IN` / `NOT IN` list of these values binds as one array
    /// parameter instead of one parameter per value. Such a list counts as a
    /// single parameter toward the backend's bind limit, however long it is.
    fn binds_list_as_array(&self, _values: &[Value]) -> bool {
        false
    }

    /// Whether a placeholder names its parameter by position (`$1`, `$2`,
    /// …) rather than standing for the next one (`?`).
    fn numbers_placeholders(&self) -> bool {
        false
    }

    /// Join the pieces of a raw statement with this dialect's placeholders:
    /// the first piece, the first parameter, the second piece, and so on.
    ///
    /// The pieces are written as they are; only the parameters are bound.
    /// There must be one piece more than there are parameters.
    fn render_raw(&self, pieces: &[String], params: Vec<Value>) -> Result<Sql> {
        if pieces.len() != params.len() + 1 {
            return Err(nautilus_core::Error::InvalidQuery(format!(
                "a raw statement in {} pieces takes {} parameters, not {}",
                pieces.len(),
                pieces.len().saturating_sub(1),
                params.len()
            )));
        }
        let numbered = self.numbers_placeholders();
        let mut text = String::with_capacity(pieces.iter().map(|piece| piece.len() + 4).sum());
        for (position, piece) in pieces.iter().enumerate() {
            if position > 0 {
                if numbered {
                    text.push('$');
                    crate::ident::push_usize(&mut text, position);
                } else {
                    text.push('?');
                }
            }
            text.push_str(piece);
        }
        Ok(Sql::raw(text, params))
    }

    /// Render an owned SELECT query into SQL, moving bound values out of the AST
    /// instead of cloning them. Use [`Self::render_select_output_owned`] when
    /// returned field names must survive provider identifier limits.
    fn render_select_owned(&self, select: Select) -> Result<Sql>;

    /// Render a borrowed SELECT query into SQL.
    ///
    /// Clones the AST once and delegates to [`Self::render_select_owned`]. Used by
    /// previews, tests, and other non-hot paths that only hold a `&Select`.
    fn render_select(&self, select: &Select) -> Result<Sql> {
        self.render_select_owned(select.clone())
    }

    /// Render an owned INSERT query into SQL, moving bound values out of the AST
    /// instead of cloning them.
    fn render_insert_owned(&self, insert: Insert) -> Result<Sql>;

    /// Render a borrowed INSERT query into SQL by cloning and delegating to
    /// [`Self::render_insert_owned`].
    fn render_insert(&self, insert: &Insert) -> Result<Sql> {
        self.render_insert_owned(insert.clone())
    }

    /// Render an owned UPDATE query into SQL, moving bound values out of the AST
    /// instead of cloning them.
    fn render_update_owned(&self, update: Update) -> Result<Sql>;

    /// Render a borrowed UPDATE query into SQL by cloning and delegating to
    /// [`Self::render_update_owned`].
    fn render_update(&self, update: &Update) -> Result<Sql> {
        self.render_update_owned(update.clone())
    }

    /// Render an owned DELETE query into SQL, moving bound values out of the AST
    /// instead of cloning them.
    fn render_delete_owned(&self, delete: Delete) -> Result<Sql>;

    /// Render a borrowed DELETE query into SQL by cloning and delegating to
    /// [`Self::render_delete_owned`].
    fn render_delete(&self, delete: &Delete) -> Result<Sql> {
        self.render_delete_owned(delete.clone())
    }
}
