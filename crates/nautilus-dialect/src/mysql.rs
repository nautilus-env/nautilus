//! MySQL SQL dialect renderer.

use crate::dialect::{Dialect, Sql};
use crate::macros::expressions::render_expr_common_mut;
use crate::macros::select::render_select_body_core_mut;
use crate::macros::write::{
    render_assignment_mut, render_delete_body_mut, render_insert_body_mut, render_update_body_mut,
};
use nautilus_core::{
    BinaryOp, Delete, Error, Expr, Insert, JsonPathCast, OnConflict, Result, Select, Update, Value,
};

/// MySQL SQL dialect renderer.
#[derive(Debug, Clone, Copy)]
pub struct MysqlDialect;

/// Renders query ASTs into MySQL-compatible SQL with `?` placeholders
/// and backtick-quoted identifiers.
impl Dialect for MysqlDialect {
    fn supports_returning(&self) -> bool {
        false
    }

    fn render_select_owned(&self, mut select: Select) -> Result<Sql> {
        crate::clauses::check_no_function_source(&select, "MySQL")?;
        let mut ctx =
            RenderContext::with_estimate(crate::render_estimate::estimate_select_render(&select));
        render_select_body_core_mut!(
            &mut ctx,
            &mut select,
            '`',
            render_expr_owned,
            false,
            "18446744073709551615"
        );
        ctx.finish()
    }

    fn render_insert_owned(&self, mut insert: Insert) -> Result<Sql> {
        let mut ctx =
            RenderContext::with_estimate(crate::render_estimate::estimate_insert_render(&insert));
        render_insert_body_mut!(
            &mut ctx,
            &mut insert,
            '`',
            false,
            crate::expr::no_param_cast,
            render_on_duplicate_key,
            mysql_insert_into,
            crate::clauses::DefaultsOnlyRows::EmptyRows
        );
        ctx.finish()
    }

    fn render_update_owned(&self, mut update: Update) -> Result<Sql> {
        let mut ctx =
            RenderContext::with_estimate(crate::render_estimate::estimate_update_render(&update));
        render_update_body_mut!(
            &mut ctx,
            &mut update,
            '`',
            render_expr_owned,
            false,
            crate::expr::no_param_cast
        );
        ctx.finish()
    }

    fn render_delete_owned(&self, mut delete: Delete) -> Result<Sql> {
        let mut ctx =
            RenderContext::with_estimate(crate::render_estimate::estimate_delete_render(&delete));
        render_delete_body_mut!(&mut ctx, &mut delete, '`', render_expr_owned, false);
        ctx.finish()
    }
}

struct RenderContext {
    sql: String,
    params: Vec<Value>,
    error: Option<Error>,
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
            error: None,
        }
    }

    fn push_param(&mut self, value: Value) {
        self.params.push(value);
        self.sql.push('?');
    }

    fn take_param(&mut self, value: &mut Value) {
        self.push_param(std::mem::replace(value, Value::Null));
    }

    /// Bind a SELECT's offset. MySQL optimizes a prepared statement again on
    /// every execution, with the values it is given, so the statement stays
    /// reusable.
    fn push_offset(&mut self, skip: u32) {
        self.push_param(Value::I64(i64::from(skip)));
    }

    fn fail(&mut self, message: impl Into<String>) {
        if self.error.is_none() {
            self.error = Some(Error::InvalidQuery(message.into()));
        }
    }

    fn finish(self) -> Result<Sql> {
        if let Some(err) = self.error {
            return Err(err);
        }

        Ok(Sql::new(self.sql, self.params))
    }
}

/// `INSERT IGNORE INTO ` for [`OnConflict::skip_duplicates`]: a self-assignment
/// in `ON DUPLICATE KEY UPDATE` would skip the same rows, but with the
/// `CLIENT_FOUND_ROWS` flag sqlx connects with, MySQL counts each of them as
/// affected.
fn mysql_insert_into(insert: &Insert) -> &'static str {
    match &insert.on_conflict {
        Some(on_conflict) if on_conflict.skips_duplicates() => "INSERT IGNORE INTO ",
        _ => "INSERT INTO ",
    }
}

