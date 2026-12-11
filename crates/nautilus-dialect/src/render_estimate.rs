//! Conservative capacity estimates for SQL rendering buffers.
//!
//! This module walks the query AST before rendering so each dialect can
//! preallocate the `String` used for SQL text and the `Vec<Value>` used for
//! bound parameters.
//!
//! The estimates are intentionally conservative: they aim to reduce avoidable
//! reallocations in hot paths, not to predict the exact final size. Rendering
//! remains correct even when the estimate is imperfect, because the underlying
//! buffers can still grow normally if needed.

use nautilus_core::{Assignment, Delete, Insert, InsertValue, Select, Update, Value};

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct RenderEstimate {
    pub(crate) sql_capacity: usize,
    pub(crate) params_capacity: usize,
}

impl RenderEstimate {
    pub(crate) const fn new(sql_capacity: usize, params_capacity: usize) -> Self {
        Self {
            sql_capacity,
            params_capacity,
        }
    }

    pub(crate) fn add_sql(&mut self, sql_capacity: usize) {
        self.sql_capacity += sql_capacity;
    }

    pub(crate) fn add_param(&mut self, should_bind: bool) {
        self.params_capacity += usize::from(should_bind);
    }

    pub(crate) fn merge(&mut self, other: Self) {
        self.sql_capacity += other.sql_capacity;
        self.params_capacity += other.params_capacity;
    }
}

/// Estimate the render-time capacity for a SELECT query.
pub(crate) fn estimate_select_render(select: &Select) -> RenderEstimate {
    let alias_len = select
        .table_alias
        .as_deref()
        .map_or(0, |alias| alias.len() + 6);
    let mut estimate =
        RenderEstimate::new(32 + estimate_table_name_len(&select.table) + alias_len, 0);
    if let Some(source) = select.source.as_ref() {
        estimate.add_sql(
            source
                .schema
                .as_deref()
                .map_or(0, |schema| schema.len() + 3)
                + source.name.len()
                + select.table.name.len()
                + 8,
        );
        for (name, value) in &source.args {
            let sql_type = source
                .params
                .iter()
                .find(|param| param.name == *name)
                .map_or(0, |param| param.sql_type.as_str().len());
            estimate.add_sql(name.len() + sql_type + 14);
            estimate.add_param(!matches!(value, nautilus_core::Value::Null));
        }
    }

    if select.items.is_empty() && select.joins.iter().all(|join| join.items.is_empty()) {
        estimate.add_sql(1);
    } else {
        for item in &select.items {
            estimate.merge(estimate_select_item(item));
            estimate.add_sql(2);
        }
        for join in &select.joins {
            for item in &join.items {
                estimate.merge(estimate_select_item(item));
                estimate.add_sql(2);
            }
        }
    }

    if !select.distinct.is_empty() {
        estimate.add_sql(16);
        for column in &select.distinct {
            estimate.add_sql(estimate_column_reference_len(column) + 2);
        }
    }

    for join in &select.joins {
        estimate.add_sql(24 + estimate_table_name_len(&join.table));
        estimate.merge(estimate_expr_render(&join.on));
    }

    if let Some(filter) = select.filter.as_ref() {
        estimate.add_sql(7);
        estimate.merge(estimate_expr_render(filter));
    }

    if !select.group_by.is_empty() {
        estimate.add_sql(10);
        for column in &select.group_by {
            estimate.add_sql(estimate_qualified_identifier_len(&column.table, &column.name) + 2);
        }
    }

    if let Some(having) = select.having.as_ref() {
        estimate.add_sql(8);
        estimate.merge(estimate_expr_render(having));
    }

    if !select.order_by_items.is_empty() {
        estimate.add_sql(10);
        for item in &select.order_by_items {
            estimate.merge(estimate_order_by_item(item));
            estimate.add_sql(5);
        }
    } else {
        if !select.order_by.is_empty() || !select.order_by_exprs.is_empty() {
            estimate.add_sql(10);
        }
        for order in &select.order_by {
            estimate.add_sql(estimate_column_reference_len(&order.column) + 5);
        }
        for (expr, _) in &select.order_by_exprs {
            estimate.merge(estimate_expr_render(expr));
            estimate.add_sql(5);
        }
    }

    if let Some(take) = select.take {
        estimate.add_sql(7 + decimal_len_u64(u64::from(take.unsigned_abs())));
    } else if select.skip.is_some() {
        estimate.add_sql(27);
    }

    if select.skip.is_some() {
        estimate.add_sql(14);
        estimate.add_param(true);
    }

    if let Some(window) = select.partition_window.as_ref() {
        estimate.add_sql(96);
        for column in &window.partition_by {
            estimate.add_sql(estimate_column_reference_len(column) + 2);
        }
        for item in &select.items {
            estimate.merge(estimate_select_item(item));
        }
        for join in &select.joins {
            for item in &join.items {
                estimate.merge(estimate_select_item(item));
            }
        }
    }

    estimate
}

