//! Shared integration-style tests for the three SQL dialect renderers.

use nautilus_core::{
    ColumnMarker, ColumnRef, Delete, Expr, Insert, InsertValue, OnConflict, OrderDir,
    PartitionWindow, Select, SelectItem, Update, Value,
};
use nautilus_dialect::{Dialect, MysqlDialect, PostgresDialect, SqliteDialect};

struct Harness {
    name: &'static str,
    dialect: Box<dyn Dialect>,
    /// Quote a SQL identifier in this dialect's style.
    q: fn(&str) -> String,
    /// Return the placeholder string for the Nth (1-based) bound parameter.
    p: fn(usize) -> String,
}

impl Harness {
    fn pg() -> Self {
        Self {
            name: "postgres",
            dialect: Box::new(PostgresDialect),
            q: dq,
            p: pg_param,
        }
    }

    fn mysql() -> Self {
        Self {
            name: "mysql",
            dialect: Box::new(MysqlDialect),
            q: bq,
            p: qm_param,
        }
    }

    fn sqlite() -> Self {
        Self {
            name: "sqlite",
            dialect: Box::new(SqliteDialect),
            q: dq,
            p: qm_param,
        }
    }
}

fn all_harnesses() -> [Harness; 3] {
    [Harness::pg(), Harness::mysql(), Harness::sqlite()]
}

fn returning_harnesses() -> [Harness; 2] {
    [Harness::pg(), Harness::sqlite()]
}

