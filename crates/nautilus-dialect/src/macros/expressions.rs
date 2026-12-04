//! The macro for the expression forms every dialect renders the same way.

/// Render the expression forms every dialect spells the same way, leaving
/// `$specific` to add the ones a dialect renders its own way.
macro_rules! render_expr_common_mut {
    (
        $ctx:expr, $expr:expr,
        $quote:expr, $push_literal:path, $render_expr:ident, $render_select_body:ident,
        { $($specific:tt)* }
    ) => {
        match $expr {
            nautilus_core::Expr::Column(column) => {
                crate::ident::push_column_reference(&mut $ctx.sql, column, $quote);
            }
            nautilus_core::Expr::Not(inner) => {
                $ctx.sql.push_str("NOT (");
                $render_expr($ctx, inner.as_mut());
                $ctx.sql.push(')');
            }
            nautilus_core::Expr::Exists(subquery) => {
                $ctx.sql.push_str("EXISTS (");
                $render_select_body($ctx, subquery.as_mut());
                $ctx.sql.push(')');
            }
            nautilus_core::Expr::NotExists(subquery) => {
                $ctx.sql.push_str("NOT EXISTS (");
                $render_select_body($ctx, subquery.as_mut());
                $ctx.sql.push(')');
            }
            nautilus_core::Expr::Relation { op, relation } => {
                let is_exists = matches!(*op, nautilus_core::expr::RelationFilterOp::Some);
                if is_exists {
                    $ctx.sql.push_str("EXISTS (SELECT * FROM ");
                } else {
                    $ctx.sql.push_str("NOT EXISTS (SELECT * FROM ");
                }
                // On a self relation the parent's table is the child's too, so
                // the child table is aliased or the parent key would read the
                // child row's own. A nested self relation takes the alias as its
                // parent and so is not one any more: one alias is enough.
                let self_relation = relation.target_table.as_str() == relation.parent_table;
                if self_relation {
                    let relation = relation.as_mut();
                    relation.filter.requalify_table(
                        relation.target_table.as_str(),
                        crate::ident::RELATED_TABLE_ALIAS,
                    );
                }
                let child_table = if self_relation {
                    crate::ident::RELATED_TABLE_ALIAS
                } else {
                    relation.target_table.as_str()
                };
                let push_child_table = |sql: &mut String| {
                    crate::ident::push_table_name(sql, &relation.target_table, $quote);
                    if self_relation {
                        sql.push_str(" AS ");
                        crate::ident::push_quoted_identifier(
                            sql,
                            crate::ident::RELATED_TABLE_ALIAS,
                            $quote,
                        );
                    }
                };
                // An implicit many-to-many keeps its links in a table of its
                // own, so the subquery starts there and joins the children in;
                // every other relation reads the parent key off the child row.
                match relation.via.as_ref() {
                    Some(via) => {
                        crate::ident::push_table_name(&mut $ctx.sql, &via.table, $quote);
                        $ctx.sql.push_str(" INNER JOIN ");
                        push_child_table(&mut $ctx.sql);
                        $ctx.sql.push_str(" ON ");
                        crate::ident::push_qualified_identifier(
                            &mut $ctx.sql,
                            child_table,
                            &relation.fk_db,
                            $quote,
                        );
                        $ctx.sql.push_str(" = ");
                        crate::ident::push_qualified_identifier(
                            &mut $ctx.sql,
                            via.table.as_str(),
                            &via.child_column,
                            $quote,
                        );
                        $ctx.sql.push_str(" WHERE ");
                        crate::ident::push_qualified_identifier(
                            &mut $ctx.sql,
                            via.table.as_str(),
                            &via.parent_column,
                            $quote,
                        );
                    }
                    None => {
                        push_child_table(&mut $ctx.sql);
                        $ctx.sql.push_str(" WHERE ");
                        crate::ident::push_qualified_identifier(
                            &mut $ctx.sql,
                            child_table,
                            &relation.fk_db,
                            $quote,
                        );
                    }
                }
                $ctx.sql.push_str(" = ");
                crate::ident::push_qualified_identifier(
                    &mut $ctx.sql,
                    &relation.parent_table,
                    &relation.pk_db,
                    $quote,
                );
                for (parent_column, child_column) in &relation.additional_key_columns {
                    $ctx.sql.push_str(" AND ");
                    crate::ident::push_qualified_identifier(&mut $ctx.sql, child_table, child_column, $quote);
                    $ctx.sql.push_str(" = ");
                    crate::ident::push_qualified_identifier(&mut $ctx.sql, &relation.parent_table, parent_column, $quote);
                }
                $ctx.sql.push_str(" AND ");
                if matches!(*op, nautilus_core::expr::RelationFilterOp::Every) {
                    $ctx.sql.push_str("NOT COALESCE(");
                    $render_expr($ctx, relation.filter.as_mut());
                    $ctx.sql.push_str(", FALSE)");
                } else {
                    $render_expr($ctx, relation.filter.as_mut());
                }
                $ctx.sql.push(')');
            }
            nautilus_core::Expr::ScalarSubquery(subquery) => {
                $ctx.sql.push('(');
                $render_select_body($ctx, subquery.as_mut());
                $ctx.sql.push(')');
            }
            nautilus_core::Expr::IsNull(inner) => {
                $ctx.sql.push('(');
                $render_expr($ctx, inner.as_mut());
                $ctx.sql.push_str(" IS NULL)");
            }
            nautilus_core::Expr::IsNotNull(inner) => {
                $ctx.sql.push('(');
                $render_expr($ctx, inner.as_mut());
                $ctx.sql.push_str(" IS NOT NULL)");
            }
            nautilus_core::Expr::Literal(s) => {
                $push_literal(&mut $ctx.sql, s.as_str());
            }
            nautilus_core::Expr::List(exprs) => {
                for (i, e) in exprs.iter_mut().enumerate() {
                    if i > 0 {
                        $ctx.sql.push_str(", ");
                    }
                    $render_expr($ctx, e);
                }
            }
            nautilus_core::Expr::CaseWhen { condition, then } => {
                $ctx.sql.push_str("CASE WHEN ");
                $render_expr($ctx, condition.as_mut());
                $ctx.sql.push_str(" THEN ");
                $render_expr($ctx, then.as_mut());
                $ctx.sql.push_str(" ELSE NULL END");
            }
            nautilus_core::Expr::Case { operand, branches } => {
                $ctx.sql.push_str("CASE ");
                $render_expr($ctx, operand.as_mut());
                for (when, then) in branches.iter_mut() {
                    $ctx.sql.push_str(" WHEN ");
                    $render_expr($ctx, when);
                    $ctx.sql.push_str(" THEN ");
                    $render_expr($ctx, then);
                }
                $ctx.sql.push_str(" END");
            }
            nautilus_core::Expr::Integer(value) => {
                let _ = std::fmt::Write::write_fmt(&mut $ctx.sql, format_args!("{value}"));
            }
            nautilus_core::Expr::Star => {
                $ctx.sql.push('*');
            }
            $($specific)*
        }
    };
}

pub(crate) use render_expr_common_mut;