/// Estimate the render-time capacity for an INSERT query.
pub(crate) fn estimate_insert_render(insert: &Insert) -> RenderEstimate {
    let mut estimate = RenderEstimate::new(32 + estimate_table_name_len(&insert.table), 0);

    for column in &insert.columns {
        estimate.add_sql(estimate_identifier_len(&column.name) + 2);
    }

    for row in &insert.values {
        estimate.add_sql(4);
        for cell in row {
            match cell {
                InsertValue::Default => estimate.add_sql(9),
                InsertValue::Value(Value::Null) => estimate.add_sql(4),
                InsertValue::Value(value) => {
                    estimate.add_sql(8);
                    estimate.add_param(true);
                    if let Some((_, type_name)) = value.enum_binding() {
                        estimate.add_sql(2 + type_name.len());
                    }
                }
            }
        }
    }

    if let Some(on_conflict) = &insert.on_conflict {
        estimate.add_sql(32);
        for column in &on_conflict.target {
            estimate.add_sql(estimate_identifier_len(&column.name) + 2);
        }
        for (column, assignment) in &on_conflict.update {
            estimate.add_sql(estimate_identifier_len(&column.name) + 11);
            estimate.merge(estimate_assignment_render(assignment));
        }
    }

    if !insert.returning.is_empty() {
        estimate.add_sql(12);
        for column in &insert.returning {
            estimate.add_sql(
                estimate_qualified_identifier_len(&column.table, &column.name)
                    + estimate_column_alias_len(column)
                    + 6,
            );
        }
    }

    estimate
}

/// Estimate the render-time capacity of one `SET` right-hand side.
fn estimate_assignment_render(assignment: &Assignment) -> RenderEstimate {
    match assignment {
        Assignment::Value(Value::Null) => RenderEstimate::new(4, 0),
        Assignment::Value(value) => {
            let mut estimate = RenderEstimate::new(8, 0);
            estimate.add_param(true);
            if let Some((_, type_name)) = value.enum_binding() {
                estimate.add_sql(2 + type_name.len());
            }
            estimate
        }
        Assignment::Expr(expr) => estimate_expr_render(expr),
    }
}

/// Estimate the render-time capacity for an UPDATE query.
pub(crate) fn estimate_update_render(update: &Update) -> RenderEstimate {
    let mut estimate = RenderEstimate::new(24 + estimate_table_name_len(&update.table), 0);

    for (column, assignment) in &update.assignments {
        estimate.add_sql(estimate_identifier_len(&column.name) + 6);
        estimate.merge(estimate_assignment_render(assignment));
    }

    if let Some(filter) = update.filter.as_ref() {
        estimate.add_sql(7);
        estimate.merge(estimate_expr_render(filter));
    }

    if !update.returning.is_empty() {
        estimate.add_sql(12);
        for column in &update.returning {
            estimate.add_sql(
                estimate_qualified_identifier_len(&column.table, &column.name)
                    + estimate_column_alias_len(column)
                    + 6,
            );
        }
    }

    estimate
}

/// Estimate the render-time capacity for a DELETE query.
pub(crate) fn estimate_delete_render(delete: &Delete) -> RenderEstimate {
    let mut estimate = RenderEstimate::new(24 + estimate_table_name_len(&delete.table), 0);

    if let Some(filter) = delete.filter.as_ref() {
        estimate.add_sql(7);
        estimate.merge(estimate_expr_render(filter));
    }

    if !delete.returning.is_empty() {
        estimate.add_sql(12);
        for column in &delete.returning {
            estimate.add_sql(
                estimate_qualified_identifier_len(&column.table, &column.name)
                    + estimate_column_alias_len(column)
                    + 6,
            );
        }
    }

    estimate
}

fn estimate_select_item(item: &nautilus_core::SelectItem) -> RenderEstimate {
    match item {
        nautilus_core::SelectItem::Column(column) => RenderEstimate::new(
            estimate_qualified_identifier_len(&column.table, &column.name)
                + estimate_column_alias_len(column)
                + 6,
            0,
        ),
        nautilus_core::SelectItem::Computed { expr, alias } => {
            let mut estimate = RenderEstimate::new(estimate_identifier_len(alias) + 6, 0);
            estimate.merge(estimate_expr_render(expr));
            estimate
        }
    }
}

fn estimate_order_by_item(item: &nautilus_core::OrderByItem) -> RenderEstimate {
    match item {
        nautilus_core::OrderByItem::Column(order) => {
            RenderEstimate::new(estimate_column_reference_len(&order.column) + 5, 0)
        }
        nautilus_core::OrderByItem::Expr(expr, _) => {
            let mut estimate = estimate_expr_render(expr);
            estimate.add_sql(5);
            estimate
        }
    }
}