fn dq(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

fn bq(s: &str) -> String {
    format!("`{}`", s.replace('`', "``"))
}

fn pg_param(n: usize) -> String {
    format!("${n}")
}

fn qm_param(_n: usize) -> String {
    "?".to_string()
}

fn check_select_star(h: &Harness) {
    let select = Select::from_table("users").build().unwrap();
    let sql = h.dialect.render_select(&select).unwrap();
    assert_eq!(
        sql.text,
        format!("SELECT * FROM {}", (h.q)("users")),
        "[{}]",
        h.name
    );
    assert!(sql.params.is_empty(), "[{}]", h.name);
}

fn check_select_columns(h: &Harness) {
    let q = h.q;
    let select = Select::from_table("users")
        .item(SelectItem::from(ColumnMarker::new("users", "id")))
        .item(SelectItem::from(ColumnMarker::new("users", "email")))
        .build()
        .unwrap();
    let sql = h.dialect.render_select(&select).unwrap();
    assert_eq!(
        sql.text,
        format!(
            "SELECT {}.{} AS {}, {}.{} AS {} FROM {}",
            q("users"),
            q("id"),
            q("users__id"),
            q("users"),
            q("email"),
            q("users__email"),
            q("users"),
        ),
        "[{}]",
        h.name
    );
    assert!(sql.params.is_empty(), "[{}]", h.name);
}

fn check_where_clause(h: &Harness) {
    let filter = Expr::column("age").ge(Expr::param(Value::I64(18)));
    let select = Select::from_table("users").filter(filter).build().unwrap();
    let sql = h.dialect.render_select(&select).unwrap();
    assert_eq!(
        sql.text,
        format!(
            "SELECT * FROM {} WHERE ({} >= {})",
            (h.q)("users"),
            (h.q)("age"),
            (h.p)(1),
        ),
        "[{}]",
        h.name
    );
    assert_eq!(sql.params, vec![Value::I64(18)], "[{}]", h.name);
}

fn check_complex_where(h: &Harness) {
    let q = h.q;
    let filter = Expr::column("age")
        .ge(Expr::param(Value::I64(18)))
        .and(Expr::column("email").like(Expr::param(Value::String("%@gmail.com".to_string()))));
    let select = Select::from_table("users")
        .items(vec![
            SelectItem::from(ColumnMarker::new("users", "id")),
            SelectItem::from(ColumnMarker::new("users", "email")),
        ])
        .filter(filter)
        .build()
        .unwrap();
    let sql = h.dialect.render_select(&select).unwrap();
    assert_eq!(
        sql.text,
        format!(
            "SELECT {}.{} AS {}, {}.{} AS {} FROM {} WHERE (({} >= {}) AND ({} LIKE {}))",
            q("users"),
            q("id"),
            q("users__id"),
            q("users"),
            q("email"),
            q("users__email"),
            q("users"),
            q("age"),
            (h.p)(1),
            q("email"),
            (h.p)(2),
        ),
        "[{}]",
        h.name
    );
    assert_eq!(
        sql.params,
        vec![Value::I64(18), Value::String("%@gmail.com".to_string())],
        "[{}]",
        h.name,
    );
}

/// A case-insensitive filter folds both operands with `LOWER`; a folded list
/// stays an `IN` list on PostgreSQL too, since its items are not bare values.
fn check_case_insensitive_where(h: &Harness) {
    let q = h.q;
    let names: Vec<Expr> = (0..10)
        .map(|n| Expr::lower(Expr::param(Value::String(format!("N{n}")))))
        .collect();
    let filter = Expr::lower(Expr::qualified_column("users", "email"))
        .like_escape(Expr::lower(Expr::param(Value::String(
            r"%50\%%".to_string(),
        ))))
        .and(Expr::lower(Expr::qualified_column("users", "name")).in_list(names));
    let select = Select::from_table("users").filter(filter).build().unwrap();
    let sql = h.dialect.render_select(&select).unwrap();
    let escape = if h.name == "mysql" { "X'5C'" } else { r"'\'" };
    let list: Vec<String> = (2..12).map(|n| format!("LOWER({})", (h.p)(n))).collect();
    assert_eq!(
        sql.text,
        format!(
            "SELECT * FROM {users} WHERE ((LOWER({users}.{email}) LIKE LOWER({p1}) ESCAPE {escape}) \
             AND (LOWER({users}.{name}) IN ({list})))",
            users = q("users"),
            email = q("email"),
            name = q("name"),
            p1 = (h.p)(1),
            list = list.join(", "),
        ),
        "[{}]",
        h.name
    );
    assert_eq!(sql.params.len(), 11, "[{}]", h.name);
}

fn check_owned_select_matches_borrowed(h: &Harness) {
    let select =
        Select::from_table("users")
            .item(SelectItem::from(ColumnMarker::new("users", "id")))
            .filter(Expr::column("age").ge(Expr::param(Value::I64(18))).and(
                Expr::column("email").like(Expr::param(Value::String("%@gmail.com".to_string()))),
            ))
            .order_by(ColumnRef::qualified("users", "id"), OrderDir::Desc)
            .build()
            .unwrap();

    let expected = h.dialect.render_select(&select).unwrap();
    let actual = h.dialect.render_select_owned(select).unwrap();
    assert_eq!(actual, expected, "[{}]", h.name);
}

fn check_owned_insert_matches_borrowed(h: &Harness) {
    let insert = Insert::into_table("users")
        .columns(vec![
            ColumnMarker::new("users", "email"),
            ColumnMarker::new("users", "name"),
        ])
        .values(vec![
            Value::String("alice@example.com".to_string()),
            Value::String("Alice".to_string()),
        ])
        .values(vec![
            Value::String("bob@example.com".to_string()),
            Value::String("Bob".to_string()),
        ])
        .returning(vec![ColumnMarker::new("users", "id")])
        .build()
        .unwrap();

    let expected = h.dialect.render_insert(&insert).unwrap();
    let actual = h.dialect.render_insert_owned(insert).unwrap();
    assert_eq!(actual, expected, "[{}]", h.name);
}

fn check_owned_update_matches_borrowed(h: &Harness) {
    let update = Update::table("users")
        .set(
            ColumnMarker::new("users", "email"),
            Value::String("new@example.com".to_string()),
        )
        .set(ColumnMarker::new("users", "name"), Value::Null)
        .filter(Expr::column("id").eq(Expr::param(Value::I64(7))))
        .returning(vec![ColumnMarker::new("users", "id")])
        .build()
        .unwrap();

    let expected = h.dialect.render_update(&update).unwrap();
    let actual = h.dialect.render_update_owned(update).unwrap();
    assert_eq!(actual, expected, "[{}]", h.name);
}

fn check_owned_delete_matches_borrowed(h: &Harness) {
    let delete = Delete::from_table("users")
        .filter(
            Expr::column("id")
                .eq(Expr::param(Value::I64(7)))
                .and(Expr::column("active").eq(Expr::param(Value::Bool(true)))),
        )
        .returning(vec![ColumnMarker::new("users", "id")])
        .build()
        .unwrap();

    let expected = h.dialect.render_delete(&delete).unwrap();
    let actual = h.dialect.render_delete_owned(delete).unwrap();
    assert_eq!(actual, expected, "[{}]", h.name);
}

fn check_order_by(h: &Harness) {
    let select = Select::from_table("users")
        .order_by(ColumnRef::new("id"), OrderDir::Desc)
        .order_by(ColumnRef::new("email"), OrderDir::Asc)
        .build()
        .unwrap();
    let sql = h.dialect.render_select(&select).unwrap();
    assert_eq!(
        sql.text,
        format!(
            "SELECT * FROM {} ORDER BY {} DESC, {} ASC",
            (h.q)("users"),
            (h.q)("id"),
            (h.q)("email"),
        ),
        "[{}]",
        h.name
    );
    assert!(sql.params.is_empty(), "[{}]", h.name);
}

fn check_label_rank_orders_by_position(h: &Harness) {
    let q = h.q;
    let column = || Expr::qualified_column("items", "size");
    let labels = ["S", r"m\'"];
    let select = Select::from_table("items")
        .computed(
            Expr::label_at(
                Expr::function_call("MIN", vec![Expr::label_rank(column(), &labels)]),
                &labels,
            ),
            "smallest",
        )
        .order_by_expr(Expr::label_rank(column(), &labels), OrderDir::Desc)
        .build()
        .unwrap();
    let sql = h.dialect.render_select(&select).unwrap();
    let label = if h.name == "mysql" {
        "_utf8mb4 X'6D5C27'"
    } else {
        r"'m\'''"
    };
    let rank = format!(
        "CASE {}.{} WHEN 'S' THEN 0 WHEN {label} THEN 1 END",
        q("items"),
        q("size")
    );
    assert_eq!(
        sql.text,
        format!(
            "SELECT (CASE MIN({rank}) WHEN 0 THEN 'S' WHEN 1 THEN {label} END) AS {} FROM {} ORDER BY {rank} DESC",
            q("smallest"),
            q("items"),
        ),
        "[{}]",
        h.name
    );
    assert!(sql.params.is_empty(), "[{}]", h.name);
}

fn check_qualified_order_by_without_projection_alias(h: &Harness) {
    let q = h.q;
    let select = Select::from_table("users")
        .computed(Expr::function_call("COUNT", vec![Expr::star()]), "total")
        .order_by(ColumnRef::qualified("users", "id"), OrderDir::Asc)
        .build()
        .unwrap();
    let sql = h.dialect.render_select(&select).unwrap();
    assert_eq!(
        sql.text,
        format!(
            "SELECT (COUNT(*)) AS {} FROM {} ORDER BY {}.{} ASC",
            q("total"),
            q("users"),
            q("users"),
            q("id"),
        ),
        "[{}]",
        h.name
    );
    assert!(sql.params.is_empty(), "[{}]", h.name);
}

fn check_mixed_order_by_preserves_sequence(h: &Harness) {
    let q = h.q;
    let select = Select::from_table("metrics")
        .items(vec![
            SelectItem::from(ColumnMarker::new("metrics", "bucket")),
            SelectItem::from(ColumnMarker::new("metrics", "label")),
        ])
        .computed(
            Expr::function_call("SUM", vec![Expr::qualified_column("metrics", "points")]),
            "total_points",
        )
        .group_by(vec![
            ColumnMarker::new("metrics", "bucket"),
            ColumnMarker::new("metrics", "label"),
        ])
        .order_by(ColumnRef::qualified("metrics", "bucket"), OrderDir::Asc)
        .order_by_expr(
            Expr::function_call("SUM", vec![Expr::qualified_column("metrics", "points")]),
            OrderDir::Desc,
        )
        .order_by(ColumnRef::qualified("metrics", "label"), OrderDir::Asc)
        .build()
        .unwrap();
    let sql = h.dialect.render_select(&select).unwrap();
    assert_eq!(
        sql.text,
        format!(
            "SELECT {}.{} AS {}, {}.{} AS {}, (SUM({}.{})) AS {} FROM {} GROUP BY {}.{}, {}.{} ORDER BY {}.{} ASC, SUM({}.{}) DESC, {}.{} ASC",
            q("metrics"),
            q("bucket"),
            q("metrics__bucket"),
            q("metrics"),
            q("label"),
            q("metrics__label"),
            q("metrics"),
            q("points"),
            q("total_points"),
            q("metrics"),
            q("metrics"),
            q("bucket"),
            q("metrics"),
            q("label"),
            q("metrics"),
            q("bucket"),
            q("metrics"),
            q("points"),
            q("metrics"),
            q("label"),
        ),
        "[{}]",
        h.name
    );
    assert!(sql.params.is_empty(), "[{}]", h.name);
}

fn check_take_and_skip(h: &Harness) {
    let select = Select::from_table("users")
        .take(10)
        .skip(20)
        .build()
        .unwrap();
    let sql = h.dialect.render_select(&select).unwrap();
    assert_eq!(
        sql.text,
        format!(
            "SELECT * FROM {} LIMIT 10 OFFSET {}",
            (h.q)("users"),
            (h.p)(1)
        ),
        "[{}]",
        h.name
    );
    assert_eq!(sql.params, vec![Value::I64(20)], "[{}]", h.name);
}

/// Only PostgreSQL keeps a generic plan for a prepared statement, so only it
/// writes a deep offset into the text and runs that page unnamed.
fn check_only_postgres_writes_a_deep_offset_in(h: &Harness) {
    let page = |skip| {
        let select = Select::from_table("users")
            .take(10)
            .skip(skip)
            .build()
            .unwrap();
        h.dialect.render_select(&select).unwrap()
    };

    for skip in [0, 1_000] {
        let sql = page(skip);
        assert_eq!(
            sql.text,
            format!(
                "SELECT * FROM {} LIMIT 10 OFFSET {}",
                (h.q)("users"),
                (h.p)(1)
            ),
            "[{}]",
            h.name
        );
        assert_eq!(
            sql.params,
            vec![Value::I64(i64::from(skip))],
            "[{}]",
            h.name
        );
        assert!(sql.persistent, "[{}]", h.name);
        assert!(h.dialect.binds_offset(skip), "[{}]", h.name);
    }

    let deep = page(1_001);
    if h.name == "postgres" {
        assert_eq!(deep.text, r#"SELECT * FROM "users" LIMIT 10 OFFSET 1001"#);
        assert!(deep.params.is_empty());
        assert!(!deep.persistent);
        assert!(!h.dialect.binds_offset(1_001));
    } else {
        assert_eq!(deep.params, vec![Value::I64(1_001)], "[{}]", h.name);
        assert!(deep.persistent, "[{}]", h.name);
        assert!(h.dialect.binds_offset(u32::MAX), "[{}]", h.name);
    }

    let limited = Select::from_table("users").take(10).build().unwrap();
    let sql = h.dialect.render_select(&limited).unwrap();
    assert!(sql.params.is_empty(), "[{}]", h.name);
    assert!(sql.persistent, "[{}] a LIMIT alone is a literal", h.name);
}

fn check_offset_is_bound_after_the_filter_in_a_nested_select(h: &Harness) {
    let q = h.q;
    let p = h.p;
    let inner = Select::from_table("posts")
        .item(SelectItem::from(ColumnMarker::new("posts", "author_id")))
        .filter(Expr::qualified_column("posts", "published").eq(Expr::param(Value::Bool(true))))
        .order_by(ColumnRef::qualified("posts", "id"), OrderDir::Asc)
        .skip(40)
        .build()
        .unwrap();
    let select = Select::from_table("users")
        .filter(
            Expr::qualified_column("users", "active")
                .eq(Expr::param(Value::Bool(true)))
                .and(Expr::exists(inner)),
        )
        .take(5)
        .skip(10)
        .build()
        .unwrap();
    let sql = h.dialect.render_select(&select).unwrap();
    let inner_limit = match h.name {
        "mysql" => " LIMIT 18446744073709551615",
        "sqlite" => " LIMIT -1",
        _ => "",
    };
    assert_eq!(
        sql.text,
        format!(
            "SELECT * FROM {} WHERE (({}.{} = {}) AND EXISTS (SELECT {}.{} AS {} FROM {} WHERE ({}.{} = {}) ORDER BY {}.{} ASC{} OFFSET {})) LIMIT 5 OFFSET {}",
            q("users"),
            q("users"),
            q("active"),
            p(1),
            q("posts"),
            q("author_id"),
            q("posts__author_id"),
            q("posts"),
            q("posts"),
            q("published"),
            p(2),
            q("posts"),
            q("id"),
            inner_limit,
            p(3),
            p(4),
        ),
        "[{}]",
        h.name
    );
    assert_eq!(
        sql.params,
        vec![
            Value::Bool(true),
            Value::Bool(true),
            Value::I64(40),
            Value::I64(10)
        ],
        "[{}]",
        h.name
    );
}

fn check_partition_window_take_and_skip(h: &Harness) {
    let q = h.q;
    let p = h.p;
    let select = Select::from_table("comments")
        .items(vec![
            SelectItem::from(ColumnMarker::new("comments", "id")),
            SelectItem::from(ColumnMarker::new("comments", "post_id")),
        ])
        .filter(
            Expr::qualified_column("comments", "post_id").in_list(vec![Expr::param(Value::I64(1))]),
        )
        .order_by(ColumnRef::new("created_at"), OrderDir::Desc)
        .partition_window(
            PartitionWindow::new(vec![ColumnRef::qualified("comments", "post_id")])
                .skip(2)
                .take(3),
        )
        .build()
        .unwrap();
    let sql = h.dialect.render_select(&select).unwrap();
    assert_eq!(
        sql.text,
        format!(
            "SELECT {}, {} FROM (SELECT {}.{} AS {}, {}.{} AS {}, ROW_NUMBER() OVER (PARTITION BY {}.{} ORDER BY {} DESC) AS {} FROM {} WHERE ({}.{} IN ({}))) AS {} WHERE {} > 2 AND {} <= 5 ORDER BY {} ASC",
            q("comments__id"),
            q("comments__post_id"),
            q("comments"),
            q("id"),
            q("comments__id"),
            q("comments"),
            q("post_id"),
            q("comments__post_id"),
            q("comments"),
            q("post_id"),
            q("created_at"),
            q("__nautilus_rn"),
            q("comments"),
            q("comments"),
            q("post_id"),
            p(1),
            q("__nautilus_win"),
            q("__nautilus_rn"),
            q("__nautilus_rn"),
            q("__nautilus_rn"),
        ),
        "[{}]",
        h.name
    );
    assert_eq!(sql.params, vec![Value::I64(1)], "[{}]", h.name);
}

fn check_partition_window_skip_only(h: &Harness) {
    let q = h.q;
    let select = Select::from_table("comments")
        .item(SelectItem::from(ColumnMarker::new("comments", "id")))
        .partition_window(
            PartitionWindow::new(vec![ColumnRef::qualified("comments", "post_id")]).skip(4),
        )
        .build()
        .unwrap();
    let sql = h.dialect.render_select(&select).unwrap();
    assert_eq!(
        sql.text,
        format!(
            "SELECT {} FROM (SELECT {}.{} AS {}, ROW_NUMBER() OVER (PARTITION BY {}.{}) AS {} FROM {}) AS {} WHERE {} > 4 ORDER BY {} ASC",
            q("comments__id"),
            q("comments"),
            q("id"),
            q("comments__id"),
            q("comments"),
            q("post_id"),
            q("__nautilus_rn"),
            q("comments"),
            q("__nautilus_win"),
            q("__nautilus_rn"),
            q("__nautilus_rn"),
        ),
        "[{}]",
        h.name
    );
    assert!(sql.params.is_empty(), "[{}]", h.name);
}

fn check_partition_window_ignores_statement_limit(h: &Harness) {
    let select = Select::from_table("comments")
        .item(SelectItem::from(ColumnMarker::new("comments", "id")))
        .take(10)
        .skip(20)
        .partition_window(
            PartitionWindow::new(vec![ColumnRef::qualified("comments", "post_id")]).take(1),
        )
        .build()
        .unwrap();
    let sql = h.dialect.render_select(&select).unwrap();
    assert!(
        !sql.text.contains("LIMIT") && !sql.text.contains("OFFSET"),
        "[{}] windowed select must not emit statement-level LIMIT/OFFSET: {}",
        h.name,
        sql.text
    );
}

fn check_not_operator(h: &Harness) {
    let filter = !Expr::column("deleted").eq(Expr::param(Value::Bool(true)));
    let select = Select::from_table("users").filter(filter).build().unwrap();
    let sql = h.dialect.render_select(&select).unwrap();
    assert_eq!(
        sql.text,
        format!(
            "SELECT * FROM {} WHERE NOT (({} = {}))",
            (h.q)("users"),
            (h.q)("deleted"),
            (h.p)(1),
        ),
        "[{}]",
        h.name
    );
    assert_eq!(sql.params, vec![Value::Bool(true)], "[{}]", h.name);
}

fn check_all_features(h: &Harness) {
    let q = h.q;
    let filter = Expr::column("age")
        .ge(Expr::param(Value::I64(21)))
        .and(Expr::column("active").eq(Expr::param(Value::Bool(true))));
    let select = Select::from_table("users")
        .items(vec![
            SelectItem::from(ColumnMarker::new("users", "id")),
            SelectItem::from(ColumnMarker::new("users", "name")),
            SelectItem::from(ColumnMarker::new("users", "email")),
        ])
        .filter(filter)
        .order_by(ColumnRef::new("name"), OrderDir::Asc)
        .take(50)
        .skip(100)
        .build()
        .unwrap();
    let sql = h.dialect.render_select(&select).unwrap();
    assert_eq!(
        sql.text,
        format!(
            "SELECT {}.{} AS {}, {}.{} AS {}, {}.{} AS {} FROM {} WHERE (({} >= {}) AND ({} = {})) ORDER BY {} ASC LIMIT 50 OFFSET {}",
            q("users"),
            q("id"),
            q("users__id"),
            q("users"),
            q("name"),
            q("users__name"),
            q("users"),
            q("email"),
            q("users__email"),
            q("users"),
            q("age"),
            (h.p)(1),
            q("active"),
            (h.p)(2),
            q("name"),
            (h.p)(3),
        ),
        "[{}]",
        h.name
    );
    assert_eq!(
        sql.params,
        vec![Value::I64(21), Value::Bool(true), Value::I64(100)],
        "[{}]",
        h.name
    );
}

fn check_multiple_operators(h: &Harness) {
    let filter = Expr::column("price")
        .gt(Expr::param(Value::F64(10.0)))
        .and(Expr::column("price").lt(Expr::param(Value::F64(100.0))));
    let select = Select::from_table("products")
        .filter(filter)
        .build()
        .unwrap();
    let sql = h.dialect.render_select(&select).unwrap();
    assert_eq!(
        sql.text,
        format!(
            "SELECT * FROM {} WHERE (({} > {}) AND ({} < {}))",
            (h.q)("products"),
            (h.q)("price"),
            (h.p)(1),
            (h.q)("price"),
            (h.p)(2),
        ),
        "[{}]",
        h.name
    );
    assert_eq!(
        sql.params,
        vec![Value::F64(10.0), Value::F64(100.0)],
        "[{}]",
        h.name
    );
}

fn check_in_operator(h: &Harness) {
    let expr = Expr::column("status").in_list(vec![
        Expr::param(Value::String("active".to_string())),
        Expr::param(Value::String("pending".to_string())),
        Expr::param(Value::String("approved".to_string())),
    ]);
    let select = Select::from_table("users").filter(expr).build().unwrap();
    let sql = h.dialect.render_select(&select).unwrap();
    assert_eq!(
        sql.text,
        format!(
            "SELECT * FROM {} WHERE ({} IN ({}, {}, {}))",
            (h.q)("users"),
            (h.q)("status"),
            (h.p)(1),
            (h.p)(2),
            (h.p)(3),
        ),
        "[{}]",
        h.name
    );
    assert_eq!(sql.params.len(), 3, "[{}]", h.name);
    assert_eq!(sql.params[0], Value::String("active".to_string()));
    assert_eq!(sql.params[1], Value::String("pending".to_string()));
    assert_eq!(sql.params[2], Value::String("approved".to_string()));
}

fn check_not_in_operator(h: &Harness) {
    let expr = Expr::column("role").not_in_list(vec![
        Expr::param(Value::String("admin".to_string())),
        Expr::param(Value::String("superuser".to_string())),
    ]);
    let select = Select::from_table("users").filter(expr).build().unwrap();
    let sql = h.dialect.render_select(&select).unwrap();
    assert_eq!(
        sql.text,
        format!(
            "SELECT * FROM {} WHERE ({} NOT IN ({}, {}))",
            (h.q)("users"),
            (h.q)("role"),
            (h.p)(1),
            (h.p)(2),
        ),
        "[{}]",
        h.name
    );
    assert_eq!(sql.params.len(), 2, "[{}]", h.name);
    assert_eq!(sql.params[0], Value::String("admin".to_string()));
    assert_eq!(sql.params[1], Value::String("superuser".to_string()));
}

fn check_in_operator_integers(h: &Harness) {
    let expr = Expr::column("id").in_list(vec![
        Expr::param(Value::I64(1)),
        Expr::param(Value::I64(2)),
        Expr::param(Value::I64(5)),
    ]);
    let select = Select::from_table("users").filter(expr).build().unwrap();
    let sql = h.dialect.render_select(&select).unwrap();
    assert_eq!(
        sql.text,
        format!(
            "SELECT * FROM {} WHERE ({} IN ({}, {}, {}))",
            (h.q)("users"),
            (h.q)("id"),
            (h.p)(1),
            (h.p)(2),
            (h.p)(3),
        ),
        "[{}]",
        h.name
    );
    assert_eq!(sql.params.len(), 3, "[{}]", h.name);
    assert_eq!(sql.params[0], Value::I64(1));
    assert_eq!(sql.params[1], Value::I64(2));
    assert_eq!(sql.params[2], Value::I64(5));
}

fn check_insert_single_row(h: &Harness) {
    let insert = Insert::into_table("users")
        .column(ColumnMarker::new("users", "email"))
        .values(vec![Value::String("alice@example.com".to_string())])
        .build()
        .unwrap();
    let sql = h.dialect.render_insert(&insert).unwrap();
    assert_eq!(
        sql.text,
        format!(
            "INSERT INTO {} ({}) VALUES ({})",
            (h.q)("users"),
            (h.q)("email"),
            (h.p)(1),
        ),
        "[{}]",
        h.name
    );
    assert_eq!(
        sql.params,
        vec![Value::String("alice@example.com".to_string())],
        "[{}]",
        h.name
    );
}

fn check_insert_multi_column(h: &Harness) {
    let insert = Insert::into_table("users")
        .columns(vec![
            ColumnMarker::new("users", "email"),
            ColumnMarker::new("users", "name"),
        ])
        .values(vec![
            Value::String("alice@example.com".to_string()),
            Value::String("Alice".to_string()),
        ])
        .build()
        .unwrap();
    let sql = h.dialect.render_insert(&insert).unwrap();
    assert_eq!(
        sql.text,
        format!(
            "INSERT INTO {} ({}, {}) VALUES ({}, {})",
            (h.q)("users"),
            (h.q)("email"),
            (h.q)("name"),
            (h.p)(1),
            (h.p)(2),
        ),
        "[{}]",
        h.name
    );
    assert_eq!(
        sql.params,
        vec![
            Value::String("alice@example.com".to_string()),
            Value::String("Alice".to_string()),
        ],
        "[{}]",
        h.name,
    );
}

fn check_insert_batch(h: &Harness) {
    let insert = Insert::into_table("users")
        .column(ColumnMarker::new("users", "email"))
        .values(vec![Value::String("alice@example.com".to_string())])
        .values(vec![Value::String("bob@example.com".to_string())])
        .values(vec![Value::String("charlie@example.com".to_string())])
        .build()
        .unwrap();
    let sql = h.dialect.render_insert(&insert).unwrap();
    assert_eq!(
        sql.text,
        format!(
            "INSERT INTO {} ({}) VALUES ({}), ({}), ({})",
            (h.q)("users"),
            (h.q)("email"),
            (h.p)(1),
            (h.p)(2),
            (h.p)(3),
        ),
        "[{}]",
        h.name
    );
    assert_eq!(
        sql.params,
        vec![
            Value::String("alice@example.com".to_string()),
            Value::String("bob@example.com".to_string()),
            Value::String("charlie@example.com".to_string()),
        ],
        "[{}]",
        h.name,
    );
}

fn check_insert_null_value(h: &Harness) {
    let insert = Insert::into_table("users")
        .columns(vec![
            ColumnMarker::new("users", "email"),
            ColumnMarker::new("users", "name"),
        ])
        .values(vec![
            Value::String("alice@example.com".to_string()),
            Value::Null,
        ])
        .build()
        .unwrap();
    let sql = h.dialect.render_insert(&insert).unwrap();
    assert_eq!(
        sql.text,
        format!(
            "INSERT INTO {} ({}, {}) VALUES ({}, NULL)",
            (h.q)("users"),
            (h.q)("email"),
            (h.q)("name"),
            (h.p)(1),
        ),
        "[{}]",
        h.name
    );
    assert_eq!(
        sql.params,
        vec![Value::String("alice@example.com".to_string())],
        "[{}]",
        h.name
    );
}

fn check_insert_with_returning(h: &Harness) {
    let insert = Insert::into_table("users")
        .column(ColumnMarker::new("users", "email"))
        .values(vec![Value::String("alice@example.com".to_string())])
        .returning(vec![
            ColumnMarker::new("users", "id"),
            ColumnMarker::new("users", "email"),
        ])
        .build()
        .unwrap();
    let sql = h.dialect.render_insert(&insert).unwrap();
    let q = h.q;
    assert_eq!(
        sql.text,
        format!(
            "INSERT INTO {} ({}) VALUES ({}) RETURNING {}.{} AS {}, {}.{} AS {}",
            q("users"),
            q("email"),
            (h.p)(1),
            q("users"),
            q("id"),
            q("users__id"),
            q("users"),
            q("email"),
            q("users__email"),
        ),
        "[{}]",
        h.name
    );
    assert_eq!(
        sql.params,
        vec![Value::String("alice@example.com".to_string())],
        "[{}]",
        h.name
    );
}

fn check_insert_batch_with_returning(h: &Harness) {
    let insert = Insert::into_table("users")
        .column(ColumnMarker::new("users", "email"))
        .values(vec![Value::String("alice@example.com".to_string())])
        .values(vec![Value::String("bob@example.com".to_string())])
        .returning(vec![
            ColumnMarker::new("users", "id"),
            ColumnMarker::new("users", "email"),
        ])
        .build()
        .unwrap();
    let sql = h.dialect.render_insert(&insert).unwrap();
    let q = h.q;
    assert_eq!(
        sql.text,
        format!(
            "INSERT INTO {} ({}) VALUES ({}), ({}) RETURNING {}.{} AS {}, {}.{} AS {}",
            q("users"),
            q("email"),
            (h.p)(1),
            (h.p)(2),
            q("users"),
            q("id"),
            q("users__id"),
            q("users"),
            q("email"),
            q("users__email"),
        ),
        "[{}]",
        h.name
    );
    assert_eq!(
        sql.params,
        vec![
            Value::String("alice@example.com".to_string()),
            Value::String("bob@example.com".to_string()),
        ],
        "[{}]",
        h.name,
    );
}

fn check_update_simple(h: &Harness) {
    let update = Update::table("users")
        .set(
            ColumnMarker::new("users", "email"),
            Value::String("new@example.com".to_string()),
        )
        .build()
        .unwrap();
    let sql = h.dialect.render_update(&update).unwrap();
    assert_eq!(
        sql.text,
        format!(
            "UPDATE {} SET {} = {}",
            (h.q)("users"),
            (h.q)("email"),
            (h.p)(1)
        ),
        "[{}]",
        h.name
    );
    assert_eq!(
        sql.params,
        vec![Value::String("new@example.com".to_string())],
        "[{}]",
        h.name
    );
}

fn check_update_multi_set(h: &Harness) {
    let update = Update::table("users")
        .set(
            ColumnMarker::new("users", "email"),
            Value::String("new@example.com".to_string()),
        )
        .set(
            ColumnMarker::new("users", "name"),
            Value::String("Alice".to_string()),
        )
        .build()
        .unwrap();
    let sql = h.dialect.render_update(&update).unwrap();
    assert_eq!(
        sql.text,
        format!(
            "UPDATE {} SET {} = {}, {} = {}",
            (h.q)("users"),
            (h.q)("email"),
            (h.p)(1),
            (h.q)("name"),
            (h.p)(2),
        ),
        "[{}]",
        h.name
    );
    assert_eq!(
        sql.params,
        vec![
            Value::String("new@example.com".to_string()),
            Value::String("Alice".to_string()),
        ],
        "[{}]",
        h.name,
    );
}

fn check_update_with_where(h: &Harness) {
    let update = Update::table("users")
        .set(
            ColumnMarker::new("users", "email"),
            Value::String("new@example.com".to_string()),
        )
        .filter(Expr::column("id").eq(Expr::param(Value::I64(42))))
        .build()
        .unwrap();
    let sql = h.dialect.render_update(&update).unwrap();
    assert_eq!(
        sql.text,
        format!(
            "UPDATE {} SET {} = {} WHERE ({} = {})",
            (h.q)("users"),
            (h.q)("email"),
            (h.p)(1),
            (h.q)("id"),
            (h.p)(2),
        ),
        "[{}]",
        h.name
    );
    assert_eq!(
        sql.params,
        vec![Value::String("new@example.com".to_string()), Value::I64(42)],
        "[{}]",
        h.name,
    );
}

fn check_update_with_returning(h: &Harness) {
    let update = Update::table("users")
        .set(
            ColumnMarker::new("users", "email"),
            Value::String("new@example.com".to_string()),
        )
        .filter(Expr::column("id").eq(Expr::param(Value::I64(1))))
        .returning(vec![
            ColumnMarker::new("users", "id"),
            ColumnMarker::new("users", "email"),
        ])
        .build()
        .unwrap();
    let sql = h.dialect.render_update(&update).unwrap();
    let q = h.q;
    assert_eq!(
        sql.text,
        format!(
            "UPDATE {} SET {} = {} WHERE ({} = {}) RETURNING {}.{} AS {}, {}.{} AS {}",
            q("users"),
            q("email"),
            (h.p)(1),
            q("id"),
            (h.p)(2),
            q("users"),
            q("id"),
            q("users__id"),
            q("users"),
            q("email"),
            q("users__email"),
        ),
        "[{}]",
        h.name
    );
    assert_eq!(
        sql.params,
        vec![Value::String("new@example.com".to_string()), Value::I64(1)],
        "[{}]",
        h.name,
    );
}

fn check_update_null_value(h: &Harness) {
    let update = Update::table("users")
        .set(ColumnMarker::new("users", "name"), Value::Null)
        .filter(Expr::column("id").eq(Expr::param(Value::I64(1))))
        .build()
        .unwrap();
    let sql = h.dialect.render_update(&update).unwrap();
    assert_eq!(
        sql.text,
        format!(
            "UPDATE {} SET {} = NULL WHERE ({} = {})",
            (h.q)("users"),
            (h.q)("name"),
            (h.q)("id"),
            (h.p)(1),
        ),
        "[{}]",
        h.name
    );
    assert_eq!(sql.params, vec![Value::I64(1)], "[{}]", h.name);
}

fn check_delete_simple(h: &Harness) {
    let delete = Delete::from_table("users").build().unwrap();
    let sql = h.dialect.render_delete(&delete).unwrap();
    assert_eq!(
        sql.text,
        format!("DELETE FROM {}", (h.q)("users")),
        "[{}]",
        h.name
    );
    assert!(sql.params.is_empty(), "[{}]", h.name);
}

fn check_delete_with_where(h: &Harness) {
    let delete = Delete::from_table("users")
        .filter(Expr::column("id").eq(Expr::param(Value::I64(42))))
        .build()
        .unwrap();
    let sql = h.dialect.render_delete(&delete).unwrap();
    assert_eq!(
        sql.text,
        format!(
            "DELETE FROM {} WHERE ({} = {})",
            (h.q)("users"),
            (h.q)("id"),
            (h.p)(1),
        ),
        "[{}]",
        h.name
    );
    assert_eq!(sql.params, vec![Value::I64(42)], "[{}]", h.name);
}

fn check_delete_with_complex_where(h: &Harness) {
    let filter = Expr::column("id")
        .ge(Expr::param(Value::I64(10)))
        .and(Expr::column("active").eq(Expr::param(Value::Bool(false))));
    let delete = Delete::from_table("users").filter(filter).build().unwrap();
    let sql = h.dialect.render_delete(&delete).unwrap();
    assert_eq!(
        sql.text,
        format!(
            "DELETE FROM {} WHERE (({} >= {}) AND ({} = {}))",
            (h.q)("users"),
            (h.q)("id"),
            (h.p)(1),
            (h.q)("active"),
            (h.p)(2),
        ),
        "[{}]",
        h.name
    );
    assert_eq!(
        sql.params,
        vec![Value::I64(10), Value::Bool(false)],
        "[{}]",
        h.name
    );
}

fn check_delete_with_returning(h: &Harness) {
    let delete = Delete::from_table("users")
        .filter(Expr::column("id").eq(Expr::param(Value::I64(1))))
        .returning(vec![
            ColumnMarker::new("users", "id"),
            ColumnMarker::new("users", "email"),
        ])
        .build()
        .unwrap();
    let sql = h.dialect.render_delete(&delete).unwrap();
    let q = h.q;
    assert_eq!(
        sql.text,
        format!(
            "DELETE FROM {} WHERE ({} = {}) RETURNING {}.{} AS {}, {}.{} AS {}",
            q("users"),
            q("id"),
            (h.p)(1),
            q("users"),
            q("id"),
            q("users__id"),
            q("users"),
            q("email"),
            q("users__email"),
        ),
        "[{}]",
        h.name
    );
    assert_eq!(sql.params, vec![Value::I64(1)], "[{}]", h.name);
}

fn check_inner_join(h: &Harness) {
    let q = h.q;
    let on = Expr::qualified_column("users", "id").eq(Expr::qualified_column("posts", "user_id"));
    let select = Select::from_table("users")
        .item(SelectItem::from(ColumnMarker::new("users", "id")))
        .item(SelectItem::from(ColumnMarker::new("users", "email")))
        .inner_join(
            "posts",
            on,
            vec![
                SelectItem::from(ColumnMarker::new("posts", "id")),
                SelectItem::from(ColumnMarker::new("posts", "title")),
            ],
        )
        .build()
        .unwrap();
    let sql = h.dialect.render_select(&select).unwrap();
    assert_eq!(
        sql.text,
        format!(
            "SELECT {}.{} AS {}, {}.{} AS {}, {}.{} AS {}, {}.{} AS {} \
             FROM {} \
             INNER JOIN {} ON ({}.{} = {}.{})",
            q("users"),
            q("id"),
            q("users__id"),
            q("users"),
            q("email"),
            q("users__email"),
            q("posts"),
            q("id"),
            q("posts__id"),
            q("posts"),
            q("title"),
            q("posts__title"),
            q("users"),
            q("posts"),
            q("users"),
            q("id"),
            q("posts"),
            q("user_id"),
        ),
        "[{}]",
        h.name
    );
    assert!(sql.params.is_empty(), "[{}]", h.name);
}

fn check_left_join(h: &Harness) {
    let q = h.q;
    let on = Expr::qualified_column("users", "id").eq(Expr::qualified_column("posts", "user_id"));
    let select = Select::from_table("users")
        .item(SelectItem::from(ColumnMarker::new("users", "id")))
        .left_join(
            "posts",
            on,
            vec![SelectItem::from(ColumnMarker::new("posts", "title"))],
        )
        .build()
        .unwrap();
    let sql = h.dialect.render_select(&select).unwrap();
    assert_eq!(
        sql.text,
        format!(
            "SELECT {}.{} AS {}, {}.{} AS {} \
             FROM {} \
             LEFT JOIN {} ON ({}.{} = {}.{})",
            q("users"),
            q("id"),
            q("users__id"),
            q("posts"),
            q("title"),
            q("posts__title"),
            q("users"),
            q("posts"),
            q("users"),
            q("id"),
            q("posts"),
            q("user_id"),
        ),
        "[{}]",
        h.name
    );
    assert!(sql.params.is_empty(), "[{}]", h.name);
}

fn check_join_with_filter(h: &Harness) {
    let q = h.q;
    let on = Expr::qualified_column("users", "id").eq(Expr::qualified_column("posts", "user_id"));
    let filter = Expr::qualified_column("users", "id").eq(Expr::param(Value::I64(42)));
    let select = Select::from_table("users")
        .item(SelectItem::from(ColumnMarker::new("users", "id")))
        .inner_join(
            "posts",
            on,
            vec![SelectItem::from(ColumnMarker::new("posts", "title"))],
        )
        .filter(filter)
        .build()
        .unwrap();
    let sql = h.dialect.render_select(&select).unwrap();
    assert_eq!(
        sql.text,
        format!(
            "SELECT {}.{} AS {}, {}.{} AS {} \
             FROM {} \
             INNER JOIN {} ON ({}.{} = {}.{}) \
             WHERE ({}.{} = {})",
            q("users"),
            q("id"),
            q("users__id"),
            q("posts"),
            q("title"),
            q("posts__title"),
            q("users"),
            q("posts"),
            q("users"),
            q("id"),
            q("posts"),
            q("user_id"),
            q("users"),
            q("id"),
            (h.p)(1),
        ),
        "[{}]",
        h.name
    );
    assert_eq!(sql.params, vec![Value::I64(42)], "[{}]", h.name);
}

fn check_multiple_joins(h: &Harness) {
    let q = h.q;
    let select = Select::from_table("users")
        .item(SelectItem::from(ColumnMarker::new("users", "id")))
        .inner_join(
            "posts",
            Expr::qualified_column("users", "id").eq(Expr::qualified_column("posts", "user_id")),
            vec![SelectItem::from(ColumnMarker::new("posts", "title"))],
        )
        .left_join(
            "comments",
            Expr::qualified_column("posts", "id").eq(Expr::qualified_column("comments", "post_id")),
            vec![SelectItem::from(ColumnMarker::new("comments", "body"))],
        )
        .build()
        .unwrap();
    let sql = h.dialect.render_select(&select).unwrap();
    assert_eq!(
        sql.text,
        format!(
            "SELECT {}.{} AS {}, {}.{} AS {}, {}.{} AS {} \
             FROM {} \
             INNER JOIN {} ON ({}.{} = {}.{}) \
             LEFT JOIN {} ON ({}.{} = {}.{})",
            q("users"),
            q("id"),
            q("users__id"),
            q("posts"),
            q("title"),
            q("posts__title"),
            q("comments"),
            q("body"),
            q("comments__body"),
            q("users"),
            q("posts"),
            q("users"),
            q("id"),
            q("posts"),
            q("user_id"),
            q("comments"),
            q("posts"),
            q("id"),
            q("comments"),
            q("post_id"),
        ),
        "[{}]",
        h.name
    );
    assert!(sql.params.is_empty(), "[{}]", h.name);
}

fn check_join_with_order_and_take(h: &Harness) {
    let q = h.q;
    let on = Expr::qualified_column("users", "id").eq(Expr::qualified_column("posts", "user_id"));
    let select = Select::from_table("users")
        .item(SelectItem::from(ColumnMarker::new("users", "id")))
        .inner_join(
            "posts",
            on,
            vec![SelectItem::from(ColumnMarker::new("posts", "title"))],
        )
        .order_by(ColumnRef::qualified("users", "id"), OrderDir::Desc)
        .take(10)
        .build()
        .unwrap();
    let sql = h.dialect.render_select(&select).unwrap();
    assert_eq!(
        sql.text,
        format!(
            "SELECT {}.{} AS {}, {}.{} AS {} \
             FROM {} \
             INNER JOIN {} ON ({}.{} = {}.{}) \
             ORDER BY {}.{} DESC LIMIT 10",
            q("users"),
            q("id"),
            q("users__id"),
            q("posts"),
            q("title"),
            q("posts__title"),
            q("users"),
            q("posts"),
            q("users"),
            q("id"),
            q("posts"),
            q("user_id"),
            q("users"),
            q("id"),
        ),
        "[{}]",
        h.name
    );
    assert!(sql.params.is_empty(), "[{}]", h.name);
}

fn check_join_star_columns(h: &Harness) {
    let on = Expr::qualified_column("users", "id").eq(Expr::qualified_column("posts", "user_id"));
    let select = Select::from_table("users")
        .inner_join("posts", on, vec![])
        .build()
        .unwrap();
    let sql = h.dialect.render_select(&select).unwrap();
    let q = h.q;
    assert_eq!(
        sql.text,
        format!(
            "SELECT * FROM {} INNER JOIN {} ON ({}.{} = {}.{})",
            q("users"),
            q("posts"),
            q("users"),
            q("id"),
            q("posts"),
            q("user_id"),
        ),
        "[{}]",
        h.name
    );
    assert!(sql.params.is_empty(), "[{}]", h.name);
}

fn check_relation_predicate(h: &Harness) {
    let q = h.q;
    let filter = Expr::relation_some(
        "posts",
        "User",
        "Post",
        "user_id",
        "id",
        Expr::qualified_column("Post", "published").eq(Expr::param(Value::Bool(true))),
    );
    let select = Select::from_table("User").filter(filter).build().unwrap();
    let sql = h.dialect.render_select(&select).unwrap();
    assert_eq!(
        sql.text,
        format!(
            "SELECT * FROM {} WHERE EXISTS (SELECT * FROM {} WHERE {}.{} = {}.{} AND ({}.{} = {}))",
            q("User"),
            q("Post"),
            q("Post"),
            q("user_id"),
            q("User"),
            q("id"),
            q("Post"),
            q("published"),
            (h.p)(1),
        ),
        "[{}]",
        h.name
    );
}

fn check_relation_predicate_through_a_join_table(h: &Harness) {
    let q = h.q;
    let filter = Expr::relation_through(
        nautilus_core::RelationFilterOp::Some,
        "tags",
        "Post",
        "Tag",
        "id",
        "id",
        nautilus_core::RelationJoinTable {
            table: "_PostToTag".into(),
            parent_column: "A".to_string(),
            child_column: "B".to_string(),
        },
        Expr::qualified_column("Tag", "label").eq(Expr::param(Value::String("rust".to_string()))),
    );
    let select = Select::from_table("Post").filter(filter).build().unwrap();
    let sql = h.dialect.render_select(&select).unwrap();
    assert_eq!(
        sql.text,
        format!(
            "SELECT * FROM {} WHERE EXISTS (SELECT * FROM {} INNER JOIN {} ON {}.{} = {}.{} WHERE {}.{} = {}.{} AND ({}.{} = {}))",
            q("Post"),
            q("_PostToTag"),
            q("Tag"),
            q("Tag"),
            q("id"),
            q("_PostToTag"),
            q("B"),
            q("_PostToTag"),
            q("A"),
            q("Post"),
            q("id"),
            q("Tag"),
            q("label"),
            (h.p)(1),
        ),
        "[{}]",
        h.name
    );
}

/// On a self relation the child table is aliased, or the parent key would
/// read the child row's own; a nested self relation then has the alias as its
/// parent and reads its own table under its name.
fn check_relation_predicate_on_a_self_relation(h: &Harness) {
    let q = h.q;
    let filter = Expr::relation_some(
        "children",
        "Node",
        "Node",
        "parent_id",
        "id",
        Expr::qualified_column("Node", "label")
            .eq(Expr::param(Value::String("a".to_string())))
            .and(Expr::relation_some(
                "children",
                "Node",
                "Node",
                "parent_id",
                "id",
                Expr::qualified_column("Node", "id").eq(Expr::param(Value::I32(4))),
            )),
    );
    let select = Select::from_table("Node").filter(filter).build().unwrap();
    let sql = h.dialect.render_select(&select).unwrap();
    let alias = q("nautilus__related");
    let (node, parent_id, id) = (q("Node"), q("parent_id"), q("id"));
    assert_eq!(
        sql.text,
        format!(
            "SELECT * FROM {node} WHERE EXISTS (SELECT * FROM {node} AS {alias} \
             WHERE {alias}.{parent_id} = {node}.{id} AND (({alias}.{label} = {p1}) AND \
             EXISTS (SELECT * FROM {node} WHERE {node}.{parent_id} = {alias}.{id} \
             AND ({node}.{id} = {p2}))))",
            label = q("label"),
            p1 = (h.p)(1),
            p2 = (h.p)(2),
        ),
        "[{}]",
        h.name
    );

    let filter = Expr::relation_through(
        nautilus_core::RelationFilterOp::None,
        "related",
        "Post",
        "Post",
        "id",
        "id",
        nautilus_core::RelationJoinTable {
            table: "_RelatedPosts".into(),
            parent_column: "A".to_string(),
            child_column: "B".to_string(),
        },
        Expr::qualified_column("Post", "title").eq(Expr::param(Value::String("a".to_string()))),
    );
    let select = Select::from_table("Post").filter(filter).build().unwrap();
    let sql = h.dialect.render_select(&select).unwrap();
    let (post, links, id) = (q("Post"), q("_RelatedPosts"), q("id"));
    assert_eq!(
        sql.text,
        format!(
            "SELECT * FROM {post} WHERE NOT EXISTS (SELECT * FROM {links} INNER JOIN {post} AS {alias} \
             ON {alias}.{id} = {links}.{b} WHERE {links}.{a} = {post}.{id} AND ({alias}.{title} = {p1}))",
            a = q("A"),
            b = q("B"),
            title = q("title"),
            p1 = (h.p)(1),
        ),
        "[{}]",
        h.name
    );
}

#[test]
fn select_star() {
    for h in all_harnesses() {
        check_select_star(&h);
    }
}

#[test]
fn select_columns() {
    for h in all_harnesses() {
        check_select_columns(&h);
    }
}

#[test]
fn where_clause() {
    for h in all_harnesses() {
        check_where_clause(&h);
    }
}

#[test]
fn complex_where() {
    for h in all_harnesses() {
        check_complex_where(&h);
    }
}

#[test]
fn case_insensitive_where() {
    for h in all_harnesses() {
        check_case_insensitive_where(&h);
    }
}

#[test]
fn order_by() {
    for h in all_harnesses() {
        check_order_by(&h);
    }
}

#[test]
fn label_rank_orders_by_position() {
    for h in all_harnesses() {
        check_label_rank_orders_by_position(&h);
    }
}

#[test]
fn qualified_order_by_without_projection_alias() {
    for h in all_harnesses() {
        check_qualified_order_by_without_projection_alias(&h);
    }
}

#[test]
fn mixed_order_by_preserves_sequence() {
    for h in all_harnesses() {
        check_mixed_order_by_preserves_sequence(&h);
    }
}

#[test]
fn take_and_skip() {
    for h in all_harnesses() {
        check_take_and_skip(&h);
    }
}

#[test]
fn only_postgres_writes_a_deep_offset_in() {
    for h in all_harnesses() {
        check_only_postgres_writes_a_deep_offset_in(&h);
    }
}

#[test]
fn offset_is_bound_after_the_filter_in_a_nested_select() {
    for h in all_harnesses() {
        check_offset_is_bound_after_the_filter_in_a_nested_select(&h);
    }
}

#[test]
fn partition_window_take_and_skip() {
    for h in all_harnesses() {
        check_partition_window_take_and_skip(&h);
    }
}

#[test]
fn partition_window_skip_only() {
    for h in all_harnesses() {
        check_partition_window_skip_only(&h);
    }
}

#[test]
fn partition_window_ignores_statement_limit() {
    for h in all_harnesses() {
        check_partition_window_ignores_statement_limit(&h);
    }
}

#[test]
fn not_operator() {
    for h in all_harnesses() {
        check_not_operator(&h);
    }
}

#[test]
fn all_features() {
    for h in all_harnesses() {
        check_all_features(&h);
    }
}

#[test]
fn multiple_operators() {
    for h in all_harnesses() {
        check_multiple_operators(&h);
    }
}

#[test]
fn in_operator() {
    for h in all_harnesses() {
        check_in_operator(&h);
    }
}

#[test]
fn not_in_operator() {
    for h in all_harnesses() {
        check_not_in_operator(&h);
    }
}

#[test]
fn in_operator_integers() {
    for h in all_harnesses() {
        check_in_operator_integers(&h);
    }
}

#[test]
fn insert_single_row() {
    for h in all_harnesses() {
        check_insert_single_row(&h);
    }
}

#[test]
fn insert_multi_column() {
    for h in all_harnesses() {
        check_insert_multi_column(&h);
    }
}

#[test]
fn insert_batch() {
    for h in all_harnesses() {
        check_insert_batch(&h);
    }
}

#[test]
fn insert_null_value() {
    for h in all_harnesses() {
        check_insert_null_value(&h);
    }
}

#[test]
fn insert_with_returning() {
    for h in returning_harnesses() {
        check_insert_with_returning(&h);
    }
}

#[test]
fn insert_batch_with_returning() {
    for h in returning_harnesses() {
        check_insert_batch_with_returning(&h);
    }
}

#[test]
fn update_simple() {
    for h in all_harnesses() {
        check_update_simple(&h);
    }
}

#[test]
fn update_multi_set() {
    for h in all_harnesses() {
        check_update_multi_set(&h);
    }
}

#[test]
fn update_with_where() {
    for h in all_harnesses() {
        check_update_with_where(&h);
    }
}

#[test]
fn update_with_returning() {
    for h in returning_harnesses() {
        check_update_with_returning(&h);
    }
}

#[test]
fn update_null_value() {
    for h in all_harnesses() {
        check_update_null_value(&h);
    }
}

#[test]
fn delete_simple() {
    for h in all_harnesses() {
        check_delete_simple(&h);
    }
}

#[test]
fn delete_with_where() {
    for h in all_harnesses() {
        check_delete_with_where(&h);
    }
}

#[test]
fn delete_with_complex_where() {
    for h in all_harnesses() {
        check_delete_with_complex_where(&h);
    }
}

#[test]
fn delete_with_returning() {
    for h in returning_harnesses() {
        check_delete_with_returning(&h);
    }
}

#[test]
fn inner_join() {
    for h in all_harnesses() {
        check_inner_join(&h);
    }
}

#[test]
fn left_join() {
    for h in all_harnesses() {
        check_left_join(&h);
    }
}

#[test]
fn join_with_filter() {
    for h in all_harnesses() {
        check_join_with_filter(&h);
    }
}

#[test]
fn multiple_joins() {
    for h in all_harnesses() {
        check_multiple_joins(&h);
    }
}

#[test]
fn join_with_order_and_take() {
    for h in all_harnesses() {
        check_join_with_order_and_take(&h);
    }
}

#[test]
fn join_star_columns() {
    for h in all_harnesses() {
        check_join_star_columns(&h);
    }
}

#[test]
fn supports_returning_true() {
    for h in returning_harnesses() {
        assert!(
            h.dialect.supports_returning(),
            "[{}] expected supports_returning() == true",
            h.name
        );
    }
}

#[test]
fn supports_returning_false() {
    assert!(!MysqlDialect.supports_returning());
}

#[test]
fn owned_select_matches_borrowed_rendering() {
    for h in all_harnesses() {
        check_owned_select_matches_borrowed(&h);
    }
}

#[test]
fn owned_insert_matches_borrowed_rendering() {
    for h in all_harnesses() {
        check_owned_insert_matches_borrowed(&h);
    }
}

#[test]
fn owned_update_matches_borrowed_rendering() {
    for h in all_harnesses() {
        check_owned_update_matches_borrowed(&h);
    }
}

#[test]
fn owned_delete_matches_borrowed_rendering() {
    for h in all_harnesses() {
        check_owned_delete_matches_borrowed(&h);
    }
}

#[test]
fn postgres_distinct_on_uses_qualified_identifier_splitting() {
    let dialect = PostgresDialect;
    let select = Select::from_table("users")
        .distinct(vec![ColumnRef::qualified("users", "profile__slug")])
        .build()
        .unwrap();

    let sql = dialect.render_select(&select).unwrap();
    assert_eq!(
        sql.text,
        "SELECT DISTINCT ON (\"users\".\"profile__slug\") * FROM \"users\""
    );
}

#[test]
fn relation_predicate() {
    for h in all_harnesses() {
        check_relation_predicate(&h);
    }
}

#[test]
fn relation_predicate_through_a_join_table() {
    for h in all_harnesses() {
        check_relation_predicate_through_a_join_table(&h);
    }
}

#[test]
fn relation_predicate_on_a_self_relation() {
    for h in all_harnesses() {
        check_relation_predicate_on_a_self_relation(&h);
    }
}

/// PostgreSQL has no `min` or `max` for `uuid` or `boolean`; the other
/// dialects store UUIDs as text and booleans as integers, and aggregate them
/// as they are.
#[test]
fn typed_min_and_max_markers() {
    use nautilus_core::expr::{
        BOOLEAN_MAX_FUNCTION, BOOLEAN_MIN_FUNCTION, UUID_MAX_FUNCTION, UUID_MIN_FUNCTION,
    };

    let select = Select::from_table("orders")
        .computed(
            Expr::function_call(
                UUID_MIN_FUNCTION,
                vec![Expr::qualified_column("orders", "sku")],
            ),
            "lo",
        )
        .computed(
            Expr::function_call(
                UUID_MAX_FUNCTION,
                vec![Expr::qualified_column("orders", "sku")],
            ),
            "hi",
        )
        .computed(
            Expr::function_call(
                BOOLEAN_MIN_FUNCTION,
                vec![Expr::qualified_column("orders", "paid")],
            ),
            "all_paid",
        )
        .order_by_expr(
            Expr::function_call(
                BOOLEAN_MAX_FUNCTION,
                vec![Expr::qualified_column("orders", "paid")],
            ),
            OrderDir::Desc,
        )
        .build()
        .unwrap();

    for (h, expected) in [
        (
            Harness::pg(),
            "SELECT (MIN(\"orders\".\"sku\"::text COLLATE \"C\")::uuid) AS \"lo\", \
             (MAX(\"orders\".\"sku\"::text COLLATE \"C\")::uuid) AS \"hi\", \
             (BOOL_AND(\"orders\".\"paid\")) AS \"all_paid\" FROM \"orders\" \
             ORDER BY BOOL_OR(\"orders\".\"paid\") DESC",
        ),
        (
            Harness::mysql(),
            "SELECT (MIN(`orders`.`sku`)) AS `lo`, (MAX(`orders`.`sku`)) AS `hi`, \
             (MIN(`orders`.`paid`)) AS `all_paid` FROM `orders` \
             ORDER BY MAX(`orders`.`paid`) DESC",
        ),
        (
            Harness::sqlite(),
            "SELECT (MIN(\"orders\".\"sku\")) AS \"lo\", (MAX(\"orders\".\"sku\")) AS \"hi\", \
             (MIN(\"orders\".\"paid\")) AS \"all_paid\" FROM \"orders\" \
             ORDER BY MAX(\"orders\".\"paid\") DESC",
        ),
    ] {
        let sql = h.dialect.render_select(&select).unwrap();
        assert_eq!(sql.text, expected, "[{}]", h.name);
        assert!(sql.params.is_empty(), "[{}]", h.name);
    }
}

mod qualified_table_names {
    use super::*;
    use nautilus_core::{RelationFilterOp, TableName};

    #[test]
    fn select_from_and_join_carry_the_schema() {
        for h in all_harnesses() {
            let select = Select::from_table(TableName::qualified("analytics", "events"))
                .item(SelectItem::from(ColumnMarker::new("events", "id")))
                .inner_join(
                    TableName::qualified("public", "users"),
                    Expr::qualified_column("events", "user_id")
                        .eq(Expr::qualified_column("users", "id")),
                    vec![SelectItem::from(ColumnMarker::new("users", "email"))],
                )
                .build()
                .unwrap();

            let sql = h.dialect.render_select(&select).unwrap().text;
            assert!(
                sql.contains(&format!("FROM {}.{}", (h.q)("analytics"), (h.q)("events"))),
                "{}: {sql}",
                h.name
            );
            assert!(
                sql.contains(&format!("JOIN {}.{}", (h.q)("public"), (h.q)("users"))),
                "{}: {sql}",
                h.name
            );
            // Column references keep the bare table name: a schema-qualified
            // table is implicitly aliased to it on every supported provider.
            assert!(
                sql.contains(&format!("{}.{}", (h.q)("events"), (h.q)("id"))),
                "{}: {sql}",
                h.name
            );
            assert!(
                !sql.contains(&format!("{}.{}", (h.q)("analytics.events"), (h.q)("id"))),
                "{}: {sql}",
                h.name
            );
        }
    }

    #[test]
    fn writes_qualify_the_target_table() {
        for h in all_harnesses() {
            let insert = Insert::into_table(TableName::qualified("analytics", "events"))
                .column(ColumnMarker::new("events", "id"))
                .values(vec![Value::I64(1)])
                .build()
                .unwrap();
            let sql = h.dialect.render_insert(&insert).unwrap().text;
            assert!(
                sql.starts_with(&format!(
                    "INSERT INTO {}.{}",
                    (h.q)("analytics"),
                    (h.q)("events")
                )),
                "{}: {sql}",
                h.name
            );

            let update = Update::table(TableName::qualified("analytics", "events"))
                .set(ColumnMarker::new("events", "id"), Value::I64(2))
                .build()
                .unwrap();
            let sql = h.dialect.render_update(&update).unwrap().text;
            assert!(
                sql.starts_with(&format!(
                    "UPDATE {}.{}",
                    (h.q)("analytics"),
                    (h.q)("events")
                )),
                "{}: {sql}",
                h.name
            );

            let delete = Delete::from_table(TableName::qualified("analytics", "events"))
                .build()
                .unwrap();
            let sql = h.dialect.render_delete(&delete).unwrap().text;
            assert!(
                sql.starts_with(&format!(
                    "DELETE FROM {}.{}",
                    (h.q)("analytics"),
                    (h.q)("events")
                )),
                "{}: {sql}",
                h.name
            );
        }
    }

    #[test]
    fn a_relation_subquery_qualifies_the_child_table() {
        for h in all_harnesses() {
            let select = Select::from_table(TableName::qualified("public", "users"))
                .item(SelectItem::from(ColumnMarker::new("users", "id")))
                .filter(Expr::relation_some(
                    "events",
                    "users",
                    TableName::qualified("analytics", "events"),
                    "user_id",
                    "id",
                    Expr::qualified_column("events", "kind")
                        .eq(Expr::param(Value::String("click".to_string()))),
                ))
                .build()
                .unwrap();

            let sql = h.dialect.render_select(&select).unwrap().text;
            assert!(
                sql.contains(&format!(
                    "EXISTS (SELECT * FROM {}.{}",
                    (h.q)("analytics"),
                    (h.q)("events")
                )),
                "{}: {sql}",
                h.name
            );
            let _ = RelationFilterOp::Some;
        }
    }

    #[test]
    fn an_unqualified_table_renders_exactly_as_before() {
        for h in all_harnesses() {
            let select = Select::from_table("users")
                .item(SelectItem::from(ColumnMarker::new("users", "id")))
                .build()
                .unwrap();
            let sql = h.dialect.render_select(&select).unwrap().text;
            assert!(
                sql.contains(&format!("FROM {}", (h.q)("users"))),
                "{}: {sql}",
                h.name
            );
            assert!(!sql.contains(".."), "{}: {sql}", h.name);
        }
    }
}

fn json_object_select(key: &str) -> Select {
    Select::from_table("users")
        .computed(
            Expr::json_build_object(vec![(
                key.to_string(),
                Expr::qualified_column("users", "id"),
            )]),
            "obj",
        )
        .build()
        .unwrap()
}

#[test]
fn literal_keys_with_a_backslash_cannot_end_the_mysql_string() {
    let key = r"a\' OR 1=1 -- ";
    let sql = MysqlDialect
        .render_select(&json_object_select(key))
        .unwrap()
        .text;
    let hex: String = key.bytes().map(|b| format!("{b:02X}")).collect();
    assert!(
        sql.contains(&format!("JSON_OBJECT(_utf8mb4 X'{hex}', ")),
        "{sql}"
    );
    assert!(!sql.contains("OR 1=1"), "{sql}");

    for h in [Harness::pg(), Harness::sqlite()] {
        let sql = h
            .dialect
            .render_select(&json_object_select(key))
            .unwrap()
            .text;
        assert!(sql.contains(r"'a\'' OR 1=1 -- '"), "[{}] {sql}", h.name);
    }
}

#[test]
fn plain_literal_keys_stay_quoted_strings_on_every_dialect() {
    for h in all_harnesses() {
        let sql = h
            .dialect
            .render_select(&json_object_select("it's"))
            .unwrap()
            .text;
        assert!(sql.contains("('it''s', "), "[{}] {sql}", h.name);
    }
}

#[test]
fn an_aliased_table_is_named_by_its_alias_inside_a_correlated_subquery() {
    for h in all_harnesses() {
        let q = h.q;
        let count = Select::from_table("nodes")
            .table_alias("counted")
            .computed(Expr::function_call("COUNT", vec![Expr::Star]), "count")
            .filter(
                Expr::qualified_column("counted", "parent_id")
                    .eq(Expr::qualified_column("nodes", "id")),
            )
            .build()
            .unwrap();
        let select = Select::from_table("nodes")
            .computed(Expr::scalar_subquery(count), "children")
            .build()
            .unwrap();
        let sql = h.dialect.render_select(&select).unwrap().text;
        let expected = format!(
            "FROM {nodes} AS {counted} WHERE ({counted}.{parent} = {nodes}.{id})",
            nodes = q("nodes"),
            counted = q("counted"),
            parent = q("parent_id"),
            id = q("id"),
        );
        assert!(sql.contains(&expected), "[{}] {sql}", h.name);
    }
}

fn users_insert(rows: Vec<Vec<InsertValue>>) -> nautilus_core::InsertBuilder {
    Insert::into_table("users")
        .columns(vec![
            ColumnMarker::new("users", "email"),
            ColumnMarker::new("users", "name"),
        ])
        .rows_with_defaults(rows)
}

#[test]
fn a_cell_left_to_the_default_renders_default_where_values_take_it() {
    let rows = || {
        vec![
            vec![
                InsertValue::Value(Value::String("a@x".to_string())),
                InsertValue::Default,
            ],
            vec![InsertValue::Default, InsertValue::Value(Value::Null)],
        ]
    };
    for h in [Harness::pg(), Harness::mysql()] {
        let sql = h
            .dialect
            .render_insert(&users_insert(rows()).build().unwrap())
            .unwrap();
        assert!(h.dialect.supports_default_in_values(), "[{}]", h.name);
        assert_eq!(
            sql.text,
            format!(
                "INSERT INTO {} ({}, {}) VALUES ({}, DEFAULT), (DEFAULT, NULL)",
                (h.q)("users"),
                (h.q)("email"),
                (h.q)("name"),
                (h.p)(1),
            ),
            "[{}]",
            h.name
        );
        assert_eq!(sql.params, vec![Value::String("a@x".to_string())]);
    }

    assert!(!SqliteDialect.supports_default_in_values());
    let error = SqliteDialect
        .render_insert(&users_insert(rows()).build().unwrap())
        .unwrap_err();
    assert!(
        error.to_string().contains("no DEFAULT inside VALUES"),
        "{error}"
    );
}

#[test]
fn skip_duplicates_catches_any_unique_constraint() {
    let insert = users_insert(vec![vec![
        InsertValue::Value(Value::String("a@x".to_string())),
        InsertValue::Value(Value::String("A".to_string())),
    ]])
    .on_conflict(OnConflict::skip_duplicates())
    .returning(vec![ColumnMarker::new("users", "id")])
    .build()
    .unwrap();

    for h in [Harness::pg(), Harness::sqlite()] {
        let sql = h.dialect.render_insert(&insert).unwrap().text;
        assert!(
            sql.starts_with(&format!(
                "INSERT INTO {} ({}, {}) VALUES ({}, {}) ON CONFLICT DO NOTHING RETURNING ",
                (h.q)("users"),
                (h.q)("email"),
                (h.q)("name"),
                (h.p)(1),
                (h.p)(2),
            )),
            "[{}] {sql}",
            h.name
        );
    }
    assert_eq!(
        MysqlDialect.render_insert(&insert).unwrap().text,
        "INSERT IGNORE INTO `users` (`email`, `name`) VALUES (?, ?)"
    );
}

#[test]
fn rows_made_only_of_defaults_render_without_columns() {
    let one = Insert::into_table("users")
        .rows_with_defaults(vec![vec![]])
        .returning(vec![ColumnMarker::new("users", "id")])
        .build()
        .unwrap();
    for h in [Harness::pg(), Harness::sqlite()] {
        let sql = h.dialect.render_insert(&one).unwrap().text;
        assert!(
            sql.starts_with(&format!(
                "INSERT INTO {} DEFAULT VALUES RETURNING ",
                (h.q)("users")
            )),
            "[{}] {sql}",
            h.name
        );
    }

    let two = Insert::into_table("users")
        .rows_with_defaults(vec![vec![], vec![]])
        .build()
        .unwrap();
    assert_eq!(
        MysqlDialect.render_insert(&two).unwrap().text,
        "INSERT INTO `users` () VALUES (), ()"
    );
    for h in [Harness::pg(), Harness::sqlite()] {
        let error = h.dialect.render_insert(&two).unwrap_err().to_string();
        assert!(
            error.contains("one row of DEFAULT VALUES"),
            "[{}] {error}",
            h.name
        );
    }

    let skipping = Insert::into_table("users")
        .rows_with_defaults(vec![vec![]])
        .on_conflict(OnConflict::skip_duplicates())
        .build()
        .unwrap();
    assert_eq!(
        PostgresDialect.render_insert(&skipping).unwrap().text,
        "INSERT INTO \"users\" DEFAULT VALUES ON CONFLICT DO NOTHING"
    );
    assert_eq!(
        MysqlDialect.render_insert(&skipping).unwrap().text,
        "INSERT IGNORE INTO `users` () VALUES ()"
    );
    let error = SqliteDialect
        .render_insert(&skipping)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("no conflict clause after DEFAULT VALUES"),
        "{error}"
    );
}

#[test]
fn test_render_raw_joins_pieces_with_each_dialects_placeholders() {
    let pieces = [
        "SELECT * FROM users WHERE id = ".to_string(),
        " AND name IN (".to_string(),
        ", ".to_string(),
        ")".to_string(),
    ];
    for h in all_harnesses() {
        let sql = h
            .dialect
            .render_raw(
                &pieces,
                vec![Value::I32(1), Value::from("a"), Value::from("b")],
            )
            .unwrap();
        assert_eq!(
            sql.text,
            format!(
                "SELECT * FROM users WHERE id = {} AND name IN ({}, {})",
                (h.p)(1),
                (h.p)(2),
                (h.p)(3)
            ),
            "[{}]",
            h.name
        );
        assert_eq!(sql.params.len(), 3, "[{}]", h.name);
        assert!(!sql.persistent, "[{}]", h.name);

        let alone = h
            .dialect
            .render_raw(&["SELECT 1".to_string()], vec![])
            .unwrap();
        assert_eq!(alone.text, "SELECT 1", "[{}]", h.name);

        let error = h
            .dialect
            .render_raw(&pieces, vec![Value::I32(1)])
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("in 4 pieces takes 3 parameters, not 1"),
            "[{}] {error}",
            h.name
        );
        assert!(h.dialect.render_raw(&[], vec![]).is_err(), "[{}]", h.name);
    }
}