/// MySQL's counterpart to `ON CONFLICT ... DO UPDATE`.
///
/// The conflict target is not part of the syntax — MySQL matches against every
/// unique key on the table — so `on_conflict.target` only serves the
/// "do nothing" case, which MySQL expresses as a self-assignment because it has
/// no `DO NOTHING`.
fn render_on_duplicate_key(ctx: &mut RenderContext, on_conflict: &mut OnConflict) {
    if on_conflict.skips_duplicates() {
        return;
    }
    ctx.sql.push_str(" ON DUPLICATE KEY UPDATE ");

    if on_conflict.update.is_empty() {
        let Some(anchor) = on_conflict.target.first() else {
            ctx.fail("ON DUPLICATE KEY UPDATE requires at least one conflict target column");
            return;
        };
        crate::ident::push_quoted_identifier(&mut ctx.sql, &anchor.name, '`');
        ctx.sql.push_str(" = ");
        crate::ident::push_quoted_identifier(&mut ctx.sql, &anchor.name, '`');
        return;
    }

    for (i, (col, assignment)) in on_conflict.update.iter_mut().enumerate() {
        if i > 0 {
            ctx.sql.push_str(", ");
        }
        crate::ident::push_quoted_identifier(&mut ctx.sql, &col.name, '`');
        ctx.sql.push_str(" = ");
        render_assignment_mut!(
            ctx,
            assignment,
            render_expr_owned,
            crate::expr::no_param_cast
        );
    }
}

fn render_select_body_owned(ctx: &mut RenderContext, select: &mut nautilus_core::Select) {
    render_select_body_core_mut!(
        ctx,
        select,
        '`',
        render_expr_owned,
        false,
        "18446744073709551615"
    );
}

fn mysql_function_name(name: &str) -> &str {
    match name {
        "json_agg" => "JSON_ARRAYAGG",
        "json_build_object" => "JSON_OBJECT",
        _ => crate::expr::untyped_aggregate_name(name),
    }
}

/// `list` shares an element with `items`: one `JSON_CONTAINS` per element,
/// each bound as a one-element array, joined by `OR`. `JSON_OVERLAPS` would
/// take the array at once, but MySQL before 8.0.17 and MariaDB before 10.9
/// lack it.
fn render_overlaps_owned(ctx: &mut RenderContext, list: &mut Expr, items: Vec<Value>) {
    if items.is_empty() {
        ctx.sql.push_str("(1 = 0)");
        return;
    }
    ctx.sql.push('(');
    for (index, item) in items.into_iter().enumerate() {
        if index > 0 {
            ctx.sql.push_str(" OR ");
        }
        ctx.sql.push_str("JSON_CONTAINS(");
        render_expr_owned(ctx, list);
        ctx.sql.push_str(", ");
        ctx.push_param(Value::Array(vec![item]));
        ctx.sql.push(')');
    }
    ctx.sql.push(')');
}

fn render_case_filtered_aggregate_owned(
    ctx: &mut RenderContext,
    fn_name: &str,
    arg: &mut Expr,
    predicate: &mut Expr,
) {
    ctx.sql.push_str(fn_name);
    ctx.sql.push_str("(CASE WHEN ");
    render_expr_owned(ctx, predicate);
    ctx.sql.push_str(" THEN ");
    render_expr_owned(ctx, arg);
    ctx.sql.push_str(" ELSE NULL END)");
}

