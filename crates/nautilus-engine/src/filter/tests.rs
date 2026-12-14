use std::collections::HashMap;

use super::*;
use nautilus_core::{
    BinaryOp, Expr, FindManyArgs, OrderBy, OrderDir, RelationCounts, Value, VectorMetric,
    find_many_args_to_protocol_json,
};
use nautilus_protocol::ProtocolError;
use nautilus_schema::validate_schema_source;
use serde_json::json;

#[test]
fn xml_filters_accept_only_null_checks_even_in_nested_requests() {
    let ir = parse_ir(
        r#"
datasource db { provider = "postgresql" url = "postgresql://unused/unused" }
model Customer { id Int @id orders Order[] }
model Order {
  id Int @id
  invoice Xml? @map("invoice_xml")
  customerId Int
  customer Customer @relation(fields: [customerId], references: [id])
}
"#,
    );
    let order = &ir.models["Order"];
    let fields = crate::metadata::build_field_type_map(order);
    let relations = crate::metadata::build_relation_map(order, &ir.models).unwrap();
    for field in ["invoice", "invoice_xml"] {
        for op in [
            "eq",
            "ne",
            "not",
            "gt",
            "gte",
            "lt",
            "lte",
            "contains",
            "startsWith",
            "endsWith",
            "in",
            "notIn",
        ] {
            let value = if matches!(op, "in" | "notIn") {
                json!(["<a/>"])
            } else {
                json!("<a/>")
            };
            assert!(
                QueryArgs::parse_with_context(
                    Some(json!({"where": {field: {op: value}}})),
                    &relations,
                    &fields,
                    SchemaContext::with_models(&ir.models)
                )
                .is_err(),
                "{op}"
            );
        }
        for args in [
            json!({"where": {field: 1}}),
            json!({"where": {"NOT": {field: "<a/>"}}}),
            json!({"orderBy": [{field: "asc"}]}),
            json!({"distinct": [field]}),
        ] {
            let error = QueryArgs::parse_with_context(
                Some(args),
                &relations,
                &fields,
                SchemaContext::with_models(&ir.models),
            )
            .unwrap_err();
            assert!(matches!(error, ProtocolError::InvalidFilter(_)), "{error}");
        }
        for predicate in [
            json!({"isNull": true}),
            json!({"isNotNull": false}),
            json!(null),
            json!({"eq": null}),
        ] {
            QueryArgs::parse_with_context(
                Some(json!({"where": {field: predicate}})),
                &relations,
                &fields,
                SchemaContext::with_models(&ir.models),
            )
            .unwrap();
        }
    }
    let customer = &ir.models["Customer"];
    let relations = crate::metadata::build_relation_map(customer, &ir.models).unwrap();
    let fields = crate::metadata::build_field_type_map(customer);
    for args in [
        json!({"where": {"orders": {"some": {"invoice": "<a/>"}}}}),
        json!({"include": {"orders": {"where": {"invoice": {"contains": "a"}}}}}),
        json!({"include": {"orders": {"orderBy": [{"invoice_xml": "asc"}]}}}),
    ] {
        let error = QueryArgs::parse_with_context(
            Some(args),
            &relations,
            &fields,
            SchemaContext::with_models(&ir.models),
        )
        .unwrap_err();
        assert!(matches!(error, ProtocolError::InvalidFilter(_)), "{error}");
    }
}

/// A pgvector-enabled schema; the tests below are about the filter, not it.
const VECTOR_USER_SCHEMA: &str = r#"
datasource db {
  provider   = "postgresql"
  url        = "postgres://localhost/test"
  extensions = [vector]
}

model User {
  id        Int @id
  embedding Vector(3)
}
"#;

fn parse_ir(source: &str) -> nautilus_schema::ir::SchemaIr {
    validate_schema_source(source)
        .expect("validation failed")
        .ir
}

#[test]
fn relation_filters_reject_unknown_operators_alongside_valid_ones() {
    let ir = parse_ir(
        r#"
model Parent {
  id Int @id
  children Child[]
}
model Child {
  id Int @id
  parentId Int
  parent Parent @relation(fields: [parentId], references: [id])
}
"#,
    );
    let parent = &ir.models["Parent"];
    let relations = crate::metadata::build_relation_map(parent, &ir.models).unwrap();
    let fields = crate::metadata::build_field_type_map(parent);
    let parse = |operators| {
        QueryArgs::parse_with_context(
            Some(json!({"where": {"children": operators}})),
            &relations,
            &fields,
            SchemaContext::with_models(&ir.models),
        )
    };

    assert!(parse(json!({"some": {"id": 1}, "every": {"id": 1}})).is_ok());
    let error = parse(json!({"some": {"id": 1}, "evrey": {"id": 1}})).unwrap_err();
    assert!(matches!(error, ProtocolError::InvalidFilter(_)));
    assert!(error.to_string().contains("evrey"), "{error}");
}

#[test]
fn scalar_predicates_on_lists_are_rejected_inside_boolean_and_relation_filters() {
    let ir = parse_ir(
        r#"
datasource db { provider = "sqlite" url = "sqlite::memory:" }
model Customer {
  id Int @id
  orders Order[]
}
model Order {
  id Int @id
  weights Float[] @store(json) @map("item_weights")
  customerId Int
  customer Customer @relation(fields: [customerId], references: [id])
}
"#,
    );
    let customer = &ir.models["Customer"];
    let relations = crate::metadata::build_relation_map(customer, &ir.models).unwrap();
    let fields = crate::metadata::build_field_type_map(customer);
    for field in ["weights", "item_weights"] {
        for args in [
            json!({"where": {"orders": {"some": {field: {"gt": 1}}}}}),
            json!({"where": {"OR": [{"orders": {"none": {field: 1}}}]}}),
            json!({"where": {"NOT": {"orders": {"every": {field: []}}}}}),
            json!({"include": {"orders": {"where": {"AND": [{field: {"eq": []}}]}}}}),
        ] {
            let error = QueryArgs::parse_with_context(
                Some(args),
                &relations,
                &fields,
                SchemaContext::with_models(&ir.models),
            )
            .unwrap_err();
            assert!(matches!(error, ProtocolError::InvalidFilter(_)));
            assert!(
                error
                    .to_string()
                    .contains("has, hasEvery, hasSome, isEmpty"),
                "{error}"
            );
        }
    }
}

