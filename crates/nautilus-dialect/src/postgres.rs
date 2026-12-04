//! PostgreSQL SQL dialect renderer.

use crate::dialect::{Dialect, Sql, SqlOutput};
use crate::macros::expressions::render_expr_common_mut;
use crate::macros::select::render_select_body_core_mut;
use crate::macros::write::{
    render_delete_body_mut, render_insert_body_mut, render_on_conflict_body_mut,
    render_update_body_mut,
};
use crate::output_aliases::{OutputAliases, column_name};
use nautilus_core::{BinaryOp, Delete, Expr, Insert, OnConflict, Result, Select, Update, Value};

/// PostgreSQL SQL dialect renderer.
///
/// Uses `$1, $2, ...` numbered parameter placeholders and double-quoted identifiers.
/// Supports `RETURNING`, `DISTINCT ON`, PostgreSQL array operators, UUID type casts,
/// and `FILTER (WHERE ...)` on aggregates.
#[derive(Debug, Clone, Copy)]
pub struct PostgresDialect;

/// The deepest offset PostgreSQL binds; see [`PostgresDialect::binds_offset`].
const MAX_BOUND_OFFSET: u32 = 1_000;

/// The shortest list PostgreSQL binds as one array; see
/// [`PostgresDialect::binds_list_as_array`].
const MIN_ARRAY_LIST_LEN: usize = 10;

impl Dialect for PostgresDialect {
    fn supports_distinct_on(&self) -> bool {
        true
    }

    fn nulls_first_ascending(&self) -> bool {
        false
    }

    fn orders_enums_by_declaration(&self) -> bool {
        true
    }

    fn numbers_placeholders(&self) -> bool {
        true
    }

    /// Binds an offset up to 1,000 and writes a deeper one into the text.
    ///
    /// After five executions PostgreSQL may switch a prepared statement to a
    /// generic plan, built as if the offset skipped a tenth of the rows, and
    /// keep it for every later offset: once deep pages have run, a shallow
    /// page could be served by a scan and a sort of the whole table instead of
    /// a few index entries. The generic plan can only win when the offsets the
    /// statement sees reach a tenth of its rows, so offsets up to 1,000 allow
    /// it only for a result of fewer than about 10,000 rows, where every plan
    /// is cheap. A deeper page is planned for its own offset, as an unnamed
    /// statement: see [`Sql::persistent`].
    fn binds_offset(&self, skip: u32) -> bool {
        skip <= MAX_BOUND_OFFSET
    }

    /// Binds a list of at least ten values of one array element type as one
    /// array, rendered `= ANY($1)` / `<> ALL($1)`, and leaves a shorter list,
    /// or one holding a `NULL` or a value with no array type, an `IN` list.
    ///
    /// PostgreSQL plans a prepared `= ANY($1)` generically as if the array
    /// held ten elements. For a shorter array the plan made for its own values
    /// always costs less, so the statement would be planned again on every
    /// execution, where a short `IN` list moves to its generic plan after five.
    /// From ten values up, lists of every length share one statement and one
    /// generic plan.
    fn binds_list_as_array(&self, values: &[Value]) -> bool {
        is_array_list(values.iter().map(Some))
    }
    fn render_select_owned(&self, select: Select) -> Result<Sql> {
        Self::render_select_with_aliases(select, OutputAliases::default()).map(|output| output.sql)
    }
    fn render_select_output_owned(&self, select: Select) -> Result<SqlOutput> {
        let aliases = OutputAliases::for_select(&select);
        Self::render_select_with_aliases(select, aliases)
    }
    fn render_insert_owned(&self, insert: Insert) -> Result<Sql> {
        Self::render_insert_with_aliases(insert, OutputAliases::default()).map(|output| output.sql)
    }
    fn render_insert_output_owned(&self, insert: Insert) -> Result<SqlOutput> {
        let aliases = OutputAliases::for_returning(&insert.returning);
        Self::render_insert_with_aliases(insert, aliases)
    }
    fn render_update_owned(&self, update: Update) -> Result<Sql> {
        Self::render_update_with_aliases(update, OutputAliases::default()).map(|output| output.sql)
    }
    fn render_update_output_owned(&self, update: Update) -> Result<SqlOutput> {
        let aliases = OutputAliases::for_returning(&update.returning);
        Self::render_update_with_aliases(update, aliases)
    }
    fn render_delete_owned(&self, delete: Delete) -> Result<Sql> {
        Self::render_delete_with_aliases(delete, OutputAliases::default()).map(|output| output.sql)
    }
    fn render_delete_output_owned(&self, delete: Delete) -> Result<SqlOutput> {
        let aliases = OutputAliases::for_returning(&delete.returning);
        Self::render_delete_with_aliases(delete, aliases)
    }
}

impl PostgresDialect {
    fn render_select_with_aliases(mut select: Select, aliases: OutputAliases) -> Result<SqlOutput> {
        let mut ctx =
            RenderContext::with_estimate(crate::render_estimate::estimate_select_render(&select));
        ctx.aliases = aliases;
        render_select_body_core_mut!(&mut ctx, &mut select, '"', render_expr_owned, true, "");
        Ok(ctx.finish())
    }

    fn render_insert_with_aliases(mut insert: Insert, aliases: OutputAliases) -> Result<SqlOutput> {
        crate::clauses::check_defaults_only_insert(&insert, "PostgreSQL", true)?;
        let mut ctx =
            RenderContext::with_estimate(crate::render_estimate::estimate_insert_render(&insert));
        ctx.aliases = aliases;
        render_insert_body_mut!(
            &mut ctx,
            &mut insert,
            '"',
            true,
            postgres_assignment_cast,
            render_on_conflict,
            crate::clauses::insert_into,
            crate::clauses::DefaultsOnlyRows::DefaultValues
        );
        Ok(ctx.finish())
    }

    fn render_update_with_aliases(mut update: Update, aliases: OutputAliases) -> Result<SqlOutput> {
        let mut ctx =
            RenderContext::with_estimate(crate::render_estimate::estimate_update_render(&update));
        ctx.aliases = aliases;
        render_update_body_mut!(
            &mut ctx,
            &mut update,
            '"',
            render_expr_owned,
            true,
            postgres_assignment_cast
        );
        Ok(ctx.finish())
    }

    fn render_delete_with_aliases(mut delete: Delete, aliases: OutputAliases) -> Result<SqlOutput> {
        let mut ctx =
            RenderContext::with_estimate(crate::render_estimate::estimate_delete_render(&delete));
        ctx.aliases = aliases;
        render_delete_body_mut!(&mut ctx, &mut delete, '"', render_expr_owned, true);
        Ok(ctx.finish())
    }
}

struct RenderContext {
    sql: String,
    params: Vec<Value>,
    aliases: OutputAliases,
    persistent: bool,
}

