//! SQLite SQL dialect renderer.

use crate::dialect::{Dialect, Sql};
use crate::macros::expressions::render_expr_common_mut;
use crate::macros::select::render_select_body_core_mut;
use crate::macros::write::{
    render_delete_body_mut, render_insert_body_mut, render_on_conflict_body_mut,
    render_update_body_mut,
};
use nautilus_core::{
    BinaryOp, Delete, Expr, Insert, InsertValue, OnConflict, Result, Select, Update, Value,
};

/// SQLite SQL dialect renderer.
#[derive(Debug, Clone, Copy)]
pub struct SqliteDialect;

impl SqliteDialect {
    /// Render a default-values INSERT with the ABORT conflict policy so the
    /// caller can distinguish duplicate keys from other constraint errors.
    pub fn render_defaults_only_with_abort(&self, insert: Insert) -> Result<Sql> {
        self.render_insert_with_prefix(insert, "INSERT OR ABORT INTO ")
    }

    fn render_insert_with_prefix(&self, mut insert: Insert, prefix: &str) -> Result<Sql> {
        if insert
            .values
            .iter()
            .flatten()
            .any(|cell| matches!(cell, InsertValue::Default))
        {
            return Err(nautilus_core::Error::InvalidQuery(
                "SQLite takes no DEFAULT inside VALUES: insert the rows that leave a column to its default without that column".to_string(),
            ));
        }
        crate::clauses::check_defaults_only_insert(&insert, "SQLite", false)?;
        let mut ctx =
            RenderContext::with_estimate(crate::render_estimate::estimate_insert_render(&insert));
        render_insert_body_mut!(
            &mut ctx,
            &mut insert,
            '"',
            true,
            crate::expr::no_param_cast,
            render_on_conflict,
            |_| prefix,
            crate::clauses::DefaultsOnlyRows::DefaultValues
        );
        Ok(ctx.finish())
    }
}

/// Renders query ASTs into SQLite-compatible SQL with `?` placeholders
/// and double-quoted identifiers.
impl Dialect for SqliteDialect {
    fn render_select_owned(&self, mut select: Select) -> Result<Sql> {
        crate::clauses::check_no_function_source(&select, "SQLite")?;
        let mut ctx =
            RenderContext::with_estimate(crate::render_estimate::estimate_select_render(&select));
        render_select_body_core_mut!(&mut ctx, &mut select, '"', render_expr_owned, false, "-1");
        Ok(ctx.finish())
    }

    fn supports_default_in_values(&self) -> bool {
        false
    }

    fn render_insert_owned(&self, insert: Insert) -> Result<Sql> {
        self.render_insert_with_prefix(insert, "INSERT INTO ")
    }

    fn render_update_owned(&self, mut update: Update) -> Result<Sql> {
        let mut ctx =
            RenderContext::with_estimate(crate::render_estimate::estimate_update_render(&update));
        render_update_body_mut!(
            &mut ctx,
            &mut update,
            '"',
            render_expr_owned,
            true,
            crate::expr::no_param_cast
        );
        Ok(ctx.finish())
    }

    fn render_delete_owned(&self, mut delete: Delete) -> Result<Sql> {
        let mut ctx =
            RenderContext::with_estimate(crate::render_estimate::estimate_delete_render(&delete));
        render_delete_body_mut!(&mut ctx, &mut delete, '"', render_expr_owned, true);
        Ok(ctx.finish())
    }
}

struct RenderContext {
    sql: String,
    params: Vec<Value>,
}

impl RenderContext {
    fn push_result_alias(&mut self, alias: &str, quote: char) {
        crate::ident::push_quoted_identifier(&mut self.sql, alias, quote);
    }

    fn push_column_order(&mut self, order: &nautilus_core::OrderBy, quote: char) {
        crate::clauses::push_column_order(&mut self.sql, order, quote);
    }

    fn push_distinct(
        &mut self,
        distinct: &[nautilus_core::ColumnRef],
        distinct_on: bool,
        quote: char,
    ) {
        crate::clauses::push_distinct(&mut self.sql, distinct, distinct_on, quote);
    }
    fn push_aliased_column(&mut self, column: &nautilus_core::ColumnMarker, quote: char) {
        crate::clauses::push_aliased_column(&mut self.sql, column, quote);
    }
    fn push_window_projection(&mut self, select: &Select, quote: char) {
        crate::clauses::push_window_projection(&mut self.sql, select, quote);
    }
    fn push_returning(&mut self, columns: &[nautilus_core::ColumnMarker], quote: char) {
        crate::clauses::push_returning(&mut self.sql, columns, quote);
    }

    fn with_estimate(estimate: crate::render_estimate::RenderEstimate) -> Self {
        Self {
            sql: String::with_capacity(estimate.sql_capacity),
            params: Vec::with_capacity(estimate.params_capacity),
        }
    }

    fn push_param(&mut self, value: Value) {
        self.params.push(value);
        self.sql.push('?');
    }