fn user_query_context(
    source: &str,
) -> (
    RelationMap,
    FieldTypeMap,
    HashMap<String, nautilus_schema::ir::ModelIr>,
) {
    let ir = parse_ir(source);
    let user_model = ir.models.get("User").expect("User model missing");
    (
        crate::metadata::build_relation_map(user_model, &ir.models)
            .expect("relation map should build"),
        crate::handlers::build_field_type_map(user_model),
        ir.models,
    )
}

fn expr_contains_column(expr: &Expr, expected: &nautilus_core::ColumnRef) -> bool {
    match expr {
        Expr::Column(column) => column == expected,
        Expr::Binary { left, right, .. } => {
            expr_contains_column(left, expected) || expr_contains_column(right, expected)
        }
        Expr::Not(inner) | Expr::IsNull(inner) | Expr::IsNotNull(inner) => {
            expr_contains_column(inner, expected)
        }
        Expr::Filter { expr, predicate } => {
            expr_contains_column(expr, expected) || expr_contains_column(predicate, expected)
        }
        Expr::FunctionCall { args, .. } | Expr::List(args) => {
            args.iter().any(|arg| expr_contains_column(arg, expected))
        }
        Expr::Relation { relation, .. } => expr_contains_column(&relation.filter, expected),
        Expr::Exists(select) | Expr::NotExists(select) | Expr::ScalarSubquery(select) => {
            select_contains_column(select, expected)
        }
        Expr::CaseWhen { condition, then } => {
            expr_contains_column(condition, expected) || expr_contains_column(then, expected)
        }
        Expr::Case { operand, branches } => {
            expr_contains_column(operand, expected)
                || branches.iter().any(|(when, then)| {
                    expr_contains_column(when, expected) || expr_contains_column(then, expected)
                })
        }
        Expr::CompositeField { .. }
        | Expr::Param(_)
        | Expr::Literal(_)
        | Expr::Integer(_)
        | Expr::Star => false,
    }
}

fn select_contains_column(
    select: &nautilus_core::Select,
    expected: &nautilus_core::ColumnRef,
) -> bool {
    select
        .filter
        .as_ref()
        .is_some_and(|filter| expr_contains_column(filter, expected))
}

#[test]
fn vector_fields_reject_classic_order_by() {
    let (relations, field_types, models) = user_query_context(VECTOR_USER_SCHEMA);
    let args = json!({ "orderBy": [{ "embedding": "asc" }] });

    let err = match QueryArgs::parse_with_context(
        Some(args),
        &relations,
        &field_types,
        SchemaContext::with_models(&models),
    ) {
        Ok(_) => panic!("expected Vector orderBy to be rejected"),
        Err(err) => err,
    };
    assert!(
        err.to_string()
            .contains("cannot be used with classic orderBy")
    );
}

#[test]
fn vector_fields_reject_range_filters() {
    let (_, field_types, _) = user_query_context(VECTOR_USER_SCHEMA);
    let filter = json!({ "embedding": { "gt": [0.1, 0.2, 0.3] } });

    let err = parse_where_filter(
        &filter,
        &RelationMap::new(),
        &field_types,
        SchemaContext::none(),
    )
    .unwrap_err();
    assert!(err.to_string().contains("not supported for Vector"));
}

#[test]
fn vector_nearest_query_parses_with_metric_and_take() {
    let (relations, field_types, models) = user_query_context(VECTOR_USER_SCHEMA);
    let args = json!({
        "nearest": {
            "field": "embedding",
            "query": [0.1, 0.2, 0.3],
            "metric": "cosine"
        },
        "take": 5
    });

    let parsed = QueryArgs::parse_with_context(
        Some(args),
        &relations,
        &field_types,
        SchemaContext::with_models(&models),
    )
    .expect("nearest query should parse");

    let nearest = parsed.nearest.expect("nearest query missing");
    assert_eq!(nearest.field, "embedding");
    assert_eq!(nearest.metric, VectorMetric::Cosine);
    assert_eq!(nearest.query, vec![0.1, 0.2, 0.3]);
    assert_eq!(parsed.take, Some(5));
}

#[test]
fn vector_nearest_query_requires_positive_take() {
    let (relations, field_types, models) = user_query_context(VECTOR_USER_SCHEMA);
    let args = json!({
        "nearest": {
            "field": "embedding",
            "query": [0.1, 0.2, 0.3],
            "metric": "l2"
        }
    });

    let err = QueryArgs::parse_with_context(
        Some(args),
        &relations,
        &field_types,
        SchemaContext::with_models(&models),
    )
    .expect_err("nearest without take should fail");
    assert!(err.to_string().contains("requires a positive 'take'"));
}

#[test]
fn vector_nearest_query_requires_vector_field() {
    let (relations, field_types, models) = user_query_context(
        r#"
datasource db {
  provider   = "postgresql"
  url        = "postgres://localhost/test"
  extensions = [vector]
}

model User {
  id    Int    @id
  email String
}
"#,
    );
    let args = json!({
        "nearest": {
            "field": "email",
            "query": [0.1, 0.2, 0.3],
            "metric": "cosine"
        },
        "take": 3
    });

    let err = QueryArgs::parse_with_context(
        Some(args),
        &relations,
        &field_types,
        SchemaContext::with_models(&models),
    )
    .expect_err("nearest on non-vector field should fail");
    assert!(err.to_string().contains("must reference a Vector field"));
}