impl RenderContext {
    fn finish(self) -> SqlOutput {
        SqlOutput {
            sql: Sql {
                text: self.sql,
                params: self.params,
                persistent: self.persistent,
            },
            aliases: self.aliases.into_restored(),
        }
    }

    /// Bind a SELECT's offset, or write a deep one into the text and keep
    /// the statement from being prepared: see [`PostgresDialect::binds_offset`].
    fn push_offset(&mut self, skip: u32) {
        if PostgresDialect.binds_offset(skip) {
            self.push_param(Value::I64(i64::from(skip)));
        } else {
            crate::ident::push_u32(&mut self.sql, skip);
            self.persistent = false;
        }
    }

    fn push_result_alias(&mut self, original: &str, quote: char) {
        crate::ident::push_quoted_identifier(&mut self.sql, self.aliases.sql_name(original), quote);
    }

    fn push_column_order(&mut self, order: &nautilus_core::OrderBy, quote: char) {
        if let Some(alias) = self.aliases.computed_column_sql_name(&order.column) {
            crate::ident::push_quoted_identifier(&mut self.sql, alias, quote);
            crate::clauses::push_direction(&mut self.sql, order.direction);
        } else {
            crate::clauses::push_column_order(&mut self.sql, order, quote);
        }
    }

    fn push_distinct(
        &mut self,
        distinct: &[nautilus_core::ColumnRef],
        distinct_on: bool,
        quote: char,
    ) {
        if self.aliases.is_empty() || !distinct_on {
            crate::clauses::push_distinct(&mut self.sql, distinct, distinct_on, quote);
            return;
        }
        if distinct.is_empty() {
            return;
        }
        self.sql.push_str("DISTINCT ON (");
        for (index, column) in distinct.iter().enumerate() {
            if index > 0 {
                self.sql.push_str(", ");
            }
            if let Some(alias) = self.aliases.computed_column_sql_name(column) {
                crate::ident::push_quoted_identifier(&mut self.sql, alias, quote);
            } else {
                crate::ident::push_column_reference(&mut self.sql, column, quote);
            }
        }
        self.sql.push_str(") ");
    }

    fn push_aliased_column(&mut self, column: &nautilus_core::ColumnMarker, quote: char) {
        if self.aliases.is_empty() {
            crate::clauses::push_aliased_column(&mut self.sql, column, quote);
            return;
        }
        crate::ident::push_qualified_identifier(&mut self.sql, &column.table, &column.name, quote);
        self.sql.push_str(" AS ");
        self.push_result_alias(&column_name(column), quote);
    }

    fn push_window_projection(&mut self, select: &Select, quote: char) {
        if self.aliases.is_empty() {
            crate::clauses::push_window_projection(&mut self.sql, select, quote);
            return;
        }
        let mut first = true;
        for item in select
            .items
            .iter()
            .chain(select.joins.iter().flat_map(|join| &join.items))
        {
            if !first {
                self.sql.push_str(", ");
            }
            first = false;
            match item {
                nautilus_core::SelectItem::Column(column) => {
                    self.push_result_alias(&column_name(column), quote)
                }
                nautilus_core::SelectItem::Computed { alias, .. } => {
                    self.push_result_alias(alias, quote)
                }
            }
        }
        if first {
            self.sql.push('*');
        }
    }

    fn push_returning(&mut self, columns: &[nautilus_core::ColumnMarker], quote: char) {
        if columns.is_empty() {
            return;
        }
        self.sql.push_str(" RETURNING ");
        for (index, column) in columns.iter().enumerate() {
            if index > 0 {
                self.sql.push_str(", ");
            }
            self.push_aliased_column(column, quote);
        }
    }

    fn with_estimate(estimate: crate::render_estimate::RenderEstimate) -> Self {
        Self {
            sql: String::with_capacity(estimate.sql_capacity),
            params: Vec::with_capacity(estimate.params_capacity),
            aliases: OutputAliases::default(),
            persistent: true,
        }
    }

    fn push_param(&mut self, value: Value) {
        self.params.push(value);
        self.sql.push('$');
        crate::ident::push_usize(&mut self.sql, self.params.len());
    }

    fn take_param(&mut self, value: &mut Value) {
        // An empty array has no element to take a type from, and bound as
        // `text[]` PostgreSQL assigns it to no other array column. The untyped
        // literal takes the type of the column or operand it meets instead.
        if let Value::Array(items) = value
            && items.iter().all(|item| matches!(item, Value::Null))
        {
            self.sql.push_str("'{");
            for (index, _) in items.iter().enumerate() {
                if index > 0 {
                    self.sql.push(',');
                }
                self.sql.push_str("NULL");
            }
            self.sql.push_str("}'");
            return;
        }
        self.push_param(std::mem::replace(value, Value::Null));
    }
}

fn render_select_body_owned(ctx: &mut RenderContext, select: &mut nautilus_core::Select) {
    render_select_body_core_mut!(ctx, select, '"', render_expr_owned, true, "");
}