    fn take_param(&mut self, value: &mut Value) {
        self.push_param(std::mem::replace(value, Value::Null));
    }

    /// Bind a SELECT's offset. SQLite plans a statement when it prepares it,
    /// and the offset plays no part in the plan, so the statement stays
    /// reusable.
    fn push_offset(&mut self, skip: u32) {
        self.push_param(Value::I64(i64::from(skip)));
    }

    fn finish(self) -> Sql {
        Sql::new(self.sql, self.params)
    }
}

fn render_on_conflict(ctx: &mut RenderContext, on_conflict: &mut OnConflict) {
    render_on_conflict_body_mut!(
        ctx,
        on_conflict,
        '"',
        render_expr_owned,
        crate::expr::no_param_cast
    );
}

fn render_select_body_owned(ctx: &mut RenderContext, select: &mut nautilus_core::Select) {
    render_select_body_core_mut!(ctx, select, '"', render_expr_owned, false, "-1");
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
            json_key,
            ..
        } => {
            ctx.sql.push_str("json_extract(");
            crate::ident::push_qualified_identifier(&mut ctx.sql, table, column, '"');
            ctx.sql.push_str(", ");
            crate::ident::push_json_object_path_literal(
                &mut ctx.sql,
                json_key,
                crate::ident::push_sql_string_literal,
            );
            ctx.sql.push(')');
        }
        Expr::Param(value) => {
            if matches!(value, Value::Null) {
                ctx.sql.push_str("NULL");
            } else {
                ctx.take_param(value);
            }
        }
        Expr::Binary { left, op, right } => {
            if matches!(*op, BinaryOp::In | BinaryOp::NotIn) {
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
            } else if matches!(
                *op,
                BinaryOp::ArrayContains | BinaryOp::ArrayContainedBy | BinaryOp::ArrayOverlaps
            ) {
                match *op {
                    BinaryOp::ArrayContains => {
                        ctx.sql.push_str("NOT EXISTS (SELECT 1 FROM json_each(");
                        render_expr_owned(ctx, right.as_mut());
                        ctx.sql.push_str(") AS _rhs WHERE NOT EXISTS (SELECT 1 FROM json_each(");
                        render_expr_owned(ctx, left.as_mut());
                        ctx.sql.push_str(") AS _col WHERE _col.value IS _rhs.value))");
                    }
                    BinaryOp::ArrayContainedBy => {
                        ctx.sql.push_str("NOT EXISTS (SELECT 1 FROM json_each(");
                        render_expr_owned(ctx, left.as_mut());
                        ctx.sql.push_str(") AS _col WHERE NOT EXISTS (SELECT 1 FROM json_each(");
                        render_expr_owned(ctx, right.as_mut());
                        ctx.sql.push_str(") AS _rhs WHERE _col.value IS _rhs.value))");
                    }
                    BinaryOp::ArrayOverlaps => {
                        ctx.sql.push_str("EXISTS (SELECT 1 FROM json_each(");
                        render_expr_owned(ctx, left.as_mut());
                        ctx.sql.push_str(") AS _col WHERE EXISTS (SELECT 1 FROM json_each(");
                        render_expr_owned(ctx, right.as_mut());
                        ctx.sql.push_str(") AS _rhs WHERE _col.value IS _rhs.value))");
                    }
                    _ => unreachable!(),
                }
            } else {
                ctx.sql.push('(');
                render_expr_owned(ctx, left.as_mut());
                ctx.sql.push(' ');
                ctx.sql.push_str(crate::expr::binary_op_sql(op));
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
                    // JSON tree paths keep array order while EXCEPT ignores
                    // the order in which an object lists its keys.
                    const NODE: &str = "fullkey, CASE WHEN type IN ('integer', 'real') THEN 'number' ELSE type END, atom";
                    ctx.sql.push_str("(SELECT CASE WHEN lhs IS NULL OR rhs IS NULL THEN NULL ELSE ");
                    ctx.sql.push_str(&format!(
                        "NOT EXISTS (SELECT {NODE} FROM json_tree(lhs) EXCEPT SELECT {NODE} FROM json_tree(rhs))"
                    ));
                    ctx.sql.push_str(&format!(
                        " AND NOT EXISTS (SELECT {NODE} FROM json_tree(rhs) EXCEPT SELECT {NODE} FROM json_tree(lhs)) END FROM (SELECT "
                    ));
                    render_expr_owned(ctx, left);
                    ctx.sql.push_str(" AS lhs, ");
                    render_expr_owned(ctx, right);
                    ctx.sql.push_str(" AS rhs))");
                    return;
                }
                (nautilus_core::expr::LIST_LENGTH_FUNCTION, [list]) => {
                    ctx.sql.push_str("COALESCE(json_array_length(");
                    render_expr_owned(ctx, list);
                    ctx.sql.push_str("), 0)");
                    return;
                }
                (nautilus_core::expr::LIST_APPEND_FUNCTION, [list, items]) => {
                    render_list_append_owned(ctx, list, items);
                    return;
                }
                _ => {}
            }
            let sqlite_name = match name.as_str() {
                "json_agg" => "json_group_array",
                "json_build_object" => "json_object",
                _ => crate::expr::untyped_aggregate_name(name),
            };
            ctx.sql.push_str(sqlite_name);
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