fn estimate_expr_render(expr: &nautilus_core::Expr) -> RenderEstimate {
    use nautilus_core::Expr;

    match expr {
        Expr::Column(column) => RenderEstimate::new(estimate_column_reference_len(column), 0),
        Expr::CompositeField {
            table,
            column,
            field,
            json_key,
            ..
        } => RenderEstimate::new(
            estimate_qualified_identifier_len(table, column)
                + estimate_identifier_len(field)
                + json_key.len()
                + 48,
            0,
        ),
        Expr::Param(value) => {
            if matches!(value, Value::Null) {
                RenderEstimate::new(4, 0)
            } else {
                RenderEstimate::new(8, 1)
            }
        }
        Expr::Binary { left, right, .. } => {
            let mut estimate = RenderEstimate::new(8, 0);
            estimate.merge(estimate_expr_render(left));
            estimate.merge(estimate_expr_render(right));
            estimate
        }
        Expr::Not(inner) => {
            let mut estimate = RenderEstimate::new(6, 0);
            estimate.merge(estimate_expr_render(inner));
            estimate
        }
        Expr::FunctionCall { name, args } => {
            let mut estimate = RenderEstimate::new(name.len() + 2, 0);
            for arg in args {
                estimate.merge(estimate_expr_render(arg));
                estimate.add_sql(2);
            }
            estimate
        }
        Expr::Filter { expr, predicate } => {
            let mut estimate = RenderEstimate::new(18, 0);
            estimate.merge(estimate_expr_render(expr));
            estimate.merge(estimate_expr_render(predicate));
            estimate
        }
        Expr::Exists(select) | Expr::NotExists(select) | Expr::ScalarSubquery(select) => {
            let mut estimate = RenderEstimate::new(12, 0);
            estimate.merge(estimate_select_render(select));
            estimate
        }
        Expr::Relation { relation, .. } => {
            let mut estimate =
                RenderEstimate::new(40 + estimate_table_name_len(&relation.target_table), 0);
            estimate.add_sql(estimate_qualified_identifier_len(
                relation.target_table.as_str(),
                &relation.fk_db,
            ));
            estimate.add_sql(estimate_qualified_identifier_len(
                &relation.parent_table,
                &relation.pk_db,
            ));
            for (parent, child) in &relation.additional_key_columns {
                estimate.add_sql(
                    8 + estimate_qualified_identifier_len(relation.target_table.as_str(), child)
                        + estimate_qualified_identifier_len(&relation.parent_table, parent),
                );
            }
            estimate.merge(estimate_expr_render(&relation.filter));
            estimate
        }
        Expr::IsNull(inner) | Expr::IsNotNull(inner) => {
            let mut estimate = RenderEstimate::new(12, 0);
            estimate.merge(estimate_expr_render(inner));
            estimate
        }
        Expr::Literal(value) => RenderEstimate::new(value.as_str().len() * 2 + 2, 0),
        Expr::List(values) => {
            let mut estimate = RenderEstimate::default();
            for value in values {
                estimate.merge(estimate_expr_render(value));
                estimate.add_sql(2);
            }
            estimate
        }
        Expr::CaseWhen { condition, then } => {
            let mut estimate = RenderEstimate::new(28, 0);
            estimate.merge(estimate_expr_render(condition));
            estimate.merge(estimate_expr_render(then));
            estimate
        }
        Expr::Case { operand, branches } => {
            let mut estimate = RenderEstimate::new(9, 0);
            estimate.merge(estimate_expr_render(operand));
            for (when, then) in branches {
                estimate.add_sql(12);
                estimate.merge(estimate_expr_render(when));
                estimate.merge(estimate_expr_render(then));
            }
            estimate
        }
        Expr::Integer(_) => RenderEstimate::new(20, 0),
        Expr::Star => RenderEstimate::new(1, 0),
    }
}

fn estimate_column_reference_len(column: &nautilus_core::ColumnRef) -> usize {
    match column.table() {
        Some(table) => estimate_qualified_identifier_len(table, column.name()),
        None => estimate_identifier_len(column.name()),
    }
}

fn estimate_qualified_identifier_len(table: &str, column: &str) -> usize {
    estimate_identifier_len(table) + 1 + estimate_identifier_len(column)
}

fn estimate_column_alias_len(column: &nautilus_core::ColumnMarker) -> usize {
    estimate_identifier_len(&column.table) + estimate_identifier_len(&column.name) + 2
}

fn estimate_identifier_len(name: &str) -> usize {
    name.len() + 4
}

fn estimate_table_name_len(table: &nautilus_core::TableName) -> usize {
    match table.schema() {
        Some(schema) => estimate_identifier_len(schema) + 1 + estimate_identifier_len(&table.name),
        None => estimate_identifier_len(&table.name),
    }
}

fn decimal_len_u64(mut value: u64) -> usize {
    let mut digits = 1;
    while value >= 10 {
        value /= 10;
        digits += 1;
    }
    digits
}