fn render_expr_owned(ctx: &mut RenderContext, expr: &mut Expr) {
    render_expr_common_mut!(
        ctx,
        expr,
        '"',
        crate::ident::push_sql_string_literal,
        render_expr_owned,
        render_select_body_owned,
        {
        Expr::CompositeField {
            table,
            column,
            field,
            ..
        } => {
            crate::ident::push_composite_field_reference(&mut ctx.sql, table, column, field, '"');
        }
        Expr::Param(value) => {
            // NULL is emitted literally; PostgreSQL cannot implicitly resolve a
            // typed NULL sent as an unknown OID via the binary protocol.
            if matches!(value, Value::Null) {
                ctx.sql.push_str("NULL");
            } else {
                let cast = postgres_param_cast(value);
                ctx.take_param(value);
                if let Some(cast) = cast {
                    cast.push_sql(&mut ctx.sql);
                }
            }
        }
        Expr::Binary { left, op, right } => {
            if matches!(*op, BinaryOp::In | BinaryOp::NotIn)
                && let Expr::List(exprs) = right.as_mut()
                && is_array_list(exprs.iter().map(list_param))
            {
                let array = Value::Array(
                    std::mem::take(exprs)
                        .into_iter()
                        .filter_map(|expr| match expr {
                            Expr::Param(value) => Some(value),
                            _ => None,
                        })
                        .collect(),
                );
                let cast = postgres_param_cast(&array);
                ctx.sql.push('(');
                render_expr_owned(ctx, left.as_mut());
                ctx.sql.push_str(if matches!(*op, BinaryOp::In) {
                    " = ANY("
                } else {
                    " <> ALL("
                });
                ctx.push_param(array);
                if let Some(cast) = cast {
                    cast.push_sql(&mut ctx.sql);
                }
                ctx.sql.push_str("))");
            } else if matches!(*op, BinaryOp::In | BinaryOp::NotIn) {
                ctx.sql.push('(');
                render_expr_owned(ctx, left.as_mut());
                ctx.sql.push(' ');
                ctx.sql
                    .push_str(if matches!(*op, BinaryOp::In) { "IN" } else { "NOT IN" });
                ctx.sql.push_str(" (");
                if let Expr::List(exprs) = right.as_mut() {
                    for (i, e) in exprs.iter_mut().enumerate() {
                        if i > 0 {
                            ctx.sql.push_str(", ");
                        }
                        render_expr_owned(ctx, e);
                    }
                } else {
                    render_expr_owned(ctx, right.as_mut());
                }
                ctx.sql.push(')');
                ctx.sql.push(')');
            } else {
                ctx.sql.push('(');
                render_expr_owned(ctx, left.as_mut());
                ctx.sql.push(' ');
                ctx.sql.push_str(match *op {
                    BinaryOp::ArrayContains => "@>",
                    BinaryOp::ArrayContainedBy => "<@",
                    BinaryOp::ArrayOverlaps => "&&",
                    _ => crate::expr::binary_op_sql(op),
                });
                ctx.sql.push(' ');
                render_expr_owned(ctx, right.as_mut());
                if matches!(*op, BinaryOp::LikeEscape) {
                    ctx.sql.push_str(" ESCAPE '\\'");
                }
                ctx.sql.push(')');
            }
        }
        Expr::FunctionCall { name, args } => {
            match (name.as_str(), args.as_mut_slice()) {
                (nautilus_core::expr::JSON_EQUAL_FUNCTION, [left, right]) => {
                    ctx.sql.push_str("((");
                    render_expr_owned(ctx, left);
                    ctx.sql.push_str(")::jsonb = (");
                    render_expr_owned(ctx, right);
                    ctx.sql.push_str(")::jsonb)");
                    return;
                }
                (nautilus_core::expr::LIST_LENGTH_FUNCTION, [list]) => {
                    // `cardinality`, not `array_length(list, 1)`, which is
                    // NULL for an empty array.
                    ctx.sql.push_str("COALESCE(cardinality(");
                    render_expr_owned(ctx, list);
                    ctx.sql.push_str("), 0)");
                    return;
                }
                (nautilus_core::expr::LIST_APPEND_FUNCTION, [list, items]) => {
                    ctx.sql.push('(');
                    render_expr_owned(ctx, list);
                    ctx.sql.push_str(" || ");
                    render_expr_owned(ctx, items);
                    ctx.sql.push(')');
                    return;
                }
                _ => {}
            }
            if args.len() == 2 {
                let op = match name.as_str() {
                    nautilus_core::expr::VECTOR_L2_DISTANCE_FUNCTION => Some("<->"),
                    nautilus_core::expr::VECTOR_INNER_PRODUCT_FUNCTION => Some("<#>"),
                    nautilus_core::expr::VECTOR_COSINE_DISTANCE_FUNCTION => Some("<=>"),
                    _ => None,
                };
                if let Some(op) = op {
                    ctx.sql.push('(');
                    render_expr_owned(ctx, &mut args[0]);
                    ctx.sql.push(' ');
                    ctx.sql.push_str(op);
                    ctx.sql.push(' ');
                    render_expr_owned(ctx, &mut args[1]);
                    ctx.sql.push(')');
                    return;
                }
            }
            if let [arg] = args.as_mut_slice() {
                let uuid_aggregate = match name.as_str() {
                    nautilus_core::expr::UUID_MIN_FUNCTION => Some("MIN("),
                    nautilus_core::expr::UUID_MAX_FUNCTION => Some("MAX("),
                    _ => None,
                };
                if let Some(open) = uuid_aggregate {
                    // The canonical text of a UUID, compared byte by byte,
                    // sorts as the 16 bytes of the UUID do.
                    ctx.sql.push_str(open);
                    render_expr_owned(ctx, arg);
                    ctx.sql.push_str("::text COLLATE \"C\")::uuid");
                    return;
                }
            }
            ctx.sql.push_str(match name.as_str() {
                nautilus_core::expr::BOOLEAN_MIN_FUNCTION => "BOOL_AND",
                nautilus_core::expr::BOOLEAN_MAX_FUNCTION => "BOOL_OR",
                name => name,
            });
            ctx.sql.push('(');
            for (i, arg) in args.iter_mut().enumerate() {
                if i > 0 {
                    ctx.sql.push_str(", ");
                }
                render_expr_owned(ctx, arg);
            }
            ctx.sql.push(')');
        }
        Expr::Filter { expr, predicate } => {
            render_expr_owned(ctx, expr.as_mut());
            ctx.sql.push_str(" FILTER (WHERE ");
            render_expr_owned(ctx, predicate.as_mut());
            ctx.sql.push(')');
        }
    });
}

enum ParamCast {
    Static(&'static str),
    Enum(String),
    NamedArray(String),
    Composite(String),
}

impl ParamCast {
    fn push_sql(&self, sql: &mut String) {
        match self {
            Self::Static(name) => {
                sql.push_str("::");
                sql.push_str(name);
            }
            Self::Enum(type_name) | Self::Composite(type_name) => {
                sql.push_str("::");
                crate::ident::push_quoted_identifier(sql, type_name, '"');
            }
            Self::NamedArray(type_name) => {
                sql.push_str("::");
                crate::ident::push_quoted_identifier(sql, type_name, '"');
                sql.push_str("[]");
            }
        }
    }
}

/// The rendered `::type` suffix a bound parameter needs in an INSERT or UPDATE,
/// or `None` when the parameter binds as its own type already.
fn render_on_conflict(ctx: &mut RenderContext, on_conflict: &mut OnConflict) {
    render_on_conflict_body_mut!(
        ctx,
        on_conflict,
        '"',
        render_expr_owned,
        postgres_assignment_cast
    );
}

fn postgres_assignment_cast(value: &Value) -> Option<String> {
    let cast = postgres_param_cast(value)?;
    let mut sql = String::new();
    cast.push_sql(&mut sql);
    Some(sql)
}

fn postgres_param_cast(value: &Value) -> Option<ParamCast> {
    match value {
        Value::Uuid(_) => Some(ParamCast::Static("uuid")),
        Value::Json(_) => Some(ParamCast::Static("json")),
        Value::Vector(_) => Some(ParamCast::Static("vector")),
        Value::Geometry(_) => Some(ParamCast::Static("geometry")),
        Value::Geography(_) => Some(ParamCast::Static("geography")),
        value if is_homogeneous_geometry_array(value) => Some(ParamCast::Static("geometry[]")),
        value if is_homogeneous_geography_array(value) => Some(ParamCast::Static("geography[]")),
        Value::Array(items) => homogeneous_text_array_type(items).map(ParamCast::NamedArray),
        Value::Extension { type_name, .. } | Value::Enum { type_name, .. } => {
            Some(ParamCast::Enum(type_name.clone()))
        }
        Value::MappedEnum(value) => Some(ParamCast::Enum(value.type_name.clone())),
        Value::Composite { type_name, .. } => Some(ParamCast::Composite(type_name.clone())),
        _ => None,
    }
}

/// Enum labels, extension values and composite literals bind as `text[]`.
/// A homogeneous list needs a cast to the array of its named type.
fn homogeneous_text_array_type(items: &[Value]) -> Option<String> {
    let mut non_null = items.iter().filter(|item| !matches!(item, Value::Null));
    let first = non_null.next()?;
    if let Some((_, type_name)) = first.enum_binding() {
        return non_null
            .all(|item| {
                item.enum_binding()
                    .is_some_and(|(_, other)| other == type_name)
            })
            .then(|| type_name.to_owned());
    }
    let type_name = match first {
        Value::Extension { type_name, .. } | Value::Composite { type_name, .. } => type_name,
        _ => return None,
    };
    non_null
        .all(|item| match (first, item) {
            (
                Value::Extension { .. },
                Value::Extension {
                    type_name: other, ..
                },
            )
            | (
                Value::Composite { .. },
                Value::Composite {
                    type_name: other, ..
                },
            ) => other == type_name,
            _ => false,
        })
        .then(|| type_name.clone())
}

fn list_param(expr: &Expr) -> Option<&Value> {
    match expr {
        Expr::Param(value) => Some(value),
        _ => None,
    }
}

/// Whether a list of bound values (`None` for an item that is not one) is
/// long enough to bind as an array and every value is an element of the same
/// array type. See [`PostgresDialect::binds_list_as_array`].
fn is_array_list<'a>(mut items: impl ExactSizeIterator<Item = Option<&'a Value>>) -> bool {
    if items.len() < MIN_ARRAY_LIST_LEN {
        return false;
    }
    let Some(Some(first)) = items.next() else {
        return false;
    };
    is_array_element(first)
        && items.all(|item| item.is_some_and(|item| same_element_type(first, item)))
}

