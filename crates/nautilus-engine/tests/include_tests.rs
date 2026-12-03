mod common;

use common::{call_rpc_json, call_rpc_response, sqlite_state};
use std::collections::HashMap;

use nautilus_core::{Column, FindManyArgs, FindUniqueArgs, IncludeRelation, OrderBy};
use nautilus_engine::handlers;
use nautilus_protocol::{MIN_PROTOCOL_VERSION, PROTOCOL_VERSION, QUERY_CREATE, QUERY_FIND_MANY};
use serde_json::json;

fn schema_source() -> &'static str {
    r#"
datasource db {
  provider = "sqlite"
  url      = "sqlite::memory:"
}

model User {
  id    Int    @id @default(autoincrement())
  email String
  posts Post[]
}

model Post {
  id       Int       @id @default(autoincrement()) @map("post_id")
  title    String
  sort     Int       @map("sort_index")
  authorId Int       @map("author_id")
  author   User      @relation(fields: [authorId], references: [id])
  comments Comment[]

  @@map("blog_posts")
}

model Comment {
  id     Int    @id @default(autoincrement()) @map("comment_id")
  body   String
  sort   Int    @map("sort_index")
  postId Int    @map("post_id")
  post   Post   @relation(fields: [postId], references: [id])

  @@map("post_comments")
}
"#
}

#[tokio::test]
async fn include_pagination_rejects_non_integers_and_out_of_range_values() {
    let (state, _dir) = sqlite_state("include-invalid-pagination", schema_source()).await;
    for (field, value) in [
        ("take", json!("1")),
        ("take", json!(1.5)),
        ("take", json!(4_294_967_297_i64)),
        ("take", json!(i32::MIN)),
        ("skip", json!(-1)),
        ("skip", json!(4_294_967_296_i64)),
    ] {
        let response = call_rpc_response(
            &state,
            QUERY_FIND_MANY,
            json!({
                "protocolVersion": PROTOCOL_VERSION, "model": "User",
                "args": {"include": {"posts": {field: value}}}
            }),
        )
        .await;
        let error = response
            .error
            .expect("invalid include pagination must fail");
        assert_eq!(
            error.code,
            nautilus_protocol::error::ERR_INVALID_REQUEST_PARAMS
        );
        assert!(
            error.message.contains(&format!("include.posts.{field}")),
            "{}",
            error.message
        );
    }
}

#[tokio::test]
async fn array_includes_apply_ordering_and_pagination_before_json_serialization() {
    let (state, temp_dir) = sqlite_state("include-tests", schema_source()).await;

    let created_user = call_rpc_json(
        &state,
        QUERY_CREATE,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "User",
            "data": { "email": "alice@example.com" }
        }),
    )
    .await;
    let user_id = created_user["data"][0]["User__id"]
        .as_i64()
        .expect("user id should be present");

    for (title, sort) in [("first", 1), ("second", 2), ("third", 3)] {
        let created_post = call_rpc_json(
            &state,
            QUERY_CREATE,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "model": "Post",
                "data": {
                    "title": title,
                    "sort": sort,
                    "authorId": user_id
                }
            }),
        )
        .await;
        let post_id = created_post["data"][0]["blog_posts__post_id"]
            .as_i64()
            .expect("post id should be present");

        for (body, comment_sort) in [
            (format!("{title}-low"), 1),
            (format!("{title}-mid"), 2),
            (format!("{title}-high"), 3),
        ] {
            let _created_comment = call_rpc_json(
                &state,
                QUERY_CREATE,
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "model": "Comment",
                    "data": {
                        "body": body,
                        "sort": comment_sort,
                        "postId": post_id
                    }
                }),
            )
            .await;
        }
    }

    let found = call_rpc_json(
        &state,
        QUERY_FIND_MANY,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "User",
            "args": {
                "where": { "id": user_id },
                "include": {
                    "posts": {
                        "orderBy": [{ "sort": "desc" }],
                        "skip": 1,
                        "take": 1,
                        "include": {
                            "comments": {
                                "orderBy": [{ "sort": "desc" }],
                                "skip": 1,
                                "take": 1
                            }
                        }
                    }
                }
            }
        }),
    )
    .await;

    let rows = found["data"]
        .as_array()
        .expect("find_many should return rows");
    assert_eq!(rows.len(), 1);

    let posts = rows[0]["posts_json"]
        .as_array()
        .expect("posts include should be a JSON array");
    assert_eq!(posts.len(), 1, "posts include should honor take/skip");
    assert_eq!(posts[0]["title"], json!("second"));
    assert_eq!(posts[0]["sort"], json!(2));
    assert!(
        posts[0].get("blog_posts__sort_index").is_none(),
        "included rows should use logical field names inside JSON payloads: {:?}",
        posts[0]
    );

    let comments = posts[0]["comments_json"]
        .as_array()
        .expect("nested comments include should be a JSON array");
    assert_eq!(comments.len(), 1, "nested include should honor take/skip");
    assert_eq!(comments[0]["body"], json!("second-mid"));
    assert_eq!(comments[0]["sort"], json!(2));

    for spec in [
        json!({"take": -2, "orderBy": [{"sort": "asc"}]}),
        json!({"take": -2}),
    ] {
        let found = call_rpc_json(
            &state,
            QUERY_FIND_MANY,
            json!({
                "protocolVersion": PROTOCOL_VERSION, "model": "User",
                "args": {"where": {"id": user_id}, "include": {"posts": spec}}
            }),
        )
        .await;
        let titles: Vec<_> = found["data"][0]["posts_json"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["title"].as_str().unwrap())
            .collect();
        assert_eq!(titles, ["second", "third"]);
    }

    drop(state);
    drop(temp_dir);
}