fn render_filter_owned(ctx: &mut RenderContext, expr: &mut Expr, predicate: &mut Expr) {
    let Expr::FunctionCall { name, args } = expr else {
        ctx.fail("MysqlDialect can only emulate FILTER for aggregate function calls");
        return;
    };

    let upper = name.to_ascii_uppercase();
    match (upper.as_str(), args.as_mut_slice()) {
        ("COUNT", [Expr::Star]) => {
            ctx.sql.push_str("COUNT(CASE WHEN ");
            render_expr_owned(ctx, predicate);
            ctx.sql.push_str(" THEN 1 ELSE NULL END)");
        }
        ("COUNT", [arg]) | ("SUM", [arg]) | ("AVG", [arg]) | ("MIN", [arg]) | ("MAX", [arg]) => {
            render_case_filtered_aggregate_owned(ctx, upper.as_str(), arg, predicate);
        }
        ("JSON_AGG", [_]) => {
            ctx.fail(
                "MysqlDialect cannot emulate FILTER for json_agg without changing JSON null semantics",
            );
        }
        (_, []) => {
            ctx.fail(format!(
                "MysqlDialect cannot emulate FILTER for function '{}' with zero arguments",
                name
            ));
        }
        _ => {
            ctx.fail(format!(
                "MysqlDialect cannot emulate FILTER for function '{}' with {} arguments",
                name,
                args.len()
            ));
        }
    }
}

fn render_json_extract_unquoted(ctx: &mut RenderContext, table: &str, column: &str, key: &str) {
    ctx.sql.push_str("JSON_UNQUOTE(JSON_EXTRACT(");
    crate::ident::push_qualified_identifier(&mut ctx.sql, table, column, '`');
    ctx.sql.push_str(", ");
    crate::ident::push_json_object_path_literal(
        &mut ctx.sql,
        key,
        crate::ident::push_mysql_string_literal,
    );
    ctx.sql.push_str("))");
}

fn render_composite_field_owned(
    ctx: &mut RenderContext,
    table: &str,
    column: &str,
    key: &str,
    cast: JsonPathCast,
) {
    match cast {
        JsonPathCast::None => render_json_extract_unquoted(ctx, table, column, key),
        JsonPathCast::Signed => {
            ctx.sql.push_str("CAST(");
            render_json_extract_unquoted(ctx, table, column, key);
            ctx.sql.push_str(" AS SIGNED)");
        }
        JsonPathCast::Double => {
            ctx.sql.push_str("CAST(");
            render_json_extract_unquoted(ctx, table, column, key);
            ctx.sql.push_str(" AS DOUBLE)");
        }
        JsonPathCast::Decimal => {
            ctx.sql.push_str("CAST(");
            render_json_extract_unquoted(ctx, table, column, key);
            ctx.sql.push_str(" AS DECIMAL(65, 30))");
        }
    }
}