/// A JSON list with the elements of `items` appended: `json_insert` with one
/// `'$[#]'` (the end of the array) per element. SQLite has no function that
/// joins two arrays.
///
/// Each element is bound as a one-element array, so the connector writes it
/// as it writes the elements of a whole list, and `-> '$[0]'` takes it out as
/// JSON: bound alone, `true` would become `1` and an object a string.
fn render_list_append_owned(ctx: &mut RenderContext, list: &mut Expr, items: &mut Expr) {
    ctx.sql.push_str("json_insert(COALESCE(");
    render_expr_owned(ctx, list);
    ctx.sql.push_str(", '[]')");
    match items {
        Expr::Param(Value::Array(items)) => {
            for item in std::mem::take(items) {
                ctx.sql.push_str(", '$[#]', (");
                ctx.push_param(Value::Array(vec![item]));
                ctx.sql.push_str(" -> '$[0]')");
            }
        }
        other => {
            ctx.sql.push_str(", '$[#]', ");
            render_expr_owned(ctx, other);
        }
    }
    ctx.sql.push(')');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_filters_and_append_render_over_the_json_array() {
        let tags = || Expr::qualified_column("posts", "tags");
        let select = Select::from_table("posts")
            .filter(
                Expr::list_has_some(tags(), vec![Value::String("rust".to_string())])
                    .and(Expr::list_length(tags()).gt(Expr::param(0))),
            )
            .build()
            .unwrap();
        assert_eq!(
            SqliteDialect.render_select(&select).unwrap().text,
            "SELECT * FROM \"posts\" WHERE ((EXISTS (SELECT 1 FROM json_each(\"posts\".\"tags\") AS _col \
             WHERE EXISTS (SELECT 1 FROM json_each(?) AS _rhs WHERE _col.value IS _rhs.value)) \
             AND (\"posts\".\"tags\" IS NOT NULL)) AND (COALESCE(json_array_length(\"posts\".\"tags\"), 0) > ?))"
        );

        let update = Update::table("posts")
            .set(
                nautilus_core::ColumnMarker::new("posts", "tags"),
                Expr::list_append(
                    Expr::column("tags"),
                    vec![Value::String("a".to_string()), Value::Bool(true)],
                ),
            )
            .build()
            .unwrap();
        let sql = SqliteDialect.render_update(&update).unwrap();
        assert_eq!(
            sql.text,
            "UPDATE \"posts\" SET \"tags\" = json_insert(COALESCE(\"tags\", '[]'), \
             '$[#]', (? -> '$[0]'), '$[#]', (? -> '$[0]'))"
        );
        assert_eq!(
            sql.params,
            vec![
                Value::Array(vec![Value::String("a".to_string())]),
                Value::Array(vec![Value::Bool(true)]),
            ]
        );
    }

    #[test]
    fn upsert_renders_on_conflict_do_update() {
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
            .build()
            .unwrap();

        let sql = SqliteDialect.render_insert(&insert).unwrap();

        assert_eq!(
            sql.text,
            "INSERT INTO \"users\" (\"email\", \"name\") VALUES (?, ?) \
             ON CONFLICT (\"email\") DO UPDATE SET \"name\" = ?"
        );
        assert_eq!(sql.params.len(), 3);
    }

    #[test]
    fn test_array_contains_operator() {
        let dialect = SqliteDialect;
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
            "SELECT * FROM \"posts\" WHERE NOT EXISTS (SELECT 1 FROM json_each(?) AS _rhs WHERE NOT EXISTS (SELECT 1 FROM json_each(\"posts\".\"tags\") AS _col WHERE _col.value IS _rhs.value))"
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
        let dialect = SqliteDialect;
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
            "SELECT * FROM \"posts\" WHERE NOT EXISTS (SELECT 1 FROM json_each(\"posts\".\"tags\") AS _col WHERE NOT EXISTS (SELECT 1 FROM json_each(?) AS _rhs WHERE _col.value IS _rhs.value))"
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
        let dialect = SqliteDialect;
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
            "SELECT * FROM \"posts\" WHERE EXISTS (SELECT 1 FROM json_each(\"posts\".\"tags\") AS _col WHERE EXISTS (SELECT 1 FROM json_each(?) AS _rhs WHERE _col.value IS _rhs.value))"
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
    fn composite_field_ordering_uses_json_extract() {
        let dialect = SqliteDialect;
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
            "SELECT * FROM \"shipments\" ORDER BY json_extract(\"shipments\".\"delivery_snapshot\", '$.\"etaMinutes\"') ASC"
        );
    }
}