#[tokio::test]
async fn typed_find_many_includes_bypass_rpc_and_preserve_include_semantics() {
    let (state, temp_dir) = sqlite_state("include-tests", schema_source()).await;

    let created_user = call_rpc_json(
        &state,
        QUERY_CREATE,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "User",
            "data": { "email": "alice@example.com" }
        }),
    )
    .await;
    let user_id = created_user["data"][0]["User__id"]
        .as_i64()
        .expect("user id should be present");

    for (title, sort) in [("first", 1), ("second", 2), ("third", 3)] {
        let created_post = call_rpc_json(
            &state,
            QUERY_CREATE,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "model": "Post",
                "data": {
                    "title": title,
                    "sort": sort,
                    "authorId": user_id
                }
            }),
        )
        .await;
        let post_id = created_post["data"][0]["blog_posts__post_id"]
            .as_i64()
            .expect("post id should be present");

        for (body, comment_sort) in [
            (format!("{title}-low"), 1),
            (format!("{title}-mid"), 2),
            (format!("{title}-high"), 3),
        ] {
            let _created_comment = call_rpc_json(
                &state,
                QUERY_CREATE,
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "model": "Comment",
                    "data": {
                        "body": body,
                        "sort": comment_sort,
                        "postId": post_id
                    }
                }),
            )
            .await;
        }
    }

    let rows = handlers::handle_find_many_typed(
        &state,
        "User",
        &FindManyArgs {
            where_: Some(Column::<i64>::new("User", "id").eq(user_id)),
            include: HashMap::from([(
                "posts".to_string(),
                IncludeRelation::plain()
                    .with_order_by(OrderBy::desc(nautilus_core::ColumnRef::new("sort")))
                    .with_skip(1)
                    .with_take(1)
                    .with_include(
                        "comments",
                        IncludeRelation::plain()
                            .with_order_by(OrderBy::desc(nautilus_core::ColumnRef::new("sort")))
                            .with_skip(1)
                            .with_take(1),
                    ),
            )]),
            ..Default::default()
        },
        None,
    )
    .await
    .expect("typed findMany should succeed");

    assert_eq!(rows.len(), 1);

    let posts = rows[0]
        .get("posts_json")
        .expect("posts include should be present")
        .to_json_plain();
    let posts = posts
        .as_array()
        .expect("posts include should be a JSON array");
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0]["title"], json!("second"));
    assert_eq!(posts[0]["sort"], json!(2));
    assert!(posts[0].get("blog_posts__sort_index").is_none());

    let comments = posts[0]["comments_json"]
        .as_array()
        .expect("nested comments include should be a JSON array");
    assert_eq!(comments.len(), 1);
    assert_eq!(comments[0]["body"], json!("second-mid"));
    assert_eq!(comments[0]["sort"], json!(2));

    drop(state);
    drop(temp_dir);
}