fn expr_contains_enum(expr: &Expr, expected_value: &str, expected_type: &str) -> bool {
    match expr {
        Expr::Param(Value::Enum { value, type_name }) => {
            value == expected_value && type_name == expected_type
        }
        Expr::Binary { left, right, .. } => {
            expr_contains_enum(left, expected_value, expected_type)
                || expr_contains_enum(right, expected_value, expected_type)
        }
        Expr::Not(inner) | Expr::IsNull(inner) | Expr::IsNotNull(inner) => {
            expr_contains_enum(inner, expected_value, expected_type)
        }
        Expr::Filter { expr, predicate } => {
            expr_contains_enum(expr, expected_value, expected_type)
                || expr_contains_enum(predicate, expected_value, expected_type)
        }
        Expr::FunctionCall { args, .. } | Expr::List(args) => args
            .iter()
            .any(|arg| expr_contains_enum(arg, expected_value, expected_type)),
        Expr::Relation { relation, .. } => {
            expr_contains_enum(&relation.filter, expected_value, expected_type)
        }
        Expr::Exists(select) | Expr::NotExists(select) | Expr::ScalarSubquery(select) => select
            .filter
            .as_ref()
            .is_some_and(|filter| expr_contains_enum(filter, expected_value, expected_type)),
        Expr::CaseWhen { condition, then } => {
            expr_contains_enum(condition, expected_value, expected_type)
                || expr_contains_enum(then, expected_value, expected_type)
        }
        Expr::Case { operand, branches } => {
            expr_contains_enum(operand, expected_value, expected_type)
                || branches.iter().any(|(when, then)| {
                    expr_contains_enum(when, expected_value, expected_type)
                        || expr_contains_enum(then, expected_value, expected_type)
                })
        }
        Expr::Column(_)
        | Expr::CompositeField { .. }
        | Expr::Param(_)
        | Expr::Literal(_)
        | Expr::Integer(_)
        | Expr::Star => false,
    }
}

fn expr_contains_subquery_table(expr: &Expr, expected_table: &str) -> bool {
    match expr {
        Expr::Relation { relation, .. } => {
            relation.target_table == expected_table
                || expr_contains_subquery_table(&relation.filter, expected_table)
        }
        Expr::Exists(select) | Expr::NotExists(select) | Expr::ScalarSubquery(select) => {
            select.table == expected_table
                || select
                    .filter
                    .as_ref()
                    .is_some_and(|filter| expr_contains_subquery_table(filter, expected_table))
        }
        Expr::Binary { left, right, .. } => {
            expr_contains_subquery_table(left, expected_table)
                || expr_contains_subquery_table(right, expected_table)
        }
        Expr::Not(inner) | Expr::IsNull(inner) | Expr::IsNotNull(inner) => {
            expr_contains_subquery_table(inner, expected_table)
        }
        Expr::Filter { expr, predicate } => {
            expr_contains_subquery_table(expr, expected_table)
                || expr_contains_subquery_table(predicate, expected_table)
        }
        Expr::FunctionCall { args, .. } | Expr::List(args) => args
            .iter()
            .any(|arg| expr_contains_subquery_table(arg, expected_table)),
        Expr::CaseWhen { condition, then } => {
            expr_contains_subquery_table(condition, expected_table)
                || expr_contains_subquery_table(then, expected_table)
        }
        Expr::Case { operand, branches } => {
            expr_contains_subquery_table(operand, expected_table)
                || branches.iter().any(|(when, then)| {
                    expr_contains_subquery_table(when, expected_table)
                        || expr_contains_subquery_table(then, expected_table)
                })
        }
        Expr::Column(_)
        | Expr::CompositeField { .. }
        | Expr::Param(_)
        | Expr::Literal(_)
        | Expr::Integer(_)
        | Expr::Star => false,
    }
}

#[test]
fn nested_include_uses_child_field_mapping_for_where_and_order_by() {
    let schema = r#"
model User {
  id    Int    @id @default(autoincrement())
  posts Post[]
}

model Post {
  id        Int      @id @default(autoincrement()) @map("post_id")
  published Boolean  @map("is_published")
  createdAt DateTime @map("created_at")
  authorId  Int      @map("author_id")
  author    User     @relation(fields: [authorId], references: [id])

  @@map("blog_posts")
}
"#;
    let (relations, field_types, models) = user_query_context(schema);
    let args = json!({
        "include": {
            "posts": {
                "where": { "published": true },
                "orderBy": [{ "createdAt": "desc" }]
            }
        }
    });

    let query_args = QueryArgs::parse_with_context(
        Some(args),
        &relations,
        &field_types,
        SchemaContext::with_models(&models),
    )
    .expect("query args should parse");

    let posts = query_args
        .include
        .get("posts")
        .expect("posts include missing");
    assert_eq!(posts.order_by.len(), 1);
    assert_eq!(
        posts.order_by[0].column,
        nautilus_core::ColumnRef::new("createdAt")
    );
    assert_eq!(posts.order_by[0].direction, OrderDir::Desc);

    match posts.filter.as_ref().expect("posts include filter missing") {
        Expr::Binary { left, op, right } => {
            assert_eq!(*op, BinaryOp::Eq);
            match (left.as_ref(), right.as_ref()) {
                (Expr::Column(column), Expr::Param(Value::Bool(true))) => {
                    assert_eq!(
                        column,
                        &nautilus_core::ColumnRef::qualified("blog_posts", "is_published")
                    );
                }
                other => panic!("unexpected filter shape: {other:?}"),
            }
        }
        other => panic!("unexpected include filter: {other:?}"),
    }
}

#[test]
fn nested_include_recurses_with_target_model_context() {
    let schema = r#"
model User {
  id    Int    @id @default(autoincrement())
  posts Post[]
}

model Post {
  id        Int       @id @default(autoincrement()) @map("post_id")
  authorId  Int       @map("author_id")
  author    User      @relation(fields: [authorId], references: [id])
  comments  Comment[]

  @@map("blog_posts")
}

model Comment {
  id        Int      @id @default(autoincrement()) @map("comment_id")
  bodyText  String   @map("body_text")
  createdAt DateTime @map("created_at")
  postId    Int      @map("post_id")
  post      Post     @relation(fields: [postId], references: [id])

  @@map("comments")
}
"#;
    let (relations, field_types, models) = user_query_context(schema);
    let args = json!({
        "include": {
            "posts": {
                "include": {
                    "comments": {
                        "where": { "bodyText": { "contains": "hello" } },
                        "orderBy": [{ "createdAt": "asc" }]
                    }
                }
            }
        }
    });

    let query_args = QueryArgs::parse_with_context(
        Some(args),
        &relations,
        &field_types,
        SchemaContext::with_models(&models),
    )
    .expect("query args should parse");

    let comments = query_args
        .include
        .get("posts")
        .and_then(|posts| posts.nested.get("comments"))
        .expect("comments include missing");

    assert_eq!(comments.order_by.len(), 1);
    assert_eq!(
        comments.order_by[0].column,
        nautilus_core::ColumnRef::new("createdAt")
    );
    assert_eq!(comments.order_by[0].direction, OrderDir::Asc);

    match comments
        .filter
        .as_ref()
        .expect("comments include filter missing")
    {
        Expr::Binary { left, op, right } => {
            assert_eq!(*op, BinaryOp::LikeEscape);
            match (left.as_ref(), right.as_ref()) {
                (Expr::Column(column), Expr::Param(Value::String(pattern))) => {
                    assert_eq!(
                        column,
                        &nautilus_core::ColumnRef::qualified("comments", "body_text")
                    );
                    assert_eq!(pattern, "%hello%");
                }
                other => panic!("unexpected nested filter shape: {other:?}"),
            }
        }
        other => panic!("unexpected nested include filter: {other:?}"),
    }
}

