use super::{assert_user, common, data, fixture, user_value};
use nautilus_client::{EngineMode, FromRow, User, UserCountArgs, UserRelationCount};
use nautilus_connector::Row;
use nautilus_core::{
    Expr, FindManyArgs, FindUniqueArgs, IncludeRelation, OrderBy, OrderDir, RelationCount,
    RelationCounts,
};
use nautilus_engine::{
    handlers::{self, EmbeddedResponse},
    EngineState,
};
use nautilus_protocol::{ProtocolError, RpcError, RpcRequest, PROTOCOL_VERSION};
use serde_json::{json, Value};

fn params(model: &str) -> Value {
    json!({"protocolVersion": PROTOCOL_VERSION, "model": model})
}

fn request(method: &str, params: &Value) -> RpcRequest {
    RpcRequest {
        jsonrpc: "2.0".into(),
        id: Some(nautilus_protocol::RpcId::Number(17)),
        method: method.into(),
        params: serde_json::value::to_raw_value(params).unwrap(),
        trace_context: None,
    }
}

fn rows_json(rows: &[Row]) -> Value {
    json!({"data": rows.iter().map(|row| {
        row.iter().map(|(key, value)| (key.to_string(), value.to_json_plain())).collect::<serde_json::Map<_, _>>()
    }).collect::<Vec<_>>()})
}

fn embedded_json(response: EmbeddedResponse) -> Value {
    match response {
        EmbeddedResponse::Rows(rows) => rows_json(&rows),
        EmbeddedResponse::Count(count) => json!({"count": count}),
        EmbeddedResponse::Json(value) => serde_json::from_slice(value.as_bytes()).unwrap(),
    }
}

#[derive(Clone, Copy, Debug)]
enum Path {
    Rpc,
    Embedded,
    Typed,
}

async fn call(state: &EngineState, path: Path, method: &str, params: Value) -> Value {
    let mut result = match path {
        Path::Rpc => common::call_rpc_json(state, method, params).await,
        Path::Embedded => embedded_json(common::call_embedded(state, method, params).await),
        Path::Typed => match method {
            "query.create" => rows_json(
                &handlers::handle_create_typed(state, serde_json::from_value(params).unwrap())
                    .await
                    .unwrap(),
            ),
            "query.upsert" => rows_json(
                &handlers::handle_upsert_typed(state, serde_json::from_value(params).unwrap())
                    .await
                    .unwrap(),
            ),
            "query.updateMany" => {
                json!({"count": handlers::handle_update_many_typed(state, serde_json::from_value(params).unwrap()).await.unwrap()})
            }
            "query.deleteMany" => {
                json!({"count": handlers::handle_delete_many_typed(state, serde_json::from_value(params).unwrap()).await.unwrap()})
            }
            "query.count" => {
                json!({"count": handlers::handle_count_typed(state, serde_json::from_value(params).unwrap()).await.unwrap()})
            }
            _ => panic!("unsupported test operation: {method}"),
        },
    };
    if matches!(method, "query.create" | "query.upsert") {
        let count = json!(result["data"].as_array().unwrap().len());
        if matches!(path, Path::Rpc) {
            assert_eq!(result["count"], count);
        } else {
            result["count"] = count;
        }
    }
    result
}