fn posts_by_mood() -> nautilus_core::FunctionSource {
    nautilus_core::FunctionSource::new("posts_by_mood")
        .in_schema("blog")
        .param("wanted", nautilus_core::LiteralSql::from_static("\"mood\""))
        .param(
            "max_rows",
            nautilus_core::LiteralSql::from_static("integer"),
        )
        .param("tags", nautilus_core::LiteralSql::from_static("text[]"))
}

#[test]
fn postgres_reads_rows_from_a_function_under_the_table_name() {
    let source = posts_by_mood()
        .arg("tags", Value::Null)
        .arg("wanted", Value::String("happy".to_string()));
    let select = Select::from_table(nautilus_core::TableName::qualified("blog", "posts"))
        .from_function(source)
        .computed(
            Expr::qualified_column("posts", "title").eq(Expr::param(Value::from("a"))),
            "is_a",
        )
        .filter(Expr::qualified_column("posts", "id").gt(Expr::param(Value::I64(3))))
        .build()
        .unwrap();
    let sql = PostgresDialect.render_select(&select).unwrap();
    assert_eq!(
        sql.text,
        "SELECT ((\"posts\".\"title\" = $1)) AS \"is_a\" FROM \"blog\".\"posts_by_mood\"(\
         \"wanted\" => $2::\"mood\", \"tags\" => NULL::text[]) AS \"posts\" \
         WHERE (\"posts\".\"id\" > $3)"
    );
    assert_eq!(
        sql.params,
        vec![
            Value::from("a"),
            Value::String("happy".to_string()),
            Value::I64(3)
        ]
    );
}