#[test]
fn select_and_include_are_mutually_exclusive() {
    let schema = r#"
model User {
  id    Int    @id @default(autoincrement())
  posts Post[]
}

model Post {
  id       Int    @id @default(autoincrement())
  authorId Int
  author   User   @relation(fields: [authorId], references: [id])
}
"#;
    let (relations, field_types, models) = user_query_context(schema);
    let args = json!({
        "select": { "id": true },
        "include": { "posts": true }
    });

    match QueryArgs::parse_with_context(
        Some(args),
        &relations,
        &field_types,
        SchemaContext::with_models(&models),
    ) {
        Err(ProtocolError::InvalidParams(message)) => {
            assert!(
                message.contains("'select' and 'include' cannot be used together"),
                "unexpected error message: {message}"
            );
        }
        Ok(_) => panic!("select + include should be rejected"),
        Err(other) => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn relation_filters_use_child_schema_context_for_mapped_fields_enums_and_nested_relations() {
    let schema = r#"
enum PostStatus {
  DRAFT
  PUBLISHED
}

model User {
  id    Int    @id @default(autoincrement())
  posts Post[]
}

model Post {
  id        Int        @id @default(autoincrement()) @map("post_id")
  status    PostStatus @map("post_status")
  authorId  Int        @map("author_id")
  author    User       @relation(fields: [authorId], references: [id])
  comments  Comment[]

  @@map("blog_posts")
}

model Comment {
  id       Int      @id @default(autoincrement()) @map("comment_id")
  bodyText String   @map("body_text")
  postId   Int      @map("post_id")
  post     Post     @relation(fields: [postId], references: [id])
  reports  Report[]

  @@map("comments")
}

model Report {
  id        Int     @id @default(autoincrement()) @map("report_id")
  kindText  String  @map("kind_text")
  commentId Int     @map("comment_id")
  comment   Comment @relation(fields: [commentId], references: [id])

  @@map("comment_reports")
}
"#;
    let (relations, field_types, models) = user_query_context(schema);
    let args = json!({
        "where": {
            "posts": {
                "some": {
                    "status": "PUBLISHED",
                    "comments": {
                        "every": {
                            "reports": {
                                "none": {
                                    "kindText": { "contains": "spam" }
                                }
                            }
                        }
                    }
                }
            }
        }
    });

    let query_args = QueryArgs::parse_with_context(
        Some(args),
        &relations,
        &field_types,
        SchemaContext::with_models(&models),
    )
    .expect("query args should parse");

    let filter = query_args.filter.expect("relation filter missing");
    assert!(matches!(filter, Expr::Exists(_)));
    assert!(
        expr_contains_column(
            &filter,
            &nautilus_core::ColumnRef::qualified("blog_posts", "post_status")
        ),
        "expected mapped child column qualification in relation filter"
    );
    assert!(
        expr_contains_enum(&filter, "PUBLISHED", "poststatus"),
        "expected enum coercion in relation filter"
    );
    assert!(
        expr_contains_subquery_table(&filter, "comments"),
        "expected nested every() relation subquery"
    );
    assert!(
        expr_contains_subquery_table(&filter, "comment_reports"),
        "expected nested none() relation subquery"
    );
    assert!(
        expr_contains_column(
            &filter,
            &nautilus_core::ColumnRef::qualified("comment_reports", "kind_text")
        ),
        "expected mapped grandchild column qualification in nested relation filter"
    );
}

#[test]
fn unknown_top_level_arg_is_rejected() {
    let (relations, field_types, models) = user_query_context(VECTOR_USER_SCHEMA);

    let err = QueryArgs::parse_with_context(
        Some(json!({ "nope": 1 })),
        &relations,
        &field_types,
        SchemaContext::with_models(&models),
    )
    .expect_err("an unknown args key should fail");
    assert!(err.to_string().contains("unknown argument 'nope'"));
    assert!(err.to_string().contains("supported arguments are"));
}

#[test]
fn typed_reads_reject_an_unrepresentable_take_and_invalid_projections() {
    let (_, field_types, _) = user_query_context(VECTOR_USER_SCHEMA);
    for args in [
        FindManyArgs {
            take: Some(i32::MIN),
            ..Default::default()
        },
        FindManyArgs {
            select: HashMap::from([("id".into(), false)]),
            ..Default::default()
        },
        FindManyArgs {
            select: HashMap::from([("missing".into(), true)]),
            ..Default::default()
        },
    ] {
        assert!(matches!(
            QueryArgs::from_find_many_args(&args, &field_types),
            Err(ProtocolError::InvalidParams(_))
        ));
    }
}

#[test]
fn a_skip_of_zero_is_no_skip() {
    let (relations, field_types, models) = user_query_context(VECTOR_USER_SCHEMA);
    let parse = |args| {
        QueryArgs::parse_with_context(
            Some(args),
            &relations,
            &field_types,
            SchemaContext::with_models(&models),
        )
        .expect("args should parse")
        .skip
    };
    assert_eq!(parse(json!({ "skip": 0 })), None);
    assert_eq!(parse(json!({ "skip": 1 })), Some(1));

    let typed = |skip| {
        let args = FindManyArgs {
            skip,
            ..Default::default()
        };
        QueryArgs::from_find_many_args(&args, &field_types)
            .expect("typed args should convert")
            .skip
    };
    assert_eq!(typed(Some(0)), None);
    assert_eq!(typed(Some(1)), Some(1));
}

#[test]
fn prisma_spelling_of_an_argument_names_the_engine_spelling() {
    let (relations, field_types, models) = user_query_context(VECTOR_USER_SCHEMA);

    let err = QueryArgs::parse_with_context(
        Some(json!({ "_take": 1 })),
        &relations,
        &field_types,
        SchemaContext::with_models(&models),
    )
    .expect_err("an underscore-prefixed args key should fail");
    assert!(err.to_string().contains("did you mean 'take'?"));
}

/// The Rust client hands the engine the payload `nautilus_core` builds from its
/// typed arguments, so that payload has to parse back here unchanged: the
/// `orderBy` list in the order it was written, a LIKE pattern with the escaping
/// it left with, and a relation predicate still reaching the child model.
#[test]
fn typed_arguments_round_trip_through_the_args_parser() {
    let schema = r#"
model User {
  id    Int    @id @default(autoincrement())
  name  String
  posts Post[]
}

model Post {
  id        Int     @id @default(autoincrement())
  published Boolean
  authorId  Int     @map("author_id")
  author    User    @relation(fields: [authorId], references: [id])
}
"#;
    let (relations, field_types, models) = user_query_context(schema);
    let pattern = r"%50\%\_off%";
    let typed = FindManyArgs {
        where_: Some(
            Expr::qualified_column("User", "name")
                .like_escape(Expr::param(Value::String(pattern.to_string())))
                .and(Expr::relation_some(
                    "posts",
                    "User",
                    "Post",
                    "author_id",
                    "id",
                    Expr::qualified_column("Post", "published").eq(Expr::param(true)),
                )),
        ),
        order_by: vec![
            OrderBy::new(
                nautilus_core::ColumnRef::qualified("User", "name"),
                OrderDir::Asc,
            ),
            OrderBy::new(
                nautilus_core::ColumnRef::qualified("User", "id"),
                OrderDir::Desc,
            ),
        ],
        take: Some(5),
        skip: Some(2),
        ..Default::default()
    };

    let payload = find_many_args_to_protocol_json(&typed).expect("typed args should serialize");
    let parsed = QueryArgs::parse_with_context(
        Some(payload),
        &relations,
        &field_types,
        SchemaContext::with_models(&models),
    )
    .expect("the serialized payload should parse");

    assert_eq!(parsed.take, Some(5));
    assert_eq!(parsed.skip, Some(2));
    assert_eq!(
        parsed
            .order_by
            .iter()
            .map(|order| (order.column.name(), order.direction))
            .collect::<Vec<_>>(),
        vec![("name", OrderDir::Asc), ("id", OrderDir::Desc)]
    );

    let filter = parsed.filter.as_ref().expect("filter missing");
    let (like, relation) = match filter {
        Expr::Binary {
            left,
            op: BinaryOp::And,
            right,
        } => (left.as_ref(), right.as_ref()),
        other => panic!("unexpected filter shape: {other:?}"),
    };

    match like {
        Expr::Binary {
            left,
            op: BinaryOp::LikeEscape,
            right,
        } => {
            assert!(matches!(left.as_ref(), Expr::Column(column) if column.name() == "name"));
            assert!(
                matches!(right.as_ref(), Expr::Param(Value::String(round_tripped)) if round_tripped == pattern)
            );
        }
        other => panic!("unexpected substring predicate: {other:?}"),
    }

    assert!(matches!(relation, Expr::Exists(_)));
    assert!(expr_contains_column(
        relation,
        &nautilus_core::ColumnRef::qualified("Post", "published")
    ));
}

/// A cursor value binds as the type of the key it names, as a `where` value
/// does: UUID-shaped text on a `String` key stays text, a timestamp on a
/// `DateTime` key becomes a datetime, and a `Uuid` key still gets a UUID.
#[test]
fn cursor_values_take_the_type_of_their_key() {
    let schema = r#"
model User {
  handle   String
  joinedAt DateTime @map("joined_at")
  ticket   Uuid

  @@id([handle, joinedAt, ticket])
}
"#;
    let (relations, field_types, models) = user_query_context(schema);
    let handle = "2bbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
    let ticket = "3ccccccc-cccc-4ccc-8ccc-cccccccccccc";

    let parsed = QueryArgs::parse_with_context(
        Some(json!({
            "cursor": {
                "handle": handle,
                "joinedAt": "2026-10-08T12:00:00Z",
                "ticket": ticket,
            },
            "take": 2,
        })),
        &relations,
        &field_types,
        SchemaContext::with_models(&models),
    )
    .expect("the cursor should parse");

    let cursor = parsed.cursor.expect("cursor missing");
    assert_eq!(cursor["handle"], Value::String(handle.to_string()));
    assert!(matches!(cursor["joinedAt"], Value::DateTime(_)));
    assert_eq!(
        cursor["ticket"],
        Value::Uuid(uuid::Uuid::parse_str(ticket).unwrap())
    );
}

const CASE_SCHEMA: &str = r#"
datasource db {
  provider   = "postgresql"
  url        = "postgres://localhost/test"
  extensions = [citext, ltree]
}

enum Role {
  ADMIN
  USER
}

model User {
  id       Int      @id
  email    String
  nick     String?  @map("nick_name")
  code     VarChar(8)
  initials Char(2)
  handle   Citext
  path     Ltree
  role     Role
  ref      Uuid
  joinedAt DateTime
  flags    Json
  active   Boolean
  posts    Post[]
}

model Post {
  id       Int    @id
  title    String @map("title_text")
  authorId Int
  author   User   @relation(fields: [authorId], references: [id])
}
"#;

fn case_filter(filter: serde_json::Value) -> Result<Expr, ProtocolError> {
    let (relations, field_types, models) = user_query_context(CASE_SCHEMA);
    parse_where_filter(
        &filter,
        &relations,
        &field_types,
        SchemaContext::with_models(&models),
    )
}

fn text(value: &str) -> Expr {
    Expr::Param(Value::String(value.to_string()))
}

#[test]
fn insensitive_mode_folds_both_sides_of_every_text_operator() {
    let email = || Expr::lower(Expr::column("email"));
    let folded = |value: &str| Expr::lower(text(value));
    let cases = [
        (json!({ "eq": "A@x.io" }), email().eq(folded("A@x.io"))),
        (json!({ "ne": "A" }), email().ne(folded("A"))),
        (json!({ "not": "A" }), email().ne(folded("A"))),
        (json!({ "gt": "M" }), email().gt(folded("M"))),
        (json!({ "gte": "M" }), email().ge(folded("M"))),
        (json!({ "lt": "M" }), email().lt(folded("M"))),
        (json!({ "lte": "M" }), email().le(folded("M"))),
        (
            json!({ "contains": "5%_Off" }),
            email().like_escape(folded(r"%5\%\_Off%")),
        ),
        (
            json!({ "startsWith": "Al" }),
            email().like_escape(folded("Al%")),
        ),
        (
            json!({ "endsWith": ".IO" }),
            email().like_escape(folded("%.IO")),
        ),
        (json!({ "like": "A_%" }), email().like_escape(folded("A_%"))),
        (
            json!({ "in": ["A", "b"] }),
            email().in_list(vec![folded("A"), folded("b")]),
        ),
        (
            json!({ "notIn": ["A"] }),
            email().not_in_list(vec![folded("A")]),
        ),
    ];
    for (mut operators, expected) in cases {
        let description = operators.to_string();
        operators["mode"] = json!("insensitive");
        assert_eq!(
            case_filter(json!({ "email": operators })).expect(&description),
            expected,
            "{description}"
        );
    }
}

#[test]
fn insensitive_mode_applies_to_every_operator_of_the_field() {
    assert_eq!(
        case_filter(json!({
            "nick": { "startsWith": "a", "isNull": false, "mode": "insensitive" }
        }))
        .unwrap(),
        Expr::lower(Expr::column("nick"))
            .like_escape(Expr::lower(text("a%")))
            .and(Expr::column("nick").is_not_null())
    );
    assert_eq!(
        case_filter(json!({ "nick": { "eq": null, "mode": "insensitive" } })).unwrap(),
        Expr::column("nick").is_null()
    );
}

#[test]
fn default_mode_is_the_plain_comparison() {
    for operators in [
        json!({ "contains": "Ab" }),
        json!({ "in": ["A", "b"] }),
        json!({ "eq": "A" }),
    ] {
        let mut with_mode = operators.clone();
        with_mode["mode"] = json!("default");
        assert_eq!(
            case_filter(json!({ "email": with_mode })).unwrap(),
            case_filter(json!({ "email": operators })).unwrap()
        );
    }
}

#[test]
fn insensitive_mode_takes_the_text_fields_only() {
    for field in ["email", "nick", "code", "initials", "handle"] {
        case_filter(json!({ field: { "eq": "ab", "mode": "insensitive" } }))
            .unwrap_or_else(|err| panic!("{field}: {err}"));
    }
    for (field, value) in [
        ("id", json!(1)),
        ("path", json!("top.a")),
        ("role", json!("ADMIN")),
        ("ref", json!("3ccccccc-cccc-4ccc-8ccc-cccccccccccc")),
        ("joinedAt", json!("2026-10-08T12:00:00")),
        ("flags", json!({ "a": 1 })),
        ("active", json!(true)),
    ] {
        let err =
            case_filter(json!({ field: { "eq": value, "mode": "insensitive" } })).expect_err(field);
        assert!(
            err.to_string().contains("only supported on String fields"),
            "{field}: {err}"
        );
        case_filter(json!({ field: { "eq": value, "mode": "default" } }))
            .unwrap_or_else(|err| panic!("{field}: {err}"));
    }
}

#[test]
fn mode_takes_one_of_its_two_names_and_an_operator() {
    for mode in [json!("INSENSITIVE"), json!(true), json!(null), json!("")] {
        let err = case_filter(json!({ "email": { "eq": "a", "mode": mode } }))
            .expect_err("an unknown mode");
        assert!(err.to_string().contains("mode must be"), "{err}");
    }
    assert!(case_filter(json!({ "email": { "mode": "insensitive" } })).is_err());
}

#[test]
fn insensitive_mode_reaches_relation_filters_and_having() {
    use nautilus_dialect::Dialect;

    let filter = case_filter(json!({
        "posts": { "some": { "title": { "contains": "Rust", "mode": "insensitive" } } }
    }))
    .unwrap();
    let select = nautilus_core::Select::from_table("User")
        .filter(filter)
        .build()
        .unwrap();
    let sql = nautilus_dialect::SqliteDialect
        .render_select(&select)
        .unwrap();
    assert!(
        sql.text
            .contains(r#"(LOWER("Post"."title_text") LIKE LOWER(?) ESCAPE '\')"#),
        "{}",
        sql.text
    );

    let ir = parse_ir(CASE_SCHEMA);
    let user = &ir.models["User"];
    let logical_to_db = crate::metadata::build_logical_to_db_map(user);
    let having = |having: serde_json::Value| {
        super::ordering::parse_having(
            &having,
            user,
            &logical_to_db,
            &["email".to_string()],
            super::EnumOrder::Ranked,
            nautilus_migrate::DatabaseProvider::Sqlite,
        )
    };
    having(json!({ "_max": { "email": { "startsWith": "a", "mode": "insensitive" } } }))
        .expect("the _max of a String field is text");
    having(json!({ "email": { "_min": { "gt": "a", "mode": "insensitive" } } }))
        .expect("the _min of a String field is text");
    having(json!({ "email": { "eq": "a", "mode": "insensitive" } }))
        .expect("a grouped String field");
    for rejected in [
        json!({ "_count": { "email": { "gt": 1, "mode": "insensitive" } } }),
        json!({ "_max": { "id": { "gt": 1, "mode": "insensitive" } } }),
        json!({ "id": { "_sum": { "gt": 1, "mode": "insensitive" } } }),
    ] {
        let err = having(rejected.clone()).expect_err(&rejected.to_string());
        assert!(err.to_string().contains("_min and _max"), "{err}");
    }
}

const PG_LIST_SCHEMA: &str = r#"
datasource db { provider = "postgresql" url = "postgresql://unused/unused" }
enum Role { ADMIN MEMBER }
type Address { city String }
model Player {
  id        Int          @id
  tags      String[]
  ranks     SmallInt[]   @map("rank_list")
  codes     VarChar(4)[]
  initials  Char(2)[]
  roles     Role[]
  scores    Float[]
  payloads  Json[]
  homes     Address[]
  owner     User?        @relation(fields: [ownerId], references: [id])
  ownerId   Int?
}
model User {
  id      Int      @id
  players Player[]
}
"#;

const SQLITE_LIST_SCHEMA: &str = r#"
datasource db { provider = "sqlite" url = "sqlite::memory:" }
model Player {
  id     Int        @id
  tags   String[]   @store(json)
  ranks  SmallInt[] @store(json)
  seen   DateTime[] @store(json)
  scores Float[]    @store(json)
}
"#;

fn list_filter(
    schema: &str,
    model: &str,
    filter: serde_json::Value,
) -> Result<Expr, ProtocolError> {
    let ir = parse_ir(schema);
    let model = &ir.models[model];
    let relations = crate::metadata::build_relation_map(model, &ir.models).unwrap();
    let fields = crate::metadata::build_field_type_map(model);
    parse_where_filter(
        &filter,
        &relations,
        &fields,
        SchemaContext::with_models(&ir.models),
    )
}

#[test]
fn list_operators_build_the_list_predicates() {
    let tags = || Expr::column("tags");
    let word = |value: &str| Value::String(value.to_string());
    let filter = |filter| list_filter(PG_LIST_SCHEMA, "Player", filter).unwrap();

    assert_eq!(
        filter(json!({ "tags": { "has": "rust" } })),
        Expr::list_has_every(tags(), vec![word("rust")])
    );
    assert_eq!(
        filter(json!({ "tags": { "hasEvery": ["rust", "go"] } })),
        Expr::list_has_every(tags(), vec![word("rust"), word("go")])
    );
    assert_eq!(
        filter(json!({ "tags": { "hasSome": ["rust", "go"] } })),
        Expr::list_has_some(tags(), vec![word("rust"), word("go")])
    );
    assert_eq!(
        filter(json!({ "tags": { "isEmpty": true } })),
        Expr::list_length(tags()).eq(Expr::param(0))
    );
    assert_eq!(
        filter(json!({ "tags": { "isEmpty": false } })),
        Expr::list_length(tags()).gt(Expr::param(0))
    );
    assert_eq!(
        filter(json!({ "tags": { "hasEvery": [] } })),
        Expr::list_length(tags()).ge(Expr::param(0)),
        "an empty hasEvery holds for every row, a NULL list included"
    );
    assert_eq!(
        filter(json!({ "tags": { "hasSome": [] } })),
        Expr::list_length(tags()).lt(Expr::param(0)),
        "an empty hasSome holds for no row"
    );
    assert_eq!(
        filter(json!({ "tags": { "has": "rust", "isEmpty": false } })),
        Expr::list_has_every(tags(), vec![word("rust")])
            .and(Expr::list_length(tags()).gt(Expr::param(0)))
    );
}

#[test]
fn native_list_elements_take_the_type_of_the_column() {
    let filter = |filter| list_filter(PG_LIST_SCHEMA, "Player", filter).unwrap();
    let named = |value: &str, type_name: &str| Value::Extension {
        value: value.to_string(),
        type_name: type_name.to_string(),
    };

    assert_eq!(
        filter(json!({ "rank_list": { "hasSome": [1, 2] } })),
        Expr::list_has_some(
            Expr::column("rank_list"),
            vec![named("1", "int2"), named("2", "int2")]
        )
    );
    assert_eq!(
        filter(json!({ "codes": { "has": "ab" } })),
        Expr::list_has_every(Expr::column("codes"), vec![named("ab", "varchar")])
    );
    assert_eq!(
        filter(json!({ "initials": { "has": "ab" } })),
        Expr::list_has_every(Expr::column("initials"), vec![named("ab", "bpchar")])
    );
    assert_eq!(
        filter(json!({ "roles": { "has": "ADMIN" } })),
        Expr::list_has_every(
            Expr::column("roles"),
            vec![Value::Enum {
                value: "ADMIN".to_string(),
                type_name: "role".to_string(),
            }]
        )
    );
    assert_eq!(
        filter(json!({ "scores": { "hasEvery": [1, 2.5] } })),
        Expr::list_has_every(
            Expr::column("scores"),
            vec![Value::F64(1.0), Value::F64(2.5)]
        )
    );
}

#[test]
fn json_list_elements_are_converted_as_a_write_converts_the_list() {
    let filter = |filter| list_filter(SQLITE_LIST_SCHEMA, "Player", filter).unwrap();

    assert_eq!(
        filter(json!({ "ranks": { "has": 3 } })),
        Expr::list_has_every(Expr::column("ranks"), vec![Value::I32(3)])
    );
    assert_eq!(
        filter(json!({ "seen": { "has": "2026-01-02T03:04:05Z" } })),
        Expr::list_has_every(
            Expr::column("seen"),
            vec![Value::String("2026-01-02T03:04:05Z".to_string())]
        ),
        "a JSON list keeps the spelling a write stored"
    );
    assert_eq!(
        filter(json!({ "scores": { "hasSome": [1, 2.5] } })),
        Expr::list_has_some(Expr::column("scores"), vec![Value::I32(1), Value::F64(2.5)])
    );
}

#[test]
fn list_operators_reach_relation_filters() {
    let expr = list_filter(
        PG_LIST_SCHEMA,
        "User",
        json!({ "players": { "some": { "tags": { "has": "rust" } } } }),
    )
    .unwrap();
    assert!(expr_contains_column(
        &expr,
        &nautilus_core::ColumnRef::qualified("Player", "tags")
    ));
}

#[test]
fn list_filters_reject_what_they_cannot_compare() {
    let rejected = |filter: serde_json::Value, expected: &str| {
        let err =
            list_filter(PG_LIST_SCHEMA, "Player", filter.clone()).expect_err(&filter.to_string());
        assert!(err.to_string().contains(expected), "{filter}: {err}");
    };

    rejected(
        json!({ "tags": ["rust"] }),
        "takes an object of the list operators",
    );
    rejected(
        json!({ "tags": "rust" }),
        "takes an object of the list operators",
    );
    rejected(
        json!({ "tags": null }),
        "takes an object of the list operators",
    );
    rejected(
        json!({ "tags": { "equals": ["rust"] } }),
        "Unknown operator 'equals'",
    );
    rejected(
        json!({ "tags": { "contains": "r" } }),
        "Unknown operator 'contains'",
    );
    rejected(json!({ "tags": {} }), "No valid operators found");
    rejected(
        json!({ "tags": { "hasEvery": "rust" } }),
        "hasEvery value must be an array",
    );
    rejected(
        json!({ "tags": { "isEmpty": "yes" } }),
        "isEmpty value must be a boolean",
    );
    rejected(
        json!({ "tags": { "has": null } }),
        "takes elements of the list, got null",
    );
    rejected(
        json!({ "tags": { "has": ["rust"] } }),
        "takes elements of the list",
    );
    rejected(json!({ "tags": { "hasSome": ["a", null] } }), "got null");
    rejected(json!({ "rank_list": { "has": 70000 } }), "SmallInt");
    rejected(
        json!({ "roles": { "has": "OWNER" } }),
        "not a variant of enum Role",
    );
    rejected(json!({ "payloads": { "has": 1 } }), "it takes only isEmpty");
    rejected(
        json!({ "homes": { "hasSome": [] } }),
        "it takes only isEmpty",
    );

    assert!(
        list_filter(
            PG_LIST_SCHEMA,
            "Player",
            json!({ "payloads": { "isEmpty": true } })
        )
        .is_ok()
    );
    assert!(
        list_filter(
            PG_LIST_SCHEMA,
            "Player",
            json!({ "homes": { "isEmpty": false } })
        )
        .is_ok()
    );
}

const COUNTED_SCHEMA: &str = r#"
model User {
  id      Int      @id @default(autoincrement())
  posts   Post[]
  profile Profile?
}

model Profile {
  id     Int  @id
  userId Int  @unique
  user   User @relation(fields: [userId], references: [id])
}

model Post {
  id       Int    @id @default(autoincrement())
  title    String @map("post_title")
  authorId Int
  author   User   @relation(fields: [authorId], references: [id])
}
"#;

fn parse_counted(args: serde_json::Value) -> Result<QueryArgs, ProtocolError> {
    let (relations, field_types, models) = user_query_context(COUNTED_SCHEMA);
    QueryArgs::parse_with_context(
        Some(args),
        &relations,
        &field_types,
        SchemaContext::with_models(&models),
    )
}

#[test]
fn include_count_parses_every_relation_or_the_listed_ones() {
    let args = parse_counted(json!({ "include": { "_count": true } })).unwrap();
    assert!(matches!(args.counts, RelationCounts::All));
    assert!(args.include.is_empty() && args.select.is_empty());

    let args = parse_counted(json!({
        "include": { "posts": { "include": {} }, "_count": { "select": {
            "posts": { "where": { "title": "a" } }
        } } }
    }))
    .unwrap();
    let RelationCounts::Only(counted) = &args.counts else {
        panic!("expected the listed relations, got {:?}", args.counts);
    };
    assert_eq!(counted.len(), 1);
    assert_eq!(counted[0].relation, "posts");
    assert!(expr_contains_column(
        counted[0].where_.as_ref().unwrap(),
        &nautilus_core::ColumnRef::qualified("Post", "post_title")
    ));
    assert!(args.include.contains_key("posts"));

    let args = parse_counted(json!({ "include": { "_count": { "select": { "posts": false } } } }))
        .unwrap();
    assert!(args.counts.is_none());
}

#[test]
fn a_select_of_count_alone_still_projects_only_the_key() {
    let args = parse_counted(json!({ "select": { "_count": true } })).unwrap();
    assert!(matches!(args.counts, RelationCounts::All));
    assert_eq!(args.select, ["_count".to_string()].into_iter().collect());

    let args = parse_counted(json!({ "select": { "id": true, "_count": false } })).unwrap();
    assert!(args.counts.is_none());
    assert_eq!(args.select, ["id".to_string()].into_iter().collect());
}

#[test]
fn nested_include_counts_belong_to_the_child_rows() {
    let args = parse_counted(json!({
        "include": { "posts": { "include": { "_count": true } } }
    }))
    .unwrap();
    assert!(args.counts.is_none());
    assert!(matches!(args.include["posts"].counts, RelationCounts::All));
    assert!(args.include["posts"].nested.is_empty());
}

#[test]
fn order_by_a_relation_count_names_the_relation() {
    let args = parse_counted(json!({
        "orderBy": [{ "posts": { "_count": "desc" } }, { "id": "asc" }]
    }))
    .unwrap();
    assert_eq!(args.order_by[0].counted_relation(), Some("posts"));
    assert_eq!(args.order_by[0].direction, nautilus_core::OrderDir::Desc);
    assert_eq!(args.order_by[1].counted_relation(), None);

    for (order, expected) in [
        (
            json!({ "profile": { "_count": "asc" } }),
            "counts to-many relations only",
        ),
        (
            json!({ "nope": { "_count": "asc" } }),
            "unknown relation 'nope'",
        ),
        (
            json!({ "posts": { "_count": "asc", "_sum": "asc" } }),
            "{\"_count\": direction}",
        ),
    ] {
        let error = parse_counted(json!({ "orderBy": [order] })).unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
    }
}

#[test]
fn counts_of_a_to_one_or_unknown_relation_are_refused() {
    for (args, expected) in [
        (
            json!({ "include": { "_count": { "select": { "profile": true } } } }),
            "include._count counts to-many relations only",
        ),
        (
            json!({ "select": { "_count": { "select": { "nope": true } } } }),
            "select._count names unknown relation 'nope'",
        ),
        (
            json!({ "select": { "id": true }, "include": { "_count": true } }),
            "cannot be used together",
        ),
    ] {
        let error = parse_counted(args).unwrap_err();
        assert!(
            matches!(error, ProtocolError::InvalidParams(_)),
            "{error:?}"
        );
        assert!(error.to_string().contains(expected), "{error}");
    }
}