/// The values the connector binds as elements of a typed array: those with
/// an array type of their own, and the ones sent as text whose array the
/// dialect casts to (enum labels, extension scalars, PostGIS values).
fn is_array_element(value: &Value) -> bool {
    matches!(
        value,
        Value::Bool(_)
            | Value::I32(_)
            | Value::I64(_)
            | Value::F32(_)
            | Value::F64(_)
            | Value::Decimal(_)
            | Value::WideDecimal(_)
            | Value::DateTime(_)
            | Value::DateTimeTz(_)
            | Value::Date(_)
            | Value::Time(_)
            | Value::Interval(_)
            | Value::Uuid(_)
            | Value::String(_)
            | Value::Hstore(_)
            | Value::Geometry(_)
            | Value::Geography(_)
            | Value::Extension { .. }
            | Value::Enum { .. }
            | Value::MappedEnum(_)
    )
}

fn same_element_type(first: &Value, item: &Value) -> bool {
    if let Some((_, type_name)) = first.enum_binding() {
        return item
            .enum_binding()
            .is_some_and(|(_, other)| other == type_name);
    }
    match (first, item) {
        (
            Value::Extension { type_name, .. },
            Value::Extension {
                type_name: other, ..
            },
        ) => type_name == other,
        (Value::Decimal(_) | Value::WideDecimal(_), Value::Decimal(_) | Value::WideDecimal(_)) => {
            true
        }
        _ => std::mem::discriminant(first) == std::mem::discriminant(item),
    }
}

fn is_homogeneous_geometry_array(value: &Value) -> bool {
    matches!(
        value,
        Value::Array(items) if items.iter().any(|item| matches!(item, Value::Geometry(_)))
            && items.iter().all(|item| matches!(item, Value::Geometry(_) | Value::Null))
    )
}