#[tokio::test]
async fn typed_find_unique_uses_specialized_projection_path() {
    let (state, temp_dir) = sqlite_state("include-tests", schema_source()).await;

    let created_user = call_rpc_json(
        &state,
        QUERY_CREATE,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "User",
            "data": { "email": "alice@example.com" }
        }),
    )
    .await;
    let user_id = created_user["data"][0]["User__id"]
        .as_i64()
        .expect("user id should be present");

    let created_post = call_rpc_json(
        &state,
        QUERY_CREATE,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "Post",
            "data": {
                "title": "projected",
                "sort": 7,
                "authorId": user_id
            }
        }),
    )
    .await;
    let post_id = created_post["data"][0]["blog_posts__post_id"]
        .as_i64()
        .expect("post id should be present");

    let rows = handlers::handle_find_unique_typed(
        &state,
        "Post",
        &FindUniqueArgs::new(Column::<i64>::new("blog_posts", "post_id").eq(post_id))
            .with_select("title"),
        None,
    )
    .await
    .expect("typed findUnique should succeed");

    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].len(),
        2,
        "projection should keep only PK + selected field"
    );
    assert_eq!(
        rows[0].get("blog_posts__post_id"),
        Some(&nautilus_core::Value::I64(post_id))
    );
    assert_eq!(
        rows[0].get("blog_posts__title"),
        Some(&nautilus_core::Value::String("projected".to_string()))
    );
    assert!(
        rows[0].get("blog_posts__sort_index").is_none(),
        "non-selected scalar fields should stay out of the specialized findUnique projection"
    );
    assert!(
        rows[0].get("blog_posts__author_id").is_none(),
        "non-selected foreign keys should stay out of the specialized findUnique projection"
    );

    drop(state);
    drop(temp_dir);
}

#[tokio::test]
async fn multiple_includes_append_columns_in_deterministic_order() {
    let (state, temp_dir) = sqlite_state("include-tests-order", schema_source()).await;

    let created_user = call_rpc_json(
        &state,
        QUERY_CREATE,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "User",
            "data": { "email": "alice@example.com" }
        }),
    )
    .await;
    let user_id = created_user["data"][0]["User__id"]
        .as_i64()
        .expect("user id should be present");

    let created_post = call_rpc_json(
        &state,
        QUERY_CREATE,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "Post",
            "data": { "title": "ordered", "sort": 1, "authorId": user_id }
        }),
    )
    .await;
    let post_id = created_post["data"][0]["blog_posts__post_id"]
        .as_i64()
        .expect("post id should be present");
    let _ = call_rpc_json(
        &state,
        QUERY_CREATE,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "Comment",
            "data": { "body": "c1", "sort": 1, "postId": post_id }
        }),
    )
    .await;

    let rows = handlers::handle_find_many_typed(
        &state,
        "Post",
        &FindManyArgs {
            include: HashMap::from([
                ("comments".to_string(), IncludeRelation::plain()),
                ("author".to_string(), IncludeRelation::plain()),
            ]),
            ..Default::default()
        },
        None,
    )
    .await
    .expect("typed findMany should succeed");

    assert_eq!(rows.len(), 1);
    let columns = rows[0].len();
    assert_eq!(
        rows[0].column_name(columns - 2),
        Some("author_json"),
        "include columns should be appended in sorted field-name order"
    );
    assert_eq!(rows[0].column_name(columns - 1), Some("comments_json"));

    drop(state);
    drop(temp_dir);
}