#[test]
fn a_function_source_goes_by_the_alias_of_its_table() {
    let select = Select::from_table("posts")
        .table_alias("inner_posts")
        .from_function(nautilus_core::FunctionSource::new("all_posts"))
        .build()
        .unwrap();
    let sql = PostgresDialect.render_select(&select).unwrap();
    assert_eq!(sql.text, "SELECT * FROM \"all_posts\"() AS \"inner_posts\"");
}

#[test]
fn an_argument_that_names_no_parameter_is_refused() {
    let error = Select::from_table("posts")
        .from_function(posts_by_mood().arg("limit", Value::I32(1)))
        .build()
        .unwrap_err()
        .to_string();
    assert!(error.contains("no parameter 'limit'"), "{error}");
}

#[test]
fn only_postgres_reads_rows_from_a_function() {
    for h in [Harness::mysql(), Harness::sqlite()] {
        let select = Select::from_table("posts")
            .from_function(posts_by_mood())
            .build()
            .unwrap();
        let error = h.dialect.render_select(&select).unwrap_err().to_string();
        assert!(
            error.contains("cannot read rows from the function 'posts_by_mood'"),
            "[{}] {error}",
            h.name
        );
    }
}

#[test]
fn the_cursor_row_of_a_function_source_is_one_of_its_rows() {
    let mut select = Select::from_table("posts")
        .from_function(posts_by_mood().arg("wanted", Value::from("happy")))
        .order_by(ColumnRef::new("title"), OrderDir::Asc)
        .build()
        .unwrap();
    let cursor = std::collections::HashMap::from([("id".to_string(), Value::I64(7))]);
    nautilus_core::apply_ordered_cursor(
        &mut select,
        &[("id", ColumnRef::new("id"))],
        &cursor,
        false,
        false,
    )
    .unwrap();
    let sql = PostgresDialect.render_select(&select).unwrap();
    assert!(
        sql.text.contains(
            "EXISTS (SELECT * FROM \"blog\".\"posts_by_mood\"(\"wanted\" => $2::\"mood\") \
             AS \"nautilus__cursor\""
        ),
        "{}",
        sql.text
    );
    assert_eq!(sql.params.len(), 4, "{:?}", sql.params);
}