fn is_homogeneous_geography_array(value: &Value) -> bool {
    matches!(
        value,
        Value::Array(items) if items.iter().any(|item| matches!(item, Value::Geography(_)))
            && items.iter().all(|item| matches!(item, Value::Geography(_) | Value::Null))
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upsert_renders_on_conflict_do_update_after_the_values() {
        let insert = Insert::into_table("users")
            .columns(vec![
                nautilus_core::ColumnMarker::new("users", "email"),
                nautilus_core::ColumnMarker::new("users", "name"),
            ])
            .values(vec![
                Value::String("alice@example.com".to_string()),
                Value::String("Alice".to_string()),
            ])
            .on_conflict(nautilus_core::OnConflict::do_update(
                vec![nautilus_core::ColumnMarker::new("users", "email")],
                vec![(
                    nautilus_core::ColumnMarker::new("users", "name"),
                    nautilus_core::Assignment::Value(Value::String("Alice II".to_string())),
                )],
            ))
            .returning(vec![nautilus_core::ColumnMarker::new("users", "id")])
            .build()
            .unwrap();

        let sql = PostgresDialect.render_insert(&insert).unwrap();

        assert_eq!(
            sql.text,
            "INSERT INTO \"users\" (\"email\", \"name\") VALUES ($1, $2) \
             ON CONFLICT (\"email\") DO UPDATE SET \"name\" = $3 \
             RETURNING \"users\".\"id\" AS \"users__id\""
        );
        assert_eq!(
            sql.params,
            vec![
                Value::String("alice@example.com".to_string()),
                Value::String("Alice".to_string()),
                Value::String("Alice II".to_string()),
            ]
        );
    }

    #[test]
    fn an_expression_assignment_reads_the_column_it_writes() {
        let update = nautilus_core::Update::table("posts")
            .set(
                nautilus_core::ColumnMarker::new("posts", "views"),
                Expr::Binary {
                    left: Box::new(Expr::column("views")),
                    op: BinaryOp::Add,
                    right: Box::new(Expr::param(Value::I32(5))),
                },
            )
            .set(
                nautilus_core::ColumnMarker::new("posts", "title"),
                Value::String("kept".to_string()),
            )
            .build()
            .unwrap();

        let sql = PostgresDialect.render_update(&update).unwrap();

        assert_eq!(
            sql.text,
            "UPDATE \"posts\" SET \"views\" = (\"views\" + $1), \"title\" = $2"
        );
        assert_eq!(
            sql.params,
            vec![Value::I32(5), Value::String("kept".to_string())]
        );
    }

    #[test]
    fn upsert_without_assignments_renders_do_nothing() {
        let insert = Insert::into_table("users")
            .columns(vec![nautilus_core::ColumnMarker::new("users", "email")])
            .values(vec![Value::String("alice@example.com".to_string())])
            .on_conflict(nautilus_core::OnConflict::do_nothing(vec![
                nautilus_core::ColumnMarker::new("users", "email"),
            ]))
            .build()
            .unwrap();

        let sql = PostgresDialect.render_insert(&insert).unwrap();

        assert_eq!(
            sql.text,
            "INSERT INTO \"users\" (\"email\") VALUES ($1) ON CONFLICT (\"email\") DO NOTHING"
        );
    }

    #[test]
    fn test_array_contains_operator() {
        let dialect = PostgresDialect;
        let expr = Expr::Binary {
            left: Box::new(Expr::qualified_column("posts", "tags")),
            op: BinaryOp::ArrayContains,
            right: Box::new(Expr::param(Value::Array(vec![Value::String(
                "rust".to_string(),
            )]))),
        };
        let select = Select::from_table("posts").filter(expr).build().unwrap();
        let sql = dialect.render_select(&select).unwrap();

        assert_eq!(
            sql.text,
            "SELECT * FROM \"posts\" WHERE (\"posts\".\"tags\" @> $1)"
        );
        assert_eq!(sql.params.len(), 1);
        match &sql.params[0] {
            Value::Array(arr) => {
                assert_eq!(arr.len(), 1);
                assert_eq!(arr[0], Value::String("rust".to_string()));
            }
            _ => panic!("Expected Array value"),
        }
    }

    #[test]
    fn test_array_contained_by_operator() {
        let dialect = PostgresDialect;
        let expr = Expr::Binary {
            left: Box::new(Expr::qualified_column("posts", "tags")),
            op: BinaryOp::ArrayContainedBy,
            right: Box::new(Expr::param(Value::Array(vec![
                Value::String("rust".to_string()),
                Value::String("go".to_string()),
            ]))),
        };
        let select = Select::from_table("posts").filter(expr).build().unwrap();
        let sql = dialect.render_select(&select).unwrap();

        assert_eq!(
            sql.text,
            "SELECT * FROM \"posts\" WHERE (\"posts\".\"tags\" <@ $1)"
        );
        assert_eq!(sql.params.len(), 1);
        match &sql.params[0] {
            Value::Array(arr) => {
                assert_eq!(arr.len(), 2);
                assert_eq!(arr[0], Value::String("rust".to_string()));
                assert_eq!(arr[1], Value::String("go".to_string()));
            }
            _ => panic!("Expected Array value"),
        }
    }

    #[test]
    fn test_array_overlaps_operator() {
        let dialect = PostgresDialect;
        let expr = Expr::Binary {
            left: Box::new(Expr::qualified_column("posts", "tags")),
            op: BinaryOp::ArrayOverlaps,
            right: Box::new(Expr::param(Value::Array(vec![
                Value::String("rust".to_string()),
                Value::String("python".to_string()),
            ]))),
        };
        let select = Select::from_table("posts").filter(expr).build().unwrap();
        let sql = dialect.render_select(&select).unwrap();

        assert_eq!(
            sql.text,
            "SELECT * FROM \"posts\" WHERE (\"posts\".\"tags\" && $1)"
        );
        assert_eq!(sql.params.len(), 1);
        match &sql.params[0] {
            Value::Array(arr) => {
                assert_eq!(arr.len(), 2);
                assert_eq!(arr[0], Value::String("rust".to_string()));
                assert_eq!(arr[1], Value::String("python".to_string()));
            }
            _ => panic!("Expected Array value"),
        }
    }

    #[test]
    fn test_array_operators_with_integers() {
        let dialect = PostgresDialect;
        let expr = Expr::Binary {
            left: Box::new(Expr::qualified_column("posts", "scores")),
            op: BinaryOp::ArrayContains,
            right: Box::new(Expr::param(Value::Array(vec![
                Value::I32(100),
                Value::I32(200),
            ]))),
        };
        let select = Select::from_table("posts").filter(expr).build().unwrap();
        let sql = dialect.render_select(&select).unwrap();

        assert_eq!(
            sql.text,
            "SELECT * FROM \"posts\" WHERE (\"posts\".\"scores\" @> $1)"
        );
        assert_eq!(sql.params.len(), 1);
        match &sql.params[0] {
            Value::Array(arr) => {
                assert_eq!(arr.len(), 2);
                assert_eq!(arr[0], Value::I32(100));
                assert_eq!(arr[1], Value::I32(200));
            }
            _ => panic!("Expected Array value"),
        }
    }

    fn ids(range: std::ops::Range<i64>) -> Vec<Value> {
        range.map(Value::I64).collect()
    }

    fn render_filter(filter: Expr) -> Sql {
        let select = Select::from_table("posts").filter(filter).build().unwrap();
        PostgresDialect.render_select(&select).unwrap()
    }

    fn in_list(values: Vec<Value>) -> Expr {
        Expr::qualified_column("posts", "author_id")
            .in_list(values.into_iter().map(Expr::param).collect())
    }

    #[test]
    fn a_list_of_ten_values_binds_as_one_array() {
        let sql = render_filter(in_list(ids(1..11)));
        assert_eq!(
            sql.text,
            "SELECT * FROM \"posts\" WHERE (\"posts\".\"author_id\" = ANY($1))"
        );
        assert_eq!(sql.params, vec![Value::Array(ids(1..11))]);

        let sql = render_filter(
            Expr::qualified_column("posts", "author_id")
                .not_in_list(ids(1..11).into_iter().map(Expr::param).collect()),
        );
        assert_eq!(
            sql.text,
            "SELECT * FROM \"posts\" WHERE (\"posts\".\"author_id\" <> ALL($1))"
        );
        assert_eq!(sql.params, vec![Value::Array(ids(1..11))]);
    }

    #[test]
    fn a_list_of_nine_values_stays_an_in_list() {
        let sql = render_filter(in_list(ids(1..10)));
        assert_eq!(
            sql.text,
            "SELECT * FROM \"posts\" WHERE (\"posts\".\"author_id\" IN ($1, $2, $3, $4, $5, $6, $7, $8, $9))"
        );
        assert_eq!(sql.params, ids(1..10));
        assert!(!PostgresDialect.binds_list_as_array(&ids(1..10)));
    }

    #[test]
    fn lists_of_every_length_from_ten_share_one_statement() {
        let texts: Vec<String> = [10, 11, 250, 70_000]
            .into_iter()
            .map(|len| render_filter(in_list(ids(0..len))).text)
            .collect();
        assert!(texts.iter().all(|text| *text == texts[0]), "{texts:?}");

        let sql = render_filter(in_list(ids(0..70_000)));
        assert_eq!(
            sql.params.len(),
            1,
            "past the 65,535 parameters of one statement"
        );
    }

    #[test]
    fn an_array_list_is_numbered_among_the_other_parameters() {
        let filter = Expr::qualified_column("posts", "status")
            .eq(Expr::param(Value::I32(1)))
            .and(in_list(ids(1..13)))
            .and(Expr::qualified_column("posts", "views").gt(Expr::param(Value::I32(5))));
        let sql = render_filter(filter);
        assert_eq!(
            sql.text,
            "SELECT * FROM \"posts\" WHERE (((\"posts\".\"status\" = $1) AND (\"posts\".\"author_id\" = ANY($2))) AND (\"posts\".\"views\" > $3))"
        );
        assert_eq!(
            sql.params,
            vec![Value::I32(1), Value::Array(ids(1..13)), Value::I32(5)]
        );
    }

    #[test]
    fn an_array_list_takes_the_cast_of_its_element_type() {
        let label = |value: &str| Value::Enum {
            value: value.to_string(),
            type_name: "orderstatus".to_string(),
        };
        let labels: Vec<Value> = (0..10).map(|i| label(&format!("S{i}"))).collect();
        assert_eq!(
            render_filter(in_list(labels)).text,
            "SELECT * FROM \"posts\" WHERE (\"posts\".\"author_id\" = ANY($1::\"orderstatus\"[]))",
            "the labels bind as text[], which PostgreSQL compares with no enum"
        );

        let slugs: Vec<Value> = (0..10)
            .map(|i| Value::Extension {
                value: format!("slug-{i}"),
                type_name: "citext".to_string(),
            })
            .collect();
        assert_eq!(
            render_filter(in_list(slugs)).text,
            "SELECT * FROM \"posts\" WHERE (\"posts\".\"author_id\" = ANY($1::\"citext\"[]))",
            "without the cast citext = text compares case sensitively"
        );

        let uuids: Vec<Value> = (0..10)
            .map(|i| Value::Uuid(uuid::Uuid::from_u128(i)))
            .collect();
        let sql = render_filter(in_list(uuids.clone()));
        assert_eq!(
            sql.text,
            "SELECT * FROM \"posts\" WHERE (\"posts\".\"author_id\" = ANY($1))"
        );
        assert_eq!(sql.params, vec![Value::Array(uuids)]);
    }

    #[test]
    fn a_list_with_no_common_array_type_stays_an_in_list() {
        let with_null = ids(1..12)
            .into_iter()
            .chain([Value::Null])
            .collect::<Vec<_>>();
        let mixed = ids(1..11)
            .into_iter()
            .chain([Value::I32(11)])
            .collect::<Vec<_>>();
        let two_enums = (0..10)
            .map(|i| Value::Enum {
                value: "A".to_string(),
                type_name: if i == 9 { "b" } else { "a" }.to_string(),
            })
            .collect::<Vec<_>>();
        let enum_and_text = (0..10)
            .map(|i| match i {
                0 => Value::String("A".to_string()),
                _ => Value::Enum {
                    value: "A".to_string(),
                    type_name: "a".to_string(),
                },
            })
            .collect::<Vec<_>>();
        let json = (0..10)
            .map(|i| Value::Json(serde_json::json!(i)))
            .collect::<Vec<_>>();
        let bytes = (0..10u8).map(|i| Value::Bytes(vec![i])).collect::<Vec<_>>();
        let vectors = (0..10)
            .map(|i| Value::Vector(vec![i as f32]))
            .collect::<Vec<_>>();
        for values in [
            with_null,
            mixed,
            two_enums,
            enum_and_text,
            json,
            bytes,
            vectors,
        ] {
            assert!(!PostgresDialect.binds_list_as_array(&values), "{values:?}");
            let sql = render_filter(in_list(values.clone()));
            assert!(sql.text.contains(" IN ($1"), "{}", sql.text);
            assert!(!sql.text.contains("ANY"), "{}", sql.text);
            assert_eq!(
                sql.params.len(),
                values.iter().filter(|v| **v != Value::Null).count()
            );
        }

        let mut exprs: Vec<Expr> = ids(1..12).into_iter().map(Expr::param).collect();
        exprs.push(Expr::qualified_column("posts", "id"));
        let sql = render_filter(Expr::qualified_column("posts", "author_id").in_list(exprs));
        assert!(sql.text.ends_with(", \"posts\".\"id\"))"), "{}", sql.text);
        assert_eq!(sql.params, ids(1..12));
    }

    #[test]
    fn every_scalar_with_an_array_type_binds_as_one() {
        let at = time::macros::datetime!(2026-01-02 03:04:05);
        let samples = [
            Value::Bool(true),
            Value::I32(1),
            Value::I64(1),
            Value::F32(0.5),
            Value::F64(0.5),
            Value::Decimal(rust_decimal::Decimal::new(150, 2)),
            Value::DateTime(at),
            Value::DateTimeTz(at.assume_utc()),
            Value::Date(at.date()),
            Value::Time(at.time()),
            Value::Interval(nautilus_core::Interval::new(1, 2, 3)),
            Value::Uuid(uuid::Uuid::from_u128(1)),
            Value::String("a".to_string()),
            Value::Hstore(std::collections::BTreeMap::new()),
            Value::Geometry("POINT(1 2)".to_string()),
            Value::Geography("POINT(1 2)".to_string()),
        ];
        for sample in samples {
            let values = vec![sample; 10];
            assert!(PostgresDialect.binds_list_as_array(&values), "{values:?}");
            assert!(
                render_filter(in_list(values)).text.contains("= ANY($1"),
                "rendering and binds_list_as_array agree"
            );
        }
    }

    #[test]
    fn decimals_past_rust_decimal_share_the_array_of_the_others() {
        let mut values = vec![Value::Decimal(rust_decimal::Decimal::new(150, 2)); 9];
        values.push(Value::WideDecimal(
            "123456789012345678901234567890".to_string(),
        ));
        assert!(PostgresDialect.binds_list_as_array(&values));
        values.reverse();
        assert!(PostgresDialect.binds_list_as_array(&values));
    }

    #[test]
    fn vector_params_are_cast_to_pgvector_type() {
        let dialect = PostgresDialect;
        let select = Select::from_table("embeddings")
            .filter(
                Expr::qualified_column("embeddings", "vector")
                    .eq(Expr::param(Value::Vector(vec![1.0, 2.0, 3.0]))),
            )
            .build()
            .unwrap();
        let sql = dialect.render_select(&select).unwrap();

        assert_eq!(
            sql.text,
            "SELECT * FROM \"embeddings\" WHERE (\"embeddings\".\"vector\" = $1::vector)"
        );
        assert_eq!(sql.params, vec![Value::Vector(vec![1.0, 2.0, 3.0])]);
    }

    #[test]
    fn postgis_params_are_cast_to_spatial_types() {
        let dialect = PostgresDialect;
        let select = Select::from_table("places")
            .filter(
                Expr::qualified_column("places", "geom")
                    .eq(Expr::param(Value::Geometry("POINT(1 2)".to_string()))),
            )
            .build()
            .unwrap();
        let sql = dialect.render_select(&select).unwrap();

        assert_eq!(
            sql.text,
            "SELECT * FROM \"places\" WHERE (\"places\".\"geom\" = $1::geometry)"
        );
        assert_eq!(sql.params, vec![Value::Geometry("POINT(1 2)".to_string())]);

        let select = Select::from_table("places")
            .filter(
                Expr::qualified_column("places", "geog")
                    .eq(Expr::param(Value::Geography("POINT(1 2)".to_string()))),
            )
            .build()
            .unwrap();
        let sql = dialect.render_select(&select).unwrap();

        assert_eq!(
            sql.text,
            "SELECT * FROM \"places\" WHERE (\"places\".\"geog\" = $1::geography)"
        );
        assert_eq!(sql.params, vec![Value::Geography("POINT(1 2)".to_string())]);
    }

    #[test]
    fn composite_params_are_cast_to_their_type_name() {
        let dialect = PostgresDialect;
        let composite = Value::Composite {
            type_name: "ChampionStatsT".to_string(),
            fields: vec![Value::I32(0), Value::I32(0)],
        };
        let select = Select::from_table("champions")
            .filter(Expr::qualified_column("champions", "stats").eq(Expr::param(composite.clone())))
            .build()
            .unwrap();
        let sql = dialect.render_select(&select).unwrap();

        assert_eq!(
            sql.text,
            "SELECT * FROM \"champions\" WHERE (\"champions\".\"stats\" = $1::\"ChampionStatsT\")"
        );
        assert_eq!(sql.params, vec![composite]);
    }

    #[test]
    fn composite_insert_and_update_params_are_cast_to_their_type_name() {
        let dialect = PostgresDialect;
        let composite = Value::Composite {
            type_name: "ChampionStatsT".to_string(),
            fields: vec![Value::I32(0), Value::I32(0)],
        };

        let insert = Insert::into_table("champions")
            .column(nautilus_core::ColumnMarker::new("champions", "stats"))
            .values(vec![composite.clone()])
            .build()
            .unwrap();
        let sql = dialect.render_insert(&insert).unwrap();

        assert_eq!(
            sql.text,
            "INSERT INTO \"champions\" (\"stats\") VALUES ($1::\"ChampionStatsT\")"
        );
        assert_eq!(sql.params, vec![composite.clone()]);

        let update = Update::table("champions")
            .set(
                nautilus_core::ColumnMarker::new("champions", "stats"),
                composite.clone(),
            )
            .build()
            .unwrap();
        let sql = dialect.render_update(&update).unwrap();

        assert_eq!(
            sql.text,
            "UPDATE \"champions\" SET \"stats\" = $1::\"ChampionStatsT\""
        );
        assert_eq!(sql.params, vec![composite]);
    }

    #[test]
    fn text_bound_insert_and_update_params_are_cast_to_their_column_type() {
        let dialect = PostgresDialect;
        let vector = Value::Vector(vec![1.0, 0.0, 0.0]);

        let insert = Insert::into_table("docs")
            .column(nautilus_core::ColumnMarker::new("docs", "embedding"))
            .values(vec![vector.clone()])
            .build()
            .unwrap();

        assert_eq!(
            dialect.render_insert(&insert).unwrap().text,
            "INSERT INTO \"docs\" (\"embedding\") VALUES ($1::vector)",
            "pgvector, PostGIS and JSON parameters all bind as text, so PostgreSQL \
             rejects them against their real column type without an explicit cast"
        );

        let update = Update::table("docs")
            .set(
                nautilus_core::ColumnMarker::new("docs", "embedding"),
                vector,
            )
            .build()
            .unwrap();

        assert_eq!(
            dialect.render_update(&update).unwrap().text,
            "UPDATE \"docs\" SET \"embedding\" = $1::vector"
        );
    }

    #[test]
    fn empty_array_params_render_as_an_untyped_literal() {
        let dialect = PostgresDialect;
        let tags = Value::Array(vec![Value::String("gift".to_string())]);

        let insert = Insert::into_table("orders")
            .columns(vec![
                nautilus_core::ColumnMarker::new("orders", "unit_prices"),
                nautilus_core::ColumnMarker::new("orders", "tags"),
            ])
            .values(vec![Value::Array(vec![]), tags.clone()])
            .build()
            .unwrap();
        let sql = dialect.render_insert(&insert).unwrap();
        assert_eq!(
            sql.text, "INSERT INTO \"orders\" (\"unit_prices\", \"tags\") VALUES ('{}', $1)",
            "a bound empty array is text[], which a numeric[] column does not accept"
        );
        assert_eq!(sql.params, vec![tags]);

        let update = Update::table("orders")
            .set(
                nautilus_core::ColumnMarker::new("orders", "unit_prices"),
                Value::Array(vec![]),
            )
            .build()
            .unwrap();
        let sql = dialect.render_update(&update).unwrap();
        assert_eq!(sql.text, "UPDATE \"orders\" SET \"unit_prices\" = '{}'");
        assert!(sql.params.is_empty());

        let select = Select::from_table("orders")
            .filter(Expr::Binary {
                left: Box::new(Expr::qualified_column("orders", "unit_prices")),
                op: BinaryOp::ArrayContains,
                right: Box::new(Expr::param(Value::Array(vec![]))),
            })
            .build()
            .unwrap();
        assert_eq!(
            dialect.render_select(&select).unwrap().text,
            "SELECT * FROM \"orders\" WHERE (\"orders\".\"unit_prices\" @> '{}')"
        );
    }

    #[test]
    fn list_filters_and_append_render_with_array_operators() {
        let dialect = PostgresDialect;
        let ranks = || Expr::qualified_column("players", "ranks");
        // A `SmallInt` list's elements arrive as `int2` extension values, so the
        // bound `text[]` is cast to the column's array type.
        let int2 = |value: &str| Value::Extension {
            value: value.to_string(),
            type_name: "int2".to_string(),
        };

        let select = Select::from_table("players")
            .filter(
                Expr::list_has_every(ranks(), vec![int2("1"), int2("2")])
                    .and(!Expr::list_has_some(ranks(), vec![int2("9")]))
                    .and(Expr::list_length(ranks()).eq(Expr::param(0))),
            )
            .build()
            .unwrap();
        let sql = dialect.render_select(&select).unwrap();
        assert_eq!(
            sql.text,
            "SELECT * FROM \"players\" WHERE ((((\"players\".\"ranks\" @> $1::\"int2\"[]) \
             AND (\"players\".\"ranks\" IS NOT NULL)) AND NOT (((\"players\".\"ranks\" && $2::\"int2\"[]) \
             AND (\"players\".\"ranks\" IS NOT NULL)))) AND (COALESCE(cardinality(\"players\".\"ranks\"), 0) = $3))"
        );
        assert_eq!(sql.params.len(), 3);

        let update = Update::table("players")
            .set(
                nautilus_core::ColumnMarker::new("players", "tags"),
                Expr::list_append(Expr::column("tags"), vec![Value::String("a".to_string())]),
            )
            .set(
                nautilus_core::ColumnMarker::new("players", "badges"),
                Expr::list_append(Expr::column("badges"), Vec::new()),
            )
            .build()
            .unwrap();
        let sql = dialect.render_update(&update).unwrap();
        assert_eq!(
            sql.text,
            "UPDATE \"players\" SET \"tags\" = (\"tags\" || $1), \"badges\" = \"badges\""
        );
        assert_eq!(
            sql.params,
            vec![Value::Array(vec![Value::String("a".to_string())])]
        );
    }

    #[test]
    fn enum_array_params_are_cast_to_the_array_of_their_enum() {
        let dialect = PostgresDialect;
        let label = |value: &str| Value::Enum {
            value: value.to_string(),
            type_name: "orderstatus".to_string(),
        };
        let history = Value::Array(vec![label("PENDING"), label("SHIPPED")]);

        let insert = Insert::into_table("orders")
            .columns(vec![nautilus_core::ColumnMarker::new("orders", "history")])
            .values(vec![history.clone()])
            .build()
            .unwrap();
        assert_eq!(
            dialect.render_insert(&insert).unwrap().text,
            "INSERT INTO \"orders\" (\"history\") VALUES ($1::\"orderstatus\"[])",
            "the labels bind as text[], which PostgreSQL assigns to no enum array column"
        );

        let update = Update::table("orders")
            .set(
                nautilus_core::ColumnMarker::new("orders", "history"),
                history.clone(),
            )
            .build()
            .unwrap();
        assert_eq!(
            dialect.render_update(&update).unwrap().text,
            "UPDATE \"orders\" SET \"history\" = $1::\"orderstatus\"[]"
        );

        let select = Select::from_table("orders")
            .filter(Expr::Binary {
                left: Box::new(Expr::qualified_column("orders", "history")),
                op: BinaryOp::ArrayContains,
                right: Box::new(Expr::param(history)),
            })
            .build()
            .unwrap();
        assert_eq!(
            dialect.render_select(&select).unwrap().text,
            "SELECT * FROM \"orders\" WHERE (\"orders\".\"history\" @> $1::\"orderstatus\"[])"
        );

        let mixed = Value::Array(vec![label("PENDING"), Value::String("SHIPPED".to_string())]);
        assert!(postgres_param_cast(&mixed).is_none());
    }

    #[test]
    fn extension_array_params_are_cast_to_the_array_of_their_type() {
        let dialect = PostgresDialect;
        for type_name in ["ltree", "citext", "custom\"type"] {
            let extension = |value: &str| Value::Extension {
                value: value.to_string(),
                type_name: type_name.to_string(),
            };
            let values = Value::Array(vec![extension("top.c"), extension("")]);
            let quoted_type = type_name.replace('"', "\"\"");
            let cast = format!("::\"{quoted_type}\"[]");
            let insert = Insert::into_table("orders")
                .columns(vec![nautilus_core::ColumnMarker::new("orders", "paths")])
                .values(vec![values.clone()])
                .build()
                .unwrap();
            let sql = dialect.render_insert(&insert).unwrap();
            assert_eq!(
                sql.text,
                format!("INSERT INTO \"orders\" (\"paths\") VALUES ($1{cast})")
            );
            assert_eq!(sql.params, vec![values.clone()]);

            let update = Update::table("orders")
                .set(
                    nautilus_core::ColumnMarker::new("orders", "paths"),
                    values.clone(),
                )
                .build()
                .unwrap();
            let sql = dialect.render_update(&update).unwrap();
            assert_eq!(
                sql.text,
                format!("UPDATE \"orders\" SET \"paths\" = $1{cast}")
            );
            assert_eq!(sql.params, vec![values.clone()]);

            let select = Select::from_table("orders")
                .filter(Expr::Binary {
                    left: Box::new(Expr::qualified_column("orders", "paths")),
                    op: BinaryOp::ArrayContains,
                    right: Box::new(Expr::param(values.clone())),
                })
                .build()
                .unwrap();
            let sql = dialect.render_select(&select).unwrap();
            assert_eq!(
                sql.text,
                format!("SELECT * FROM \"orders\" WHERE (\"orders\".\"paths\" @> $1{cast})")
            );
            assert_eq!(sql.params, vec![values]);

            for other in [
                Value::Extension {
                    value: "top.d".into(),
                    type_name: "other".into(),
                },
                Value::Enum {
                    value: "top.d".into(),
                    type_name: type_name.into(),
                },
                Value::String("top.d".into()),
            ] {
                assert!(
                    postgres_param_cast(&Value::Array(vec![extension("top.c"), other])).is_none()
                );
            }
            assert!(
                postgres_param_cast(&Value::Array(vec![Value::Null, extension("top.c")])).is_some()
            );
        }
        assert!(postgres_param_cast(&Value::Array(vec![])).is_none());
    }

    #[test]
    fn extension_scalar_params_are_cast_to_their_type() {
        let dialect = PostgresDialect;
        let citext = Value::Extension {
            value: "slug-near".to_string(),
            type_name: "citext".to_string(),
        };

        let select = Select::from_table("docs")
            .filter(Expr::qualified_column("docs", "slug").eq(Expr::param(citext.clone())))
            .build()
            .unwrap();

        assert_eq!(
            dialect.render_select(&select).unwrap().text,
            "SELECT * FROM \"docs\" WHERE (\"docs\".\"slug\" = $1::\"citext\")",
            "without the cast PostgreSQL resolves citext = text and compares case sensitively"
        );
    }

    #[test]
    fn composite_field_ordering_uses_native_attribute_syntax() {
        let dialect = PostgresDialect;
        let select = Select::from_table("shipments")
            .order_by_expr(
                Expr::composite_field(
                    "shipments",
                    "delivery_snapshot",
                    "eta_minutes",
                    "etaMinutes",
                    nautilus_core::JsonPathCast::Signed,
                ),
                nautilus_core::OrderDir::Asc,
            )
            .build()
            .unwrap();
        let sql = dialect.render_select(&select).unwrap();

        assert_eq!(
            sql.text,
            "SELECT * FROM \"shipments\" ORDER BY (\"shipments\".\"delivery_snapshot\").\"eta_minutes\" ASC"
        );
    }

    #[test]
    fn vector_distance_ordering_uses_pgvector_operator() {
        let dialect = PostgresDialect;
        let select = Select::from_table("embeddings")
            .order_by_expr(
                Expr::vector_distance(
                    nautilus_core::VectorMetric::Cosine,
                    Expr::qualified_column("embeddings", "vector"),
                    Expr::param(Value::Vector(vec![1.0, 2.0, 3.0])),
                ),
                nautilus_core::OrderDir::Asc,
            )
            .take(5)
            .build()
            .unwrap();
        let sql = dialect.render_select(&select).unwrap();

        assert_eq!(
            sql.text,
            "SELECT * FROM \"embeddings\" ORDER BY (\"embeddings\".\"vector\" <=> $1::vector) ASC LIMIT 5"
        );
        assert_eq!(sql.params, vec![Value::Vector(vec![1.0, 2.0, 3.0])]);
    }
}