#[tokio::test]
async fn array_includes_batch_children_across_multiple_parents() {
    let (state, temp_dir) = sqlite_state("include-tests-batch", schema_source()).await;

    let mut user_ids: Vec<i64> = Vec::new();
    for email in ["alice@example.com", "bob@example.com", "carol@example.com"] {
        let created_user = call_rpc_json(
            &state,
            QUERY_CREATE,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "model": "User",
                "data": { "email": email }
            }),
        )
        .await;
        user_ids.push(
            created_user["data"][0]["User__id"]
                .as_i64()
                .expect("user id should be present"),
        );
    }

    // Bob (idx 1) gets no posts so we exercise the empty-children branch too.
    let posts_per_user: Vec<Vec<(&str, i32)>> = vec![
        vec![("alice-1", 1), ("alice-2", 2)],
        vec![],
        vec![("carol-1", 1)],
    ];

    for (user_id, posts) in user_ids.iter().zip(posts_per_user.iter()) {
        for (title, sort) in posts {
            let created_post = call_rpc_json(
                &state,
                QUERY_CREATE,
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "model": "Post",
                    "data": {
                        "title": title,
                        "sort": sort,
                        "authorId": user_id
                    }
                }),
            )
            .await;
            let post_id = created_post["data"][0]["blog_posts__post_id"]
                .as_i64()
                .expect("post id should be present");
            let _ = call_rpc_json(
                &state,
                QUERY_CREATE,
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "model": "Comment",
                    "data": {
                        "body": format!("{title}-comment"),
                        "sort": 1,
                        "postId": post_id
                    }
                }),
            )
            .await;
        }
    }

    let found = call_rpc_json(
        &state,
        QUERY_FIND_MANY,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "User",
            "args": {
                "orderBy": [{ "id": "asc" }],
                "include": {
                    "posts": {
                        "orderBy": [{ "sort": "asc" }],
                        "include": { "comments": {} }
                    }
                }
            }
        }),
    )
    .await;

    let rows = found["data"]
        .as_array()
        .expect("find_many should return rows");
    assert_eq!(rows.len(), 3);

    let alice_posts = rows[0]["posts_json"].as_array().unwrap();
    assert_eq!(alice_posts.len(), 2);
    assert_eq!(alice_posts[0]["title"], json!("alice-1"));
    assert_eq!(alice_posts[1]["title"], json!("alice-2"));
    assert_eq!(
        alice_posts[0]["comments_json"].as_array().unwrap()[0]["body"],
        json!("alice-1-comment"),
        "nested batched include should attach the right comments to each post"
    );

    let bob_posts = rows[1]["posts_json"].as_array().unwrap();
    assert!(
        bob_posts.is_empty(),
        "parent without children should get an empty array, not a sibling's data"
    );

    let carol_posts = rows[2]["posts_json"].as_array().unwrap();
    assert_eq!(carol_posts.len(), 1);
    assert_eq!(carol_posts[0]["title"], json!("carol-1"));

    drop(state);
    drop(temp_dir);
}

/// Per-parent pagination (`take` on the include node) across multiple parents:
/// the batched query windows each parent independently, and every parent must
/// still get exactly its own slice, in parent order.
#[tokio::test]
async fn per_parent_pagination_keeps_rows_aligned_across_parents() {
    let (state, temp_dir) = sqlite_state("include-tests-buffered", schema_source()).await;

    let mut user_ids: Vec<i64> = Vec::new();
    for email in ["a@example.com", "b@example.com", "c@example.com"] {
        let created_user = call_rpc_json(
            &state,
            QUERY_CREATE,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "model": "User",
                "data": { "email": email }
            }),
        )
        .await;
        user_ids.push(created_user["data"][0]["User__id"].as_i64().unwrap());
    }

    for (idx, user_id) in user_ids.iter().enumerate() {
        for sort in 1..=3 {
            let _ = call_rpc_json(
                &state,
                QUERY_CREATE,
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "model": "Post",
                    "data": {
                        "title": format!("user{idx}-post{sort}"),
                        "sort": sort,
                        "authorId": user_id
                    }
                }),
            )
            .await;
        }
    }

    let found = call_rpc_json(
        &state,
        QUERY_FIND_MANY,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "User",
            "args": {
                "orderBy": [{ "id": "asc" }],
                "include": {
                    "posts": {
                        "orderBy": [{ "sort": "desc" }],
                        "take": 1
                    }
                }
            }
        }),
    )
    .await;

    let rows = found["data"].as_array().expect("rows expected");
    assert_eq!(rows.len(), 3);
    for (idx, row) in rows.iter().enumerate() {
        let posts = row["posts_json"].as_array().unwrap();
        assert_eq!(posts.len(), 1, "take=1 must apply per parent");
        assert_eq!(
            posts[0]["title"],
            json!(format!("user{idx}-post3")),
            "each parent must get its own top post, in parent order"
        );
    }

    drop(state);
    drop(temp_dir);
}