fn render_expr_owned(ctx: &mut RenderContext, expr: &mut Expr) {
    if ctx.error.is_some() {
        return;
    }

    render_expr_common_mut!(
        ctx,
        expr,
        '`',
        crate::ident::push_mysql_string_literal,
        render_expr_owned,
        render_select_body_owned,
        {
        Expr::CompositeField {
            table,
            column,
            json_key,
            json_cast,
            ..
        } => {
            render_composite_field_owned(ctx, table, column, json_key, *json_cast);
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
                        ctx.sql.push_str("JSON_CONTAINS(");
                        render_expr_owned(ctx, left.as_mut());
                        ctx.sql.push_str(", ");
                        render_expr_owned(ctx, right.as_mut());
                        ctx.sql.push(')');
                    }
                    BinaryOp::ArrayContainedBy => {
                        ctx.sql.push_str("JSON_CONTAINS(");
                        render_expr_owned(ctx, right.as_mut());
                        ctx.sql.push_str(", ");
                        render_expr_owned(ctx, left.as_mut());
                        ctx.sql.push(')');
                    }
                    BinaryOp::ArrayOverlaps => {
                        if let Expr::Param(Value::Array(items)) = right.as_mut() {
                            render_overlaps_owned(ctx, left.as_mut(), std::mem::take(items));
                        } else {
                            ctx.fail(
                                "MysqlDialect renders ArrayOverlaps only against a bound array, because JSON_OVERLAPS is unavailable on some supported MySQL-family backends",
                            );
                        }
                    }
                    _ => unreachable!(),
                }
            } else {
                ctx.sql.push('(');
                render_expr_owned(ctx, left.as_mut());
                ctx.sql.push(' ');
                ctx.sql.push_str(if *op == BinaryOp::IntDiv {
                    "DIV"
                } else {
                    crate::expr::binary_op_sql(op)
                });
                ctx.sql.push(' ');
                render_expr_owned(ctx, right.as_mut());
                if matches!(*op, BinaryOp::LikeEscape) {
                    // A hex literal keeps the escape character in either SQL mode.
                    ctx.sql.push_str(" ESCAPE X'5C'");
                }
                ctx.sql.push(')');
            }
        }
        Expr::FunctionCall { name, args } => {
            match (name.as_str(), args.as_mut_slice()) {
                (nautilus_core::expr::JSON_EQUAL_FUNCTION, [left, right]) => {
                    ctx.sql.push('(');
                    render_expr_owned(ctx, left);
                    ctx.sql.push_str(" = JSON_EXTRACT(");
                    render_expr_owned(ctx, right);
                    ctx.sql.push_str(", '$'))");
                    return;
                }
                (nautilus_core::expr::LIST_LENGTH_FUNCTION, [list]) => {
                    ctx.sql.push_str("COALESCE(JSON_LENGTH(");
                    render_expr_owned(ctx, list);
                    ctx.sql.push_str("), 0)");
                    return;
                }
                (nautilus_core::expr::LIST_APPEND_FUNCTION, [list, items]) => {
                    // Merging two arrays concatenates them.
                    ctx.sql.push_str("JSON_MERGE_PRESERVE(COALESCE(");
                    render_expr_owned(ctx, list);
                    ctx.sql.push_str(", JSON_ARRAY()), ");
                    render_expr_owned(ctx, items);
                    ctx.sql.push(')');
                    return;
                }
                _ => {}
            }
            let mysql_name = mysql_function_name(name);
            ctx.sql.push_str(mysql_name);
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
            render_filter_owned(ctx, expr.as_mut(), predicate.as_mut());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upsert_renders_on_duplicate_key_update() {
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

        let sql = MysqlDialect.render_insert(&insert).unwrap();

        assert_eq!(
            sql.text,
            "INSERT INTO `users` (`email`, `name`) VALUES (?, ?) \
             ON DUPLICATE KEY UPDATE `name` = ?"
        );
        assert_eq!(sql.params.len(), 3);
    }

    #[test]
    fn upsert_without_assignments_self_assigns_the_conflict_column() {
        let insert = Insert::into_table("users")
            .columns(vec![nautilus_core::ColumnMarker::new("users", "email")])
            .values(vec![Value::String("alice@example.com".to_string())])
            .on_conflict(nautilus_core::OnConflict::do_nothing(vec![
                nautilus_core::ColumnMarker::new("users", "email"),
            ]))
            .build()
            .unwrap();

        let sql = MysqlDialect.render_insert(&insert).unwrap();

        assert_eq!(
            sql.text,
            "INSERT INTO `users` (`email`) VALUES (?) ON DUPLICATE KEY UPDATE `email` = `email`"
        );
    }

    #[test]
    fn test_skip_without_take() {
        let dialect = MysqlDialect;
        let select = Select::from_table("users").skip(20).build().unwrap();
        let sql = dialect.render_select(&select).unwrap();

        assert_eq!(
            sql.text,
            "SELECT * FROM `users` LIMIT 18446744073709551615 OFFSET ?"
        );
        assert_eq!(sql.params, vec![Value::I64(20)]);
        assert!(sql.persistent);
    }

    #[test]
    fn test_insert_returning_is_omitted() {
        let dialect = MysqlDialect;
        let insert = Insert::into_table("users")
            .column(nautilus_core::ColumnMarker::new("users", "email"))
            .values(vec![Value::String("alice@example.com".to_string())])
            .returning(vec![
                nautilus_core::ColumnMarker::new("users", "id"),
                nautilus_core::ColumnMarker::new("users", "email"),
            ])
            .build()
            .unwrap();
        let sql = dialect.render_insert(&insert).unwrap();

        assert_eq!(sql.text, "INSERT INTO `users` (`email`) VALUES (?)");
        assert!(!sql.text.contains("RETURNING"));
    }

    #[test]
    fn test_update_returning_is_omitted() {
        let dialect = MysqlDialect;
        let update = Update::table("users")
            .set(
                nautilus_core::ColumnMarker::new("users", "email"),
                Value::String("new@example.com".to_string()),
            )
            .filter(Expr::column("id").eq(Expr::param(Value::I64(1))))
            .returning(vec![
                nautilus_core::ColumnMarker::new("users", "id"),
                nautilus_core::ColumnMarker::new("users", "email"),
            ])
            .build()
            .unwrap();
        let sql = dialect.render_update(&update).unwrap();

        assert_eq!(sql.text, "UPDATE `users` SET `email` = ? WHERE (`id` = ?)");
        assert!(!sql.text.contains("RETURNING"));
    }

    #[test]
    fn test_delete_returning_is_omitted() {
        let dialect = MysqlDialect;
        let delete = Delete::from_table("users")
            .filter(Expr::column("id").eq(Expr::param(Value::I64(1))))
            .returning(vec![
                nautilus_core::ColumnMarker::new("users", "id"),
                nautilus_core::ColumnMarker::new("users", "email"),
            ])
            .build()
            .unwrap();
        let sql = dialect.render_delete(&delete).unwrap();

        assert_eq!(sql.text, "DELETE FROM `users` WHERE (`id` = ?)");
        assert!(!sql.text.contains("RETURNING"));
    }

    #[test]
    fn integer_division_uses_div_and_fractional_division_uses_slash() {
        for (op, operand, sql_operator) in [
            (BinaryOp::IntDiv, Value::I64(2), "DIV"),
            (BinaryOp::Div, Value::F64(2.0), "/"),
        ] {
            let select = Select::from_table("counters")
                .computed(
                    Expr::Binary {
                        left: Box::new(Expr::column("count")),
                        op,
                        right: Box::new(Expr::param(operand.clone())),
                    },
                    "result",
                )
                .build()
                .unwrap();
            let sql = MysqlDialect.render_select(&select).unwrap();
            assert!(
                sql.text.contains(&format!("(`count` {sql_operator} ?)")),
                "{}",
                sql.text
            );
            assert_eq!(sql.params, [operand]);
        }
    }

    #[test]
    fn test_filter_count_star_is_emulated() {
        let dialect = MysqlDialect;
        let select = Select::from_table("users")
            .computed(
                Expr::function_call("COUNT", vec![Expr::star()])
                    .filter(Expr::column("active").eq(Expr::param(Value::Bool(true)))),
                "active_count",
            )
            .build()
            .unwrap();

        let sql = dialect.render_select(&select).unwrap();

        assert_eq!(
            sql.text,
            "SELECT (COUNT(CASE WHEN (`active` = ?) THEN 1 ELSE NULL END)) AS `active_count` FROM `users`"
        );
        assert_eq!(sql.params, vec![Value::Bool(true)]);
    }

    #[test]
    fn test_filter_single_arg_aggregate_is_emulated() {
        let dialect = MysqlDialect;
        let select = Select::from_table("users")
            .computed(
                Expr::function_call("SUM", vec![Expr::column("score")])
                    .filter(Expr::column("active").eq(Expr::param(Value::Bool(true)))),
                "active_score",
            )
            .build()
            .unwrap();

        let sql = dialect.render_select(&select).unwrap();

        assert_eq!(
            sql.text,
            "SELECT (SUM(CASE WHEN (`active` = ?) THEN `score` ELSE NULL END)) AS `active_score` FROM `users`"
        );
        assert_eq!(sql.params, vec![Value::Bool(true)]);
    }

    #[test]
    fn test_filter_multi_arg_function_is_rejected() {
        let dialect = MysqlDialect;
        let select = Select::from_table("users")
            .computed(
                Expr::function_call(
                    "json_build_object",
                    vec![
                        Expr::Literal(nautilus_core::LiteralSql::from_static("score")),
                        Expr::column("score"),
                    ],
                )
                .filter(Expr::column("active").eq(Expr::param(Value::Bool(true)))),
                "payload",
            )
            .build()
            .unwrap();

        let err = dialect.render_select(&select).unwrap_err();
        assert!(
            err.to_string()
                .contains("cannot emulate FILTER for function 'json_build_object'")
        );
    }

    #[test]
    fn array_overlaps_tests_each_element_with_json_contains() {
        let overlaps = |items: Vec<Value>| {
            let expr = Expr::Binary {
                left: Box::new(Expr::qualified_column("posts", "tags")),
                op: BinaryOp::ArrayOverlaps,
                right: Box::new(Expr::param(Value::Array(items))),
            };
            let select = Select::from_table("posts").filter(expr).build().unwrap();
            MysqlDialect.render_select(&select).unwrap()
        };

        let sql = overlaps(vec![
            Value::String("rust".to_string()),
            Value::String("go".to_string()),
        ]);
        assert_eq!(
            sql.text,
            "SELECT * FROM `posts` WHERE (JSON_CONTAINS(`posts`.`tags`, ?) OR JSON_CONTAINS(`posts`.`tags`, ?))"
        );
        assert_eq!(
            sql.params,
            vec![
                Value::Array(vec![Value::String("rust".to_string())]),
                Value::Array(vec![Value::String("go".to_string())]),
            ]
        );

        let sql = overlaps(Vec::new());
        assert_eq!(sql.text, "SELECT * FROM `posts` WHERE (1 = 0)");
        assert!(sql.params.is_empty());
    }

    #[test]
    fn array_overlaps_against_anything_but_a_bound_array_is_rejected() {
        let expr = Expr::Binary {
            left: Box::new(Expr::qualified_column("posts", "tags")),
            op: BinaryOp::ArrayOverlaps,
            right: Box::new(Expr::qualified_column("posts", "other_tags")),
        };
        let select = Select::from_table("posts").filter(expr).build().unwrap();

        let err = MysqlDialect.render_select(&select).unwrap_err();
        assert!(err.to_string().contains("only against a bound array"));
    }

    #[test]
    fn list_filters_and_append_render_over_the_json_array() {
        let tags = || Expr::qualified_column("posts", "tags");
        let select = Select::from_table("posts")
            .filter(
                Expr::list_has_every(tags(), vec![Value::String("rust".to_string())])
                    .and(Expr::list_length(tags()).eq(Expr::param(0))),
            )
            .build()
            .unwrap();
        assert_eq!(
            MysqlDialect.render_select(&select).unwrap().text,
            "SELECT * FROM `posts` WHERE ((JSON_CONTAINS(`posts`.`tags`, ?) AND (`posts`.`tags` IS NOT NULL)) \
             AND (COALESCE(JSON_LENGTH(`posts`.`tags`), 0) = ?))"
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
        let sql = MysqlDialect.render_update(&update).unwrap();
        assert_eq!(
            sql.text,
            "UPDATE `posts` SET `tags` = JSON_MERGE_PRESERVE(COALESCE(`tags`, JSON_ARRAY()), ?)"
        );
        assert_eq!(
            sql.params,
            vec![Value::Array(vec![
                Value::String("a".to_string()),
                Value::Bool(true)
            ])]
        );
    }

    #[test]
    fn composite_field_ordering_uses_json_extract_with_numeric_cast() {
        let dialect = MysqlDialect;
        let select = Select::from_table("shipments")
            .order_by_expr(
                Expr::composite_field(
                    "shipments",
                    "delivery_snapshot",
                    "eta_minutes",
                    "etaMinutes",
                    JsonPathCast::Signed,
                ),
                nautilus_core::OrderDir::Asc,
            )
            .build()
            .unwrap();
        let sql = dialect.render_select(&select).unwrap();

        assert_eq!(
            sql.text,
            "SELECT * FROM `shipments` ORDER BY CAST(JSON_UNQUOTE(JSON_EXTRACT(`shipments`.`delivery_snapshot`, '$.\"etaMinutes\"')) AS SIGNED) ASC"
        );
    }
}