#[tokio::test]
async fn mutations_and_counts_match_rpc_embedded_and_typed() {
    let mut transcripts = Vec::new();
    for path in [Path::Rpc, Path::Embedded, Path::Typed] {
        let (state, _client, _dir) = fixture().await;
        let mut transcript = Vec::new();
        let mut create = params("User");
        create["data"] = data();
        let created = call(&state, path, "query.create", create).await;
        assert_eq!(created["data"][0]["app_users__user_id"], 1);
        assert_eq!(created["data"][0]["app_users__display_name"], Value::Null);
        assert_eq!(created["data"][0]["app_users__account_role"], "ADMIN");
        transcript.push(created);

        for email in ["second@example.com", "second@example.com"] {
            let mut upsert = params("User");
            upsert["filter"] = json!({"email": email});
            upsert["create"] = data();
            upsert["create"]["email"] = json!(email);
            upsert["update"] = json!({"name": "Updated", "balance": {"increment": "0.25"}});
            upsert["returnData"] = json!(true);
            let result = call(&state, path, "query.upsert", upsert).await;
            transcript.push(result);
        }

        let mut update = params("User");
        update["filter"] = json!({"role": "ADMIN"});
        update["data"] = json!({"name": null});
        let result = call(&state, path, "query.updateMany", update).await;
        assert_eq!(result, json!({"count": 2}));
        transcript.push(result);
        for args in [
            json!({}),
            json!({"where": {"name": null}, "skip": 1, "take": 1}),
            json!({"where": {"email": "absent"}}),
        ] {
            let mut count = params("User");
            count["args"] = args;
            transcript.push(call(&state, path, "query.count", count).await);
        }
        assert_eq!(
            &transcript[4..],
            &[
                json!({"count": 2}),
                json!({"count": 1}),
                json!({"count": 0})
            ]
        );
        let rows = handlers::handle_find_many_typed(
            &state,
            "User",
            &FindManyArgs {
                order_by: vec![OrderBy::asc(nautilus_core::ColumnRef::new("id"))],
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
        transcript.push(rows_json(&rows));
        let mut delete = params("User");
        delete["filter"] = json!({"email": "second@example.com"});
        for expected in [1, 0] {
            let deleted = call(&state, path, "query.deleteMany", delete.clone()).await;
            assert_eq!(deleted, json!({"count": expected}));
            transcript.push(deleted);
        }
        transcripts.push(transcript);
    }
    assert_eq!(transcripts[0], transcripts[1], "RPC versus embedded");
    assert_eq!(transcripts[0], transcripts[2], "RPC versus typed");
}

#[tokio::test]
async fn mapped_scalar_reads_match_all_five_surfaces() {
    let (state, client, _dir) = fixture().await;
    let mut create = params("User");
    create["data"] = data();
    common::call_rpc_json(&state, "query.create", create).await;
    let args = FindManyArgs {
        where_: Some(User::email().eq("o'hara@example.com")),
        ..Default::default()
    };
    let mut read = params("User");
    read["args"] = json!({"where": {"email": "o'hara@example.com"}});
    let rpc = common::call_rpc_json(&state, "query.findMany", read.clone()).await;
    assert_eq!(
        rpc,
        embedded_json(common::call_embedded(&state, "query.findMany", read).await)
    );
    let rows = handlers::handle_find_many_typed(&state, "User", &args, None)
        .await
        .unwrap();
    assert_eq!(rpc, rows_json(&rows));
    assert!(matches!(
        rows[0].get("app_users__account_balance"),
        Some(nautilus_core::Value::Decimal(_))
    ));
    assert!(matches!(
        rows[0].get("app_users__joined_at"),
        Some(nautilus_core::Value::DateTime(_))
    ));
    let user = User::from_row(&rows[0]).unwrap();
    assert_user(&user);
    for mode in [EngineMode::Auto, EngineMode::Always, EngineMode::Never] {
        let client = client.clone().with_engine_mode(mode);
        let users = User::nautilus(&client)
            .find_many(args.clone())
            .await
            .unwrap();
        assert_eq!(users.len(), 1);
        assert_eq!(user_value(&users[0]), user_value(&user), "{mode:?}");
        let unique = User::nautilus(&client)
            .find_unique(FindUniqueArgs::new(User::email().eq("o'hara@example.com")))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(user_value(&unique), user_value(&user));
        assert!(User::nautilus(&client)
            .find_unique(FindUniqueArgs::new(User::email().eq("missing")))
            .await
            .unwrap()
            .is_none());
    }
}

/// The `*_ignore_case` columns, and `Expr::lower` on both sides, find the same
/// rows rendered by the client itself and sent to the engine as
/// `mode: "insensitive"`, as the wire filter finds over RPC.
#[tokio::test]
async fn case_insensitive_filters_match_direct_and_engine_reads() {
    let (state, client, _dir) = fixture().await;
    for (email, name) in [
        ("Ann@Example.COM", "ANN"),
        ("ann@example.com", "ann"),
        ("bob_1%@x.io", "Bob"),
    ] {
        let mut create = params("User");
        create["data"] = data();
        create["data"]["email"] = json!(email);
        create["data"]["name"] = json!(name);
        common::call_rpc_json(&state, "query.create", create).await;
    }
    let lowered = |value: &str| Expr::lower(Expr::param(value));
    let cases = [
        (
            User::email().eq_ignore_case("ANN@EXAMPLE.COM"),
            json!({"email": {"eq": "ANN@EXAMPLE.COM", "mode": "insensitive"}}),
            vec![1, 2],
        ),
        (
            User::email().contains_ignore_case("B_1%"),
            json!({"email": {"contains": "B_1%", "mode": "insensitive"}}),
            vec![3],
        ),
        (
            User::email().starts_with_ignore_case("ANN@"),
            json!({"email": {"startsWith": "ANN@", "mode": "insensitive"}}),
            vec![1, 2],
        ),
        (
            User::name().ends_with_ignore_case("OB"),
            json!({"name": {"endsWith": "OB", "mode": "insensitive"}}),
            vec![3],
        ),
        (
            Expr::lower(User::name().into()).in_list(vec![lowered("ANN"), lowered("BOB")]),
            json!({"name": {"in": ["ANN", "BOB"], "mode": "insensitive"}}),
            vec![1, 2, 3],
        ),
        (
            User::email().eq("ann@example.com"),
            json!({"email": "ann@example.com"}),
            vec![2],
        ),
    ];
    for (filter, wire, expected) in cases {
        let mut read = params("User");
        read["args"] = json!({"where": wire, "orderBy": [{"id": "asc"}]});
        let rpc = common::call_rpc_json(&state, "query.findMany", read).await;
        let rpc_ids: Vec<i64> = rpc["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["app_users__user_id"].as_i64().unwrap())
            .collect();
        assert_eq!(rpc_ids, expected, "{wire}");
        for mode in [EngineMode::Auto, EngineMode::Always, EngineMode::Never] {
            let users = User::nautilus(&client.clone().with_engine_mode(mode))
                .find_many(FindManyArgs {
                    where_: Some(filter.clone()),
                    order_by: vec![User::id().asc()],
                    ..Default::default()
                })
                .await
                .unwrap();
            let ids: Vec<i64> = users.iter().map(|user| i64::from(user.id)).collect();
            assert_eq!(ids, expected, "{wire} {mode:?}");
        }
        let count = User::nautilus(&client)
            .count(UserCountArgs {
                where_: Some(filter),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(count, expected.len() as i64, "{wire} count");
    }
}

#[tokio::test]
async fn includes_keep_mapping_filter_and_order_across_engine_surfaces() {
    let (state, client, _dir) = fixture().await;
    User::nautilus(&client)
        .create(super::input())
        .await
        .unwrap();
    for title in ["C", "A", "B"] {
        nautilus_client::Post::nautilus(&client)
            .create(nautilus_client::PostCreateInput {
                title: Some(title.into()),
                author_id: Some(1),
                ..Default::default()
            })
            .await
            .unwrap();
    }
    let include = IncludeRelation::with_filter(
        nautilus_core::Expr::qualified_column("blog_posts", "post_title").lt(nautilus_core::Expr::param("C")),
    )
    .with_order_by(OrderBy::desc(nautilus_core::ColumnRef::new("title")))
    .with_skip(1)
    .with_take(1);
    let args = FindManyArgs {
        include: std::collections::HashMap::from([("posts".into(), include.clone())]),
        ..Default::default()
    };
    let mut read = params("User");
    read["args"] = json!({"include": {"posts": {"where": {"title": {"lt": "C"}}, "orderBy": [{"title": "desc"}], "skip": 1, "take": 1}}});
    let rpc = common::call_rpc_json(&state, "query.findMany", read.clone()).await;
    assert_eq!(
        rpc,
        embedded_json(common::call_embedded(&state, "query.findMany", read).await)
    );
    let typed = handlers::handle_find_many_typed(&state, "User", &args, None)
        .await
        .unwrap();
    assert_eq!(rpc, rows_json(&typed));
    assert_eq!(rpc["data"][0]["posts_json"][0]["title"], "A");
    for mode in [EngineMode::Auto, EngineMode::Always] {
        let users = User::nautilus(&client.clone().with_engine_mode(mode))
            .find_many(args.clone())
            .await
            .unwrap();
        let posts = &users[0].posts;
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].title, "A");
    }
    assert!(User::nautilus(&client.with_engine_mode(EngineMode::Never))
        .find_many(args)
        .await
        .unwrap_err()
        .to_string()
        .contains("include queries require the embedded engine"));
}

#[tokio::test]
async fn relation_counts_match_across_engine_surfaces() {
    let (state, client, _dir) = fixture().await;
    User::nautilus(&client)
        .create(super::input())
        .await
        .unwrap();
    for title in ["C", "A", "B"] {
        nautilus_client::Post::nautilus(&client)
            .create(nautilus_client::PostCreateInput {
                title: Some(title.into()),
                author_id: Some(1),
                ..Default::default()
            })
            .await
            .unwrap();
    }
    let below_c = RelationCount::new("posts")
        .with_filter(Expr::qualified_column("blog_posts", "post_title").lt(Expr::param("C")));
    let args = FindManyArgs {
        order_by: vec![OrderBy::by_relation_count("posts", OrderDir::Desc)],
        count: RelationCounts::None.with(below_c.clone()),
        ..Default::default()
    };
    let mut read = params("User");
    read["args"] = json!({
        "include": {"_count": {"select": {"posts": {"where": {"title": {"lt": "C"}}}}}},
        "orderBy": [{"posts": {"_count": "desc"}}]
    });
    let rpc = common::call_rpc_json(&state, "query.findMany", read.clone()).await;
    assert_eq!(
        rpc,
        embedded_json(common::call_embedded(&state, "query.findMany", read).await)
    );
    let typed = handlers::handle_find_many_typed(&state, "User", &args, None)
        .await
        .unwrap();
    assert_eq!(rpc, rows_json(&typed));
    assert_eq!(rpc["data"][0]["_count"], json!({"posts": 2}));

    let all = FindManyArgs {
        count: RelationCounts::All,
        ..Default::default()
    };
    for mode in [EngineMode::Auto, EngineMode::Always] {
        let users = User::nautilus(&client.clone().with_engine_mode(mode))
            .find_many(args.clone())
            .await
            .unwrap();
        assert_eq!(
            users[0]._count,
            Some(UserRelationCount { posts: Some(2) }),
            "{mode:?}"
        );
        let users = User::nautilus(&client.clone().with_engine_mode(mode))
            .find_many(all.clone())
            .await
            .unwrap();
        assert_eq!(users[0]._count.and_then(|count| count.posts), Some(3));
        let ordered = User::nautilus(&client.clone().with_engine_mode(mode))
            .find_many(FindManyArgs {
                order_by: vec![OrderBy::by_relation_count("posts", OrderDir::Desc)],
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(ordered.len(), 1);
        assert_eq!(ordered[0]._count, None);
        let found = User::nautilus(&client.clone().with_engine_mode(mode))
            .find_unique(FindUniqueArgs::new(User::id().eq(1)).with_count(RelationCount::new("posts")))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(found._count.and_then(|count| count.posts), Some(3));
        let included = User::nautilus(&client.clone().with_engine_mode(mode))
            .find_many(FindManyArgs {
                include: std::collections::HashMap::from([("posts".into(), IncludeRelation::plain())]),
                count: RelationCounts::All,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(included[0].posts.len(), 3);
        assert_eq!(included[0]._count.and_then(|count| count.posts), Some(3));
    }
    let never = User::nautilus(&client.clone().with_engine_mode(EngineMode::Never));
    for args in [
        all,
        FindManyArgs {
            order_by: vec![OrderBy::by_relation_count("posts", OrderDir::Asc)],
            ..Default::default()
        },
    ] {
        assert!(never
            .find_many(args)
            .await
            .unwrap_err()
            .to_string()
            .contains("relation counts require the embedded engine"));
    }
    assert!(never
        .find_unique(FindUniqueArgs::new(User::id().eq(1)).with_count(RelationCount::new("posts")))
        .await
        .unwrap_err()
        .to_string()
        .contains("relation counts require the embedded engine"));
    assert!(User::nautilus(&client)
        .find_many_select(
            FindManyArgs {
                count: RelationCounts::All,
                ..Default::default()
            },
            |columns| (columns.id(),),
        )
        .await
        .unwrap_err()
        .to_string()
        .contains("relation counts are not supported by typed select projections"));
}

#[tokio::test]
async fn error_codes_messages_and_details_match_all_engine_adapters() {
    let (state, _client, _dir) = fixture().await;
    for (model, data) in [
        ("Missing", data()),
        ("User", json!({"email": "x", "balance": "not-a-decimal"})),
        ("User", json!({"unknown": true})),
    ] {
        let mut create = params(model);
        create["data"] = data;
        let rpc = handlers::handle_request_inline(&state, request("query.create", &create))
            .await
            .error
            .unwrap();
        let embedded = handlers::handle_request_embedded(&state, request("query.create", &create))
            .await
            .unwrap_err();
        let typed = handlers::handle_create_typed(&state, serde_json::from_value(create).unwrap())
            .await
            .unwrap_err();
        for error in [embedded, typed] {
            let error: RpcError = error.into();
            assert_eq!(error.code, rpc.code);
            assert_eq!(error.message, rpc.message);
            assert_eq!(error.data, rpc.data);
        }
        assert_ne!(rpc.code, ProtocolError::Internal(String::new()).code());
    }
}

/// The list filters of a `Column<Vec<T>>` find the same rows rendered by the
/// client itself and sent to the engine as `hasEvery` / `hasSome` /
/// `isEmpty`, as the wire filter finds over RPC; a list never written counts
/// as empty in both. `ListUpdate::Push` appends in every mode.
#[tokio::test]
async fn list_filters_and_push_match_direct_and_engine_paths() {
    use nautilus_client::{ListUpdate, Tagged, TaggedCountArgs, TaggedUpdateArgs, TaggedUpdateInput};

    let (state, client, _dir) = fixture().await;
    for row in [
        json!({"id": 1, "tags": ["rust", "go"], "ranks": [1, 2]}),
        json!({"id": 2, "tags": ["python"], "ranks": [3]}),
        json!({"id": 3, "tags": [], "ranks": []}),
        json!({"id": 4}),
    ] {
        let mut create = params("Tagged");
        create["data"] = row;
        common::call_rpc_json(&state, "query.create", create).await;
    }
    let words = |items: &[&str]| items.iter().map(|item| item.to_string()).collect::<Vec<_>>();
    let cases = [
        (
            Tagged::tags().has("rust".to_string()),
            json!({"tags": {"has": "rust"}}),
            vec![1],
        ),
        (
            !Tagged::tags().has("rust".to_string()),
            json!({"NOT": {"tags": {"has": "rust"}}}),
            vec![2, 3, 4],
        ),
        (
            Tagged::tags().has_every(words(&["go", "rust"])),
            json!({"tags": {"hasEvery": ["go", "rust"]}}),
            vec![1],
        ),
        (
            Tagged::tags().has_some(words(&["go", "python"])),
            json!({"tags": {"hasSome": ["go", "python"]}}),
            vec![1, 2],
        ),
        (
            Tagged::tags().has_every(Vec::new()),
            json!({"tags": {"hasEvery": []}}),
            vec![1, 2, 3, 4],
        ),
        (
            Tagged::tags().has_some(Vec::new()),
            json!({"tags": {"hasSome": []}}),
            vec![],
        ),
        (
            Tagged::tags().is_empty(),
            json!({"tags": {"isEmpty": true}}),
            vec![3, 4],
        ),
        (
            Tagged::tags().is_not_empty().and(Tagged::ranks().has(2)),
            json!({"AND": [{"tags": {"isEmpty": false}}, {"rank_list": {"has": 2}}]}),
            vec![1],
        ),
    ];
    for (filter, wire, expected) in cases {
        let mut read = params("Tagged");
        read["args"] = json!({"where": wire, "orderBy": [{"id": "asc"}]});
        let rpc = common::call_rpc_json(&state, "query.findMany", read).await;
        let rpc_ids: Vec<i64> = rpc["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["tagged_rows__tagged_id"].as_i64().unwrap())
            .collect();
        assert_eq!(rpc_ids, expected, "{wire}");
        for mode in [EngineMode::Auto, EngineMode::Always, EngineMode::Never] {
            let rows = Tagged::nautilus(&client.clone().with_engine_mode(mode))
                .find_many(FindManyArgs {
                    where_: Some(filter.clone()),
                    order_by: vec![Tagged::id().asc()],
                    ..Default::default()
                })
                .await
                .unwrap();
            let ids: Vec<i64> = rows.iter().map(|row| i64::from(row.id)).collect();
            assert_eq!(ids, expected, "{wire} {mode:?}");
        }
        let count = Tagged::nautilus(&client)
            .count(TaggedCountArgs {
                where_: Some(filter),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(count, expected.len() as i64, "{wire} count");
    }

    let mut lists = Vec::new();
    for (mode, id) in [
        (EngineMode::Auto, 1),
        (EngineMode::Always, 1),
        (EngineMode::Never, 1),
        (EngineMode::Always, 4),
        (EngineMode::Never, 4),
    ] {
        let updated = Tagged::nautilus(&client.clone().with_engine_mode(mode))
            .update(TaggedUpdateArgs {
                where_: Some(Tagged::id().eq(id)),
                data: TaggedUpdateInput {
                    tags: Some(ListUpdate::Push(words(&[&format!("{mode:?}")]))),
                    ranks: Some(vec![9].into()),
                    ..Default::default()
                },
            })
            .await
            .unwrap();
        lists.push((updated.len(), id, updated.first().map(|row| row.ranks.clone())));
    }
    for (updated, id, ranks) in &lists {
        if *updated > 0 {
            assert_eq!(ranks, &Some(vec![9]), "row {id}");
        }
    }
    let read = |id: i32| {
        let client = client.clone();
        async move {
            Tagged::nautilus(&client)
                .find_unique(FindUniqueArgs::new(Tagged::id().eq(id)))
                .await
                .unwrap()
                .unwrap()
        }
    };
    assert_eq!(read(1).await.tags, words(&["rust", "go", "Auto", "Always", "Never"]));
    assert_eq!(read(4).await.tags, words(&["Always", "Never"]));
}