/// `take` + `skip` + a child `where` on an array include: the window must count
/// rows per parent, after the filter, and leave a parent whose filtered children
/// fall entirely inside `skip` with an empty array rather than a sibling's rows.
#[tokio::test]
async fn per_parent_take_and_skip_window_each_parent_independently() {
    let (state, temp_dir) = sqlite_state("include-tests-window", schema_source()).await;

    let mut user_ids: Vec<i64> = Vec::new();
    for email in ["a@example.com", "b@example.com", "c@example.com"] {
        let created_user = call_rpc_json(
            &state,
            QUERY_CREATE,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "model": "User",
                "data": { "email": email }
            }),
        )
        .await;
        user_ids.push(created_user["data"][0]["User__id"].as_i64().unwrap());
    }

    // The third user gets a single matching post, so `skip: 1` empties it out.
    let post_counts = [4, 4, 1];
    for (idx, (user_id, count)) in user_ids.iter().zip(post_counts.iter()).enumerate() {
        for sort in 1..=*count {
            let _ = call_rpc_json(
                &state,
                QUERY_CREATE,
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "model": "Post",
                    "data": {
                        "title": format!("user{idx}-post{sort}"),
                        "sort": sort,
                        "authorId": user_id
                    }
                }),
            )
            .await;
        }
        // Excluded by the include filter: it must not consume a window slot.
        let _ = call_rpc_json(
            &state,
            QUERY_CREATE,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "model": "Post",
                "data": {
                    "title": format!("user{idx}-draft"),
                    "sort": 99,
                    "authorId": user_id
                }
            }),
        )
        .await;
    }

    let found = call_rpc_json(
        &state,
        QUERY_FIND_MANY,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "User",
            "args": {
                "orderBy": [{ "id": "asc" }],
                "include": {
                    "posts": {
                        "where": { "sort": { "lt": 99 } },
                        "orderBy": [{ "sort": "asc" }],
                        "skip": 1,
                        "take": 2
                    }
                }
            }
        }),
    )
    .await;

    let rows = found["data"].as_array().expect("rows expected");
    assert_eq!(rows.len(), 3);

    for (idx, row) in rows.iter().take(2).enumerate() {
        let posts = row["posts_json"].as_array().unwrap();
        assert_eq!(
            posts.len(),
            2,
            "take/skip must count rows within each parent, not across the batch"
        );
        assert_eq!(posts[0]["title"], json!(format!("user{idx}-post2")));
        assert_eq!(posts[1]["title"], json!(format!("user{idx}-post3")));
    }

    assert!(
        rows[2]["posts_json"].as_array().unwrap().is_empty(),
        "a parent whose children are all skipped must get an empty array"
    );

    drop(state);
    drop(temp_dir);
}

/// Includes inside a transaction must stay on the transaction's connection:
/// the hydration runs sequentially there, and rows created inside the (not
/// yet committed) transaction must be visible to the child queries.
#[tokio::test]
async fn includes_inside_transaction_load_sequentially_on_tx_connection() {
    use nautilus_protocol::{TRANSACTION_COMMIT, TRANSACTION_START};

    let (state, temp_dir) = sqlite_state("include-tests-tx", schema_source()).await;

    let started = call_rpc_json(
        &state,
        TRANSACTION_START,
        json!({ "protocolVersion": PROTOCOL_VERSION, "timeoutMs": 5000 }),
    )
    .await;
    let tx_id = started["id"].as_str().expect("transaction id").to_string();

    let created_user = call_rpc_json(
        &state,
        QUERY_CREATE,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "User",
            "data": { "email": "tx@example.com" },
            "transactionId": tx_id
        }),
    )
    .await;
    let user_id = created_user["data"][0]["User__id"].as_i64().unwrap();

    let created_post = call_rpc_json(
        &state,
        QUERY_CREATE,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "Post",
            "data": { "title": "tx-post", "sort": 1, "authorId": user_id },
            "transactionId": tx_id
        }),
    )
    .await;
    let post_id = created_post["data"][0]["blog_posts__post_id"]
        .as_i64()
        .unwrap();
    let _ = call_rpc_json(
        &state,
        QUERY_CREATE,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "Comment",
            "data": { "body": "tx-comment", "sort": 1, "postId": post_id },
            "transactionId": tx_id
        }),
    )
    .await;

    let found = call_rpc_json(
        &state,
        QUERY_FIND_MANY,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "Post",
            "args": {
                "include": { "author": {}, "comments": {} }
            },
            "transactionId": tx_id
        }),
    )
    .await;

    let rows = found["data"].as_array().expect("rows expected");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["author_json"]["email"], json!("tx@example.com"));
    assert_eq!(
        rows[0]["comments_json"].as_array().unwrap()[0]["body"],
        json!("tx-comment")
    );

    let _ = call_rpc_json(
        &state,
        TRANSACTION_COMMIT,
        json!({ "protocolVersion": PROTOCOL_VERSION, "id": tx_id }),
    )
    .await;

    drop(state);
    drop(temp_dir);
}

#[tokio::test]
async fn includes_load_for_more_parents_than_one_statement_can_bind() {
    let schema = r#"
datasource db {
  provider = "sqlite"
  url      = "sqlite::memory:"
}

model Author {
  id    Int    @id
  posts Post[]
}

model Post {
  id       Int    @id
  authorId Int
  author   Author @relation(fields: [authorId], references: [id])
}
"#;
    let (state, temp_dir) = common::sqlite_state("include-bind-limit", schema).await;
    let authors: Vec<_> = (0..33_000)
        .map(|id| serde_json::json!({ "id": id }))
        .collect();
    let posts: Vec<_> = [0, 16_500, 32_999]
        .iter()
        .map(|&id| serde_json::json!({ "id": id, "authorId": id }))
        .collect();
    for (model, data) in [("Author", authors), ("Post", posts)] {
        let response = common::call_rpc_response(
            &state,
            nautilus_protocol::QUERY_CREATE_MANY,
            serde_json::json!({ "protocolVersion": nautilus_protocol::PROTOCOL_VERSION, "model": model, "data": data }),
        )
        .await;
        assert!(response.error.is_none(), "{model}: {:?}", response.error);
    }

    let response = common::call_rpc_response(
        &state,
        nautilus_protocol::QUERY_FIND_MANY,
        serde_json::json!({
            "protocolVersion": nautilus_protocol::PROTOCOL_VERSION,
            "model": "Author",
            "args": { "include": { "posts": true }, "orderBy": [{ "id": "asc" }] }
        }),
    )
    .await;
    let result = response
        .result
        .unwrap_or_else(|| panic!("{:?}", response.error));
    let body = common::keyed_result(serde_json::from_slice(result.as_bytes()).unwrap());
    let rows = body["data"].as_array().expect("rows");
    assert_eq!(rows.len(), 33_000);
    let with_posts: Vec<_> = rows
        .iter()
        .filter(|row| {
            row["posts_json"]
                .as_array()
                .is_some_and(|posts| !posts.is_empty())
        })
        .map(|row| row["Author__id"].as_i64().unwrap())
        .collect();
    assert_eq!(with_posts, vec![0, 16_500, 32_999]);

    drop(state);
    drop(temp_dir);
}

/// The text of a successful reply's result.
async fn result_text(
    state: &nautilus_engine::EngineState,
    method: &str,
    params: serde_json::Value,
) -> String {
    let response = common::call_rpc_response(state, method, params).await;
    let result = response
        .result
        .unwrap_or_else(|| panic!("{method} failed: {:?}", response.error));
    String::from_utf8(result.as_bytes().to_vec()).expect("the result is UTF-8")
}

#[tokio::test]
async fn a_child_column_whose_name_ends_in_json_is_written_once() {
    let schema = r#"
datasource db {
  provider = "sqlite"
  url      = "sqlite::memory:"
}

model Author {
  id    Int    @id
  posts Post[]
}

model Post {
  id          Int    @id
  payloadJson String @map("payload_json")
  authorId    Int
  author      Author @relation(fields: [authorId], references: [id])
}
"#;
    let (state, temp_dir) = common::sqlite_state("include-json-column", schema).await;
    for (model, data) in [
        ("Author", json!({ "id": 1 })),
        (
            "Post",
            json!({ "id": 2, "payloadJson": "{}", "authorId": 1 }),
        ),
    ] {
        call_rpc_json(
            &state,
            QUERY_CREATE,
            json!({ "protocolVersion": PROTOCOL_VERSION, "model": model, "data": data }),
        )
        .await;
    }
    let find = |version: u32| {
        json!({
            "protocolVersion": version,
            "model": "Author",
            "args": { "include": { "posts": true } }
        })
    };

    assert_eq!(
        result_text(&state, QUERY_FIND_MANY, find(MIN_PROTOCOL_VERSION)).await,
        r#"{"data":[{"Author__id":1,"posts_json":[{"id":2,"payloadJson":"{}","authorId":1}]}]}"#
    );
    let handlers::EmbeddedResponse::Rows(rows) =
        common::call_embedded(&state, QUERY_FIND_MANY, find(PROTOCOL_VERSION)).await
    else {
        panic!("an embedded findMany answers with rows");
    };
    assert_eq!(
        serde_json::to_string(&rows[0].get("posts_json").unwrap().to_json_plain()).unwrap(),
        r#"[{"id":2,"payloadJson":"{}","authorId":1}]"#
    );

    drop(state);
    drop(temp_dir);
}

#[tokio::test]
async fn an_include_without_children_still_describes_its_nested_columns() {
    let (state, temp_dir) = sqlite_state("include-no-children", schema_source()).await;
    call_rpc_json(
        &state,
        QUERY_CREATE,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "User",
            "data": { "email": "alice@example.com" }
        }),
    )
    .await;
    let find = |version: u32| {
        json!({
            "protocolVersion": version,
            "model": "User",
            "args": { "include": { "posts": { "include": { "comments": true } } } }
        })
    };

    assert_eq!(
        result_text(&state, QUERY_FIND_MANY, find(PROTOCOL_VERSION)).await,
        concat!(
            r#"{"columns":["User__id","User__email","#,
            r#"{"name":"posts_json","many":true,"columns":["id","title","sort","authorId","#,
            r#"{"name":"comments_json","many":true,"columns":["id","body","sort","postId"]}]}],"#,
            r#""rows":[[1,"alice@example.com",[]]]}"#,
        )
    );
    assert_eq!(
        result_text(&state, QUERY_FIND_MANY, find(MIN_PROTOCOL_VERSION)).await,
        r#"{"data":[{"User__id":1,"User__email":"alice@example.com","posts_json":[]}]}"#
    );

    drop(state);
    drop(temp_dir);
}

#[tokio::test]
async fn the_per_parent_fallback_keeps_each_parents_nested_children() {
    let (state, temp_dir) = sqlite_state("include-fallback-nested", schema_source()).await;
    for email in ["alice@example.com", "bob@example.com"] {
        call_rpc_json(
            &state,
            QUERY_CREATE,
            json!({ "protocolVersion": PROTOCOL_VERSION, "model": "User", "data": { "email": email } }),
        )
        .await;
    }
    for (title, author) in [("a1", 1), ("b1", 2), ("a2", 1)] {
        call_rpc_json(
            &state,
            QUERY_CREATE,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "model": "Post",
                "data": { "title": title, "sort": 0, "authorId": author }
            }),
        )
        .await;
    }

    let found = call_rpc_json(
        &state,
        QUERY_FIND_MANY,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "Post",
            "args": {
                "orderBy": [{ "id": "asc" }],
                "include": {
                    "author": {
                        "skip": 0,
                        "include": { "posts": { "orderBy": [{ "id": "asc" }] } }
                    }
                }
            }
        }),
    )
    .await;

    let summary: Vec<(String, String, Vec<String>)> = found["data"]
        .as_array()
        .expect("rows")
        .iter()
        .map(|row| {
            let author = &row["author_json"];
            (
                row["blog_posts__title"].as_str().unwrap().to_string(),
                author["email"].as_str().unwrap().to_string(),
                author["posts_json"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|post| post["title"].as_str().unwrap().to_string())
                    .collect(),
            )
        })
        .collect();
    let titles = |titles: &[&str]| titles.iter().map(|t| t.to_string()).collect::<Vec<_>>();
    assert_eq!(
        summary,
        vec![
            (
                "a1".into(),
                "alice@example.com".into(),
                titles(&["a1", "a2"])
            ),
            ("b1".into(), "bob@example.com".into(), titles(&["b1"])),
            (
                "a2".into(),
                "alice@example.com".into(),
                titles(&["a1", "a2"])
            ),
        ]
    );

    drop(state);
    drop(temp_dir);
}
