//! Relation counts: the `_count` of `include` and `select`, counted for the
//! rows a read returns and for the rows it includes, and `orderBy` on the
//! count of a to-many relation. One-to-many, implicit many-to-many, a self
//! relation and a self many-to-many, where the counted table is the parent's
//! own and its subquery has to name it apart; the relation filters on the
//! self relations have to as well.

mod common;

use common::{call_rpc_json, call_rpc_response, parse_ir, sqlite_state};

use nautilus_core::{Expr, RelationFilterOp, Select};
use nautilus_dialect::{Dialect, SqliteDialect};
use nautilus_engine::EngineState;
use nautilus_migrate::{DatabaseProvider, DdlGenerator};
use nautilus_protocol::{
    PROTOCOL_VERSION, QUERY_CREATE, QUERY_CREATE_MANY, QUERY_DELETE, QUERY_DELETE_MANY,
    QUERY_FIND_FIRST, QUERY_FIND_MANY, QUERY_UPDATE, QUERY_UPDATE_MANY,
};
use serde_json::{Value as JsonValue, json};

/// The tables of [`schema`], in an order they can be dropped in.
const TABLES: [&str; 7] = [
    "_PostToTag",
    "_RelatedPosts",
    "rc_comments",
    "rc_profiles",
    "rc_posts",
    "rc_tags",
    "rc_users",
];

fn schema(provider: &str) -> String {
    format!(
        r#"
datasource db {{
  provider = "{provider}"
  url      = env("DATABASE_URL")
}}

model User {{
  id          Int       @id
  email       String    @unique
  invitedById Int?      @map("invited_by_id")
  invitedBy   User?     @relation(name: "Invites", fields: [invitedById], references: [id])
  invitees    User[]    @relation(name: "Invites")
  posts       Post[]
  comments    Comment[]
  profile     Profile?

  @@map("rc_users")
}}

model Profile {{
  id     Int  @id
  userId Int  @unique @map("user_id")
  user   User @relation(fields: [userId], references: [id])

  @@map("rc_profiles")
}}

model Post {{
  id        Int       @id
  title     String
  published Boolean
  authorId  Int       @map("author_id")
  author    User      @relation(fields: [authorId], references: [id])
  comments  Comment[]
  tags      Tag[]
  related   Post[]    @relation(name: "RelatedPosts")
  relating  Post[]    @relation(name: "RelatedPosts")

  @@map("rc_posts")
}}

model Comment {{
  id       Int    @id
  body     String
  postId   Int    @map("post_id")
  post     Post   @relation(fields: [postId], references: [id])
  authorId Int    @map("author_id")
  author   User   @relation(fields: [authorId], references: [id])

  @@map("rc_comments")
}}

model Tag {{
  id    Int    @id
  label String @unique
  posts Post[]

  @@map("rc_tags")
}}
"#
    )
}

async fn call(state: &EngineState, method: &str, model: &str, params: JsonValue) -> JsonValue {
    let mut params = params;
    params["protocolVersion"] = json!(PROTOCOL_VERSION);
    params["model"] = json!(model);
    call_rpc_json(state, method, params).await
}

async fn find_many(state: &EngineState, model: &str, args: JsonValue) -> Vec<JsonValue> {
    call(state, QUERY_FIND_MANY, model, json!({ "args": args })).await["data"]
        .as_array()
        .expect("data should be an array")
        .clone()
}

#[tokio::test]
async fn compound_relations_use_all_columns_for_reads_and_writes() {
    let (state, _dir) = sqlite_state(
        "compound-relation",
        r#"
datasource db {
  provider = "sqlite"
  url = "sqlite::memory:"
}
model Folder {
  id Int @id
  space Int
  code Int
  title String
  files File[]
  @@unique([space, code])
}
model File {
  id Int @id
  space Int @map("folder_space")
  code Int @map("folder_code")
  folder Folder @relation(fields: [space, code], references: [space, code])
}
"#,
    )
    .await;
    for (model, data) in [
        (
            "Folder",
            json!([
                {"id": 1, "space": 1, "code": 10, "title": "personal"},
                {"id": 2, "space": 1, "code": 20, "title": "work"},
                {"id": 3, "space": 2, "code": 10, "title": "other"},
            ]),
        ),
        (
            "File",
            json!([
                {"id": 4, "space": 1, "code": 10},
                {"id": 5, "space": 1, "code": 20},
                {"id": 6, "space": 1, "code": 20},
            ]),
        ),
    ] {
        call(&state, QUERY_CREATE_MANY, model, json!({"data": data})).await;
    }

    let folders = find_many(
        &state,
        "Folder",
        json!({
            "include": {
                "files": {"take": 1, "orderBy": [{"id": "desc"}]},
                "_count": {"select": {"files": true}},
        }, "omit": {"space": true, "code": true}, "orderBy": [{"id": "asc"}],
        }),
    )
    .await;
    assert_eq!(folders[0]["files_json"][0]["id"], 4);
    assert_eq!(folders[1]["files_json"][0]["id"], 6);
    assert_eq!(folders[2]["files_json"], json!([]));
    assert!(!folders[0].as_object().unwrap().contains_key("Folder__code"));
    assert_eq!(
        folders
            .iter()
            .map(|row| row["_count"]["files"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        [1, 2, 0]
    );

    let filter = json!({"files": {"some": {"id": 5}}});
    let changed = call(
        &state,
        QUERY_UPDATE_MANY,
        "Folder",
        json!({"filter": filter, "data": {"title": "changed"}}),
    )
    .await;
    assert_eq!(changed["count"], 1);
    let files = find_many(
        &state,
        "File",
        json!({"include": {"folder": true}, "orderBy": [{"id": "asc"}]}),
    )
    .await;
    assert_eq!(
        files
            .iter()
            .map(|row| row["folder_json"]["title"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["personal", "changed", "changed"]
    );

    let native_filter = Expr::relation_on(
        RelationFilterOp::Some,
        "files",
        "Folder",
        "File",
        ("space", "folder_space"),
        &[("code", "folder_code")],
        Expr::qualified_column("File", "id").eq(Expr::param(5)),
    );
    let select = Select::from_table("Folder")
        .filter(native_filter)
        .build()
        .unwrap();
    let sql = SqliteDialect.render_select_output_owned(select).unwrap();
    let rows = state
        .execute_query_on(&sql.sql, "native compound relation", None)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0]
            .get("title")
            .map(nautilus_core::Value::to_json_plain),
        Some(json!("changed"))
    );
}

/// Users 2 and 3 were invited by 1, user 4 by 2. Posts 10–12 are user 1's,
/// 20 user 2's; post 11 relates to 10, post 12 to 10 and 11.
async fn seed(state: &EngineState) {
    for user in [
        json!({ "id": 1, "email": "ada@x.io" }),
        json!({ "id": 2, "email": "bob@x.io", "invitedById": 1 }),
        json!({ "id": 3, "email": "cy@x.io", "invitedById": 1 }),
        json!({ "id": 4, "email": "di@x.io", "invitedById": 2 }),
    ] {
        call(state, QUERY_CREATE, "User", json!({ "data": user })).await;
    }
    call(
        state,
        QUERY_CREATE,
        "Profile",
        json!({ "data": { "id": 1, "userId": 1 } }),
    )
    .await;
    for (id, label) in [(1, "rust"), (2, "sql"), (3, "go")] {
        call(
            state,
            QUERY_CREATE,
            "Tag",
            json!({ "data": { "id": id, "label": label } }),
        )
        .await;
    }
    for post in [
        json!({ "id": 10, "title": "a1", "published": true, "authorId": 1,
                "tags": { "connect": [{ "id": 1 }, { "id": 2 }] } }),
        json!({ "id": 11, "title": "a2", "published": false, "authorId": 1,
                "tags": { "connect": [{ "id": 1 }] }, "related": { "connect": [{ "id": 10 }] } }),
        json!({ "id": 12, "title": "a3", "published": true, "authorId": 1,
                "related": { "connect": [{ "id": 10 }, { "id": 11 }] } }),
        json!({ "id": 20, "title": "b1", "published": true, "authorId": 2,
                "tags": { "connect": [{ "id": 1 }, { "id": 2 }, { "id": 3 }] } }),
    ] {
        call(state, QUERY_CREATE, "Post", json!({ "data": post })).await;
    }
    for (id, post, author, body) in [
        (100, 10, 2, "nice"),
        (101, 10, 3, "ok"),
        (102, 10, 2, "again"),
        (103, 11, 4, "hm"),
        (104, 20, 1, "great"),
    ] {
        call(
            state,
            QUERY_CREATE,
            "Comment",
            json!({ "data": { "id": id, "postId": post, "authorId": author, "body": body } }),
        )
        .await;
    }
}

fn counts(rows: &[JsonValue]) -> Vec<JsonValue> {
    rows.iter().map(|row| row["_count"].clone()).collect()
}

fn ids(rows: &[JsonValue], table: &str) -> Vec<i64> {
    rows.iter()
        .map(|row| row[format!("{table}__id")].as_i64().expect("id"))
        .collect()
}

const BY_ID: fn() -> JsonValue = || json!([{ "id": "asc" }]);

async fn counts_of_the_rows_a_read_returns(state: &EngineState) {
    let users = find_many(
        state,
        "User",
        json!({ "include": { "_count": true }, "orderBy": BY_ID() }),
    )
    .await;
    assert_eq!(
        counts(&users),
        [
            json!({ "invitees": 2, "posts": 3, "comments": 1 }),
            json!({ "invitees": 1, "posts": 1, "comments": 2 }),
            json!({ "invitees": 0, "posts": 0, "comments": 1 }),
            json!({ "invitees": 0, "posts": 0, "comments": 1 }),
        ]
    );

    let cases = [
        (
            "User",
            json!({ "posts": { "where": { "published": true } }, "comments": false }),
            vec![
                json!({ "posts": 2 }),
                json!({ "posts": 1 }),
                json!({ "posts": 0 }),
                json!({ "posts": 0 }),
            ],
        ),
        (
            "User",
            json!({ "invitees": { "where": { "email": { "startsWith": "b" } } } }),
            vec![
                json!({ "invitees": 1 }),
                json!({ "invitees": 0 }),
                json!({ "invitees": 0 }),
                json!({ "invitees": 0 }),
            ],
        ),
        (
            "User",
            json!({ "invitees": { "where": { "posts": { "some": { "published": true } } } } }),
            vec![
                json!({ "invitees": 1 }),
                json!({ "invitees": 0 }),
                json!({ "invitees": 0 }),
                json!({ "invitees": 0 }),
            ],
        ),
        (
            "User",
            json!({ "posts": { "where": { "comments": { "some": { "body": { "startsWith": "a" } } } } } }),
            vec![
                json!({ "posts": 1 }),
                json!({ "posts": 0 }),
                json!({ "posts": 0 }),
                json!({ "posts": 0 }),
            ],
        ),
        (
            "Post",
            json!({ "tags": true, "related": true, "relating": true }),
            vec![
                json!({ "tags": 2, "related": 0, "relating": 2 }),
                json!({ "tags": 1, "related": 1, "relating": 1 }),
                json!({ "tags": 0, "related": 2, "relating": 0 }),
                json!({ "tags": 3, "related": 0, "relating": 0 }),
            ],
        ),
        (
            "Post",
            json!({ "tags": { "where": { "label": { "in": ["sql", "go"] } } },
                    "related": { "where": { "published": true } } }),
            vec![
                json!({ "tags": 1, "related": 0 }),
                json!({ "tags": 0, "related": 1 }),
                json!({ "tags": 0, "related": 1 }),
                json!({ "tags": 2, "related": 0 }),
            ],
        ),
        (
            "User",
            json!({ "invitees": { "where": { "invitees": { "some": { "id": 4 } } } } }),
            vec![
                json!({ "invitees": 1 }),
                json!({ "invitees": 0 }),
                json!({ "invitees": 0 }),
                json!({ "invitees": 0 }),
            ],
        ),
        (
            "Post",
            json!({ "related": { "where": { "related": { "some": { "id": 10 } } } } }),
            vec![
                json!({ "related": 0 }),
                json!({ "related": 0 }),
                json!({ "related": 1 }),
                json!({ "related": 0 }),
            ],
        ),
    ];
    for (model, select, expected) in cases {
        let rows = find_many(
            state,
            model,
            json!({ "include": { "_count": { "select": select } }, "orderBy": BY_ID() }),
        )
        .await;
        assert_eq!(counts(&rows), expected, "{model} {select}");
    }

    let comments = find_many(
        state,
        "Comment",
        json!({ "include": { "_count": true }, "orderBy": BY_ID(), "take": 1 }),
    )
    .await;
    assert_eq!(counts(&comments), [json!({})]);

    let users = find_many(
        state,
        "User",
        json!({ "where": { "posts": { "some": { "published": true } } }, "cursor": { "id": 2 },
                "include": { "_count": { "select": { "posts": true } } }, "orderBy": BY_ID() }),
    )
    .await;
    assert_eq!(ids(&users, "rc_users"), [2]);
    assert_eq!(counts(&users), [json!({ "posts": 1 })]);

    let first = call(
        state,
        QUERY_FIND_FIRST,
        "User",
        json!({ "args": { "where": { "email": "ada@x.io" }, "include": { "_count": true } } }),
    )
    .await;
    assert_eq!(first["data"][0]["_count"]["invitees"], 2);
}

async fn counts_in_a_projection(state: &EngineState) {
    let users = find_many(
        state,
        "User",
        json!({ "select": { "_count": { "select": { "posts": true } } }, "orderBy": BY_ID() }),
    )
    .await;
    assert_eq!(
        users[0],
        json!({ "rc_users__id": 1, "_count": { "posts": 3 } }),
        "a select of _count alone projects the key"
    );
    let users = find_many(
        state,
        "User",
        json!({ "select": { "email": true, "_count": true }, "orderBy": BY_ID(), "take": 1 }),
    )
    .await;
    assert_eq!(
        users[0],
        json!({ "rc_users__id": 1, "rc_users__email": "ada@x.io",
                "_count": { "invitees": 2, "posts": 3, "comments": 1 } })
    );
    let users = find_many(
        state,
        "User",
        json!({ "select": { "email": true, "_count": false }, "orderBy": BY_ID(), "take": 1 }),
    )
    .await;
    assert_eq!(
        users[0],
        json!({ "rc_users__id": 1, "rc_users__email": "ada@x.io" })
    );
}

async fn counts_of_included_rows(state: &EngineState) {
    let users = find_many(
        state,
        "User",
        json!({ "where": { "id": { "in": [1, 2] } }, "orderBy": BY_ID(),
                "include": { "posts": { "include": { "_count": { "select": { "comments": true, "tags": true } } },
                                        "orderBy": BY_ID() } } }),
    )
    .await;
    let post_counts: Vec<Vec<JsonValue>> = users
        .iter()
        .map(|user| counts(user["posts_json"].as_array().unwrap()))
        .collect();
    assert_eq!(
        post_counts,
        [
            vec![
                json!({ "comments": 3, "tags": 2 }),
                json!({ "comments": 1, "tags": 1 }),
                json!({ "comments": 0, "tags": 0 }),
            ],
            vec![json!({ "comments": 1, "tags": 3 })],
        ]
    );

    let users = find_many(
        state,
        "User",
        json!({ "orderBy": BY_ID(),
                "include": { "posts": { "take": 1, "orderBy": [{ "id": "desc" }],
                                        "include": { "comments": true,
                                                     "_count": { "select": { "comments": true } } } } } }),
    )
    .await;
    let latest: Vec<Vec<(i64, JsonValue, usize)>> = users
        .iter()
        .map(|user| {
            user["posts_json"]
                .as_array()
                .unwrap()
                .iter()
                .map(|post| {
                    (
                        post["id"].as_i64().unwrap(),
                        post["_count"].clone(),
                        post["comments_json"].as_array().unwrap().len(),
                    )
                })
                .collect()
        })
        .collect();
    assert_eq!(
        latest,
        [
            vec![(12, json!({ "comments": 0 }), 0)],
            vec![(20, json!({ "comments": 1 }), 1)],
            vec![],
            vec![],
        ]
    );

    let posts = find_many(
        state,
        "Post",
        json!({ "where": { "id": 10 },
                "include": { "tags": { "include": { "_count": true }, "orderBy": BY_ID() },
                             "author": { "include": { "_count": { "select": { "posts": true } } } } } }),
    )
    .await;
    assert_eq!(
        counts(posts[0]["tags_json"].as_array().unwrap()),
        [json!({ "posts": 3 }), json!({ "posts": 2 })]
    );
    assert_eq!(posts[0]["author_json"]["_count"], json!({ "posts": 3 }));

    let none = find_many(
        state,
        "User",
        json!({ "where": { "id": 99 },
                "include": { "posts": { "include": { "_count": true } }, "_count": true } }),
    )
    .await;
    assert!(none.is_empty());
}

async fn ordering_by_a_count(state: &EngineState) {
    let cases = [
        (
            "User",
            json!({ "orderBy": [{ "posts": { "_count": "desc" } }, { "id": "asc" }] }),
            vec![1, 2, 3, 4],
        ),
        (
            "User",
            json!({ "orderBy": [{ "invitees": { "_count": "desc" } }, { "id": "desc" }] }),
            vec![1, 2, 4, 3],
        ),
        (
            "Post",
            json!({ "orderBy": [{ "comments": { "_count": "asc" } }, { "id": "asc" }],
                    "take": 2, "skip": 1 }),
            vec![11, 20],
        ),
        (
            "Post",
            json!({ "orderBy": [{ "tags": { "_count": "desc" } }, { "id": "asc" }] }),
            vec![20, 10, 11, 12],
        ),
        (
            "Post",
            json!({ "orderBy": [{ "relating": { "_count": "desc" } }, { "id": "asc" }] }),
            vec![10, 11, 12, 20],
        ),
    ];
    for (model, args, expected) in cases {
        let table = if model == "User" {
            "rc_users"
        } else {
            "rc_posts"
        };
        for _ in 0..2 {
            let rows = find_many(state, model, args.clone()).await;
            assert_eq!(ids(&rows, table), expected, "{model} {args}");
        }
    }

    let users = find_many(
        state,
        "User",
        json!({ "orderBy": BY_ID(),
                "include": { "posts": { "orderBy": [{ "comments": { "_count": "desc" } }, { "id": "asc" }],
                                        "take": 1 } } }),
    )
    .await;
    let top: Vec<Vec<i64>> = users
        .iter()
        .map(|user| {
            user["posts_json"]
                .as_array()
                .unwrap()
                .iter()
                .map(|post| post["id"].as_i64().unwrap())
                .collect()
        })
        .collect();
    assert_eq!(top, [vec![10], vec![20], vec![], vec![]]);
}

/// The same request with another value in a count's filter counts again: a
/// count binds its filter's parameters ahead of the `where`, so no cached
/// statement may replay it with the `where`'s values alone.
async fn a_count_filter_is_not_replayed_from_the_plan_cache(state: &EngineState) {
    for (prefix, expected) in [("a", 3), ("a1", 1), ("x", 0), ("a3", 1), ("a", 3)] {
        let users = find_many(
            state,
            "User",
            json!({ "where": { "id": 1 },
                    "include": { "_count": { "select": { "posts": { "where": { "title": { "startsWith": prefix } } } } } } }),
        )
        .await;
        assert_eq!(users[0]["_count"]["posts"], expected, "{prefix}");
    }
}

async fn invalid_counts_are_rejected(state: &EngineState) {
    let cases = [
        (
            json!({ "include": { "_count": { "select": { "profile": true } } } }),
            "counts to-many relations only",
        ),
        (
            json!({ "include": { "_count": { "select": { "nope": true } } } }),
            "names unknown relation 'nope'",
        ),
        (
            json!({ "include": { "_count": { "posts": true } } }),
            "supported keys are: select",
        ),
        (
            json!({ "include": { "_count": { "select": true } } }),
            "_count.select must be an object",
        ),
        (
            json!({ "include": { "_count": { "select": { "posts": { "take": 1 } } } } }),
            "supported keys are: where",
        ),
        (
            json!({ "include": { "_count": 1 } }),
            "must be true, false or an object",
        ),
        (
            json!({ "select": { "id": true }, "include": { "_count": true } }),
            "cannot be used together",
        ),
        (
            json!({ "select": { "_count": { "select": { "profile": true } } } }),
            "select._count counts to-many relations only",
        ),
        (
            json!({ "include": { "posts": { "include": { "_count": { "select": { "author": true } } } } } }),
            "counts to-many relations only",
        ),
        (
            json!({ "include": { "_count": { "select": { "posts": { "where": { "nope": 1 } } } } } }),
            "nope",
        ),
        (
            json!({ "orderBy": [{ "profile": { "_count": "asc" } }] }),
            "counts to-many relations only",
        ),
        (
            json!({ "orderBy": [{ "nope": { "_count": "asc" } }] }),
            "unknown relation 'nope'",
        ),
        (
            json!({ "orderBy": [{ "posts": { "_sum": "asc" } }] }),
            "{\"_count\": direction}",
        ),
        (
            json!({ "orderBy": [{ "posts": { "_count": "up" } }] }),
            "Invalid order direction",
        ),
    ];
    for (args, expected) in cases {
        let response = call_rpc_response(
            state,
            QUERY_FIND_MANY,
            json!({ "protocolVersion": PROTOCOL_VERSION, "model": "User", "args": args }),
        )
        .await;
        let error = response
            .error
            .unwrap_or_else(|| panic!("findMany accepted {args}"));
        assert!(error.message.contains(expected), "{args}: {error:?}");
    }
}

/// Protocol 1 writes a row's counts and an included child's under `_count`,
/// as protocol 2 does once its row set is keyed.
async fn both_row_formats_carry_the_counts(state: &EngineState) {
    let args = json!({ "where": { "id": 1 },
                       "include": { "_count": true, "posts": { "where": { "id": 10 }, "include": { "_count": true } } } });
    let mut keyed = None;
    for version in [1, 2] {
        let result = call_rpc_json(
            state,
            QUERY_FIND_MANY,
            json!({ "protocolVersion": version, "model": "User", "args": args }),
        )
        .await;
        assert_eq!(
            result["data"][0]["posts_json"][0]["_count"],
            json!({ "comments": 3, "tags": 2, "related": 0, "relating": 2 })
        );
        match &keyed {
            None => keyed = Some(result),
            Some(first) => assert_eq!(first, &result),
        }
    }
}

/// `some` / `none` / `every` on the self relations, alone and nested in one
/// another or in a relation to another model.
async fn relation_filters_on_self_relations(state: &EngineState) {
    let cases = [
        (
            "User",
            json!({ "invitees": { "some": { "id": { "gt": 0 } } } }),
            vec![1, 2],
        ),
        (
            "User",
            json!({ "invitees": { "none": { "id": { "gt": 0 } } } }),
            vec![3, 4],
        ),
        (
            "User",
            json!({ "invitees": { "every": { "id": { "lt": 4 } } } }),
            vec![1, 3, 4],
        ),
        (
            "User",
            json!({ "invitees": { "some": { "invitees": { "some": { "id": 4 } } } } }),
            vec![1],
        ),
        (
            "User",
            json!({ "invitees": { "some": { "comments": { "some": { "body": "hm" } } } } }),
            vec![2],
        ),
        (
            "User",
            json!({ "posts": { "some": { "related": { "some": { "title": "a1" } } } } }),
            vec![1],
        ),
        (
            "Post",
            json!({ "related": { "some": { "title": "a1" } } }),
            vec![11, 12],
        ),
        (
            "Post",
            json!({ "relating": { "none": { "id": { "gt": 0 } } } }),
            vec![12, 20],
        ),
        (
            "Post",
            json!({ "relating": { "every": { "published": true } } }),
            vec![11, 12, 20],
        ),
        (
            "Post",
            json!({ "related": { "some": { "related": { "some": { "id": 10 } } } } }),
            vec![12],
        ),
    ];
    for (model, filter, expected) in cases {
        let rows = find_many(state, model, json!({ "where": filter, "orderBy": BY_ID() })).await;
        let table = if model == "User" {
            "rc_users"
        } else {
            "rc_posts"
        };
        assert_eq!(ids(&rows, table), expected, "{model} {filter}");
    }
}

async fn mutations_with_relation_filters_target_the_matching_rows(state: &EngineState) {
    let updated = call(state, QUERY_UPDATE, "User", json!({
        "filter": { "AND": [{ "invitees": { "some": { "invitees": { "some": { "id": 4 } } } } }] },
        "data": { "email": "ada-updated@x.io" }
    })).await;
    assert_eq!(updated["count"], 1);
    assert_eq!(updated["data"][0]["rc_users__id"], 1);
    assert_eq!(updated["data"][0]["rc_users__email"], "ada-updated@x.io");

    call(
        state,
        QUERY_CREATE,
        "User",
        json!({ "data": { "id": 90, "email": "leaf@x.io", "invitedById": 1 } }),
    )
    .await;
    let deleted = call(
        state,
        QUERY_DELETE,
        "User",
        json!({
            "filter": { "invitedBy": { "some": { "id": 1 } }, "id": 90 }
        }),
    )
    .await;
    assert_eq!(deleted["count"], 1);
    assert_eq!(deleted["data"][0]["rc_users__id"], 90);

    let users: Vec<_> = (100..360)
        .map(|id| {
            json!({
                "id": id, "email": format!("seed-{id}@x.io"), "invitedById": 2
            })
        })
        .collect();
    call(
        state,
        QUERY_CREATE_MANY,
        "User",
        json!({"data": users, "returnData": false}),
    )
    .await;
    let filter = json!({ "id": { "gte": 100 }, "NOT": { "invitedBy": { "none": { "id": 2 } } } });
    let batch = call(
        state,
        QUERY_UPDATE_MANY,
        "User",
        json!({
            "filter": filter, "data": { "invitedById": null }
        }),
    )
    .await;
    assert_eq!(batch["count"], 260);
    assert_eq!(
        call(
            state,
            QUERY_DELETE_MANY,
            "User",
            json!({ "filter": filter })
        )
        .await["count"],
        0
    );

    let batch = call(
        state,
        QUERY_DELETE_MANY,
        "User",
        json!({
            "filter": { "id": { "gte": 100 }, "invitedBy": { "none": { "id": 2 } } }
        }),
    )
    .await;
    assert_eq!(batch["count"], 260);
    assert_eq!(
        ids(
            &find_many(state, "User", json!({ "orderBy": BY_ID() })).await,
            "rc_users"
        ),
        [1, 2, 3, 4]
    );

    let invalid = call_rpc_response(
        state,
        QUERY_DELETE_MANY,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "User",
            "filter": { "invitedBy": { "some": { "notAField": 1 } } }
        }),
    )
    .await;
    assert!(invalid.error.unwrap().message.contains("notAField"));
}

async fn run(state: &EngineState) {
    seed(state).await;
    relation_filters_on_self_relations(state).await;
    counts_of_the_rows_a_read_returns(state).await;
    counts_in_a_projection(state).await;
    counts_of_included_rows(state).await;
    ordering_by_a_count(state).await;
    a_count_filter_is_not_replayed_from_the_plan_cache(state).await;
    invalid_counts_are_rejected(state).await;
    both_row_formats_carry_the_counts(state).await;
    mutations_with_relation_filters_target_the_matching_rows(state).await;
}

#[tokio::test]
async fn sqlite_relation_counts() {
    let (state, _dir) = sqlite_state("relation-counts", &schema("sqlite")).await;
    run(&state).await;
}

/// Create fresh tables on a server database, run `test`, and leave nothing behind.
async fn on_server<F>(provider: DatabaseProvider, schema_provider: &str, url: String, test: F)
where
    F: AsyncFnOnce(&EngineState),
{
    let quote = if schema_provider == "mysql" { '`' } else { '"' };
    let drop_all = || {
        TABLES
            .iter()
            .map(|table| format!("DROP TABLE IF EXISTS {quote}{table}{quote}"))
            .collect::<Vec<_>>()
    };
    let ir = parse_ir(&schema(schema_provider));
    let state = EngineState::new(ir.clone(), url, None).await.unwrap();
    state.execute_ddl_sql(drop_all()).await.unwrap();
    let ddl = DdlGenerator::new(provider)
        .generate_create_tables(&ir)
        .unwrap();
    state.execute_ddl_sql(ddl).await.unwrap();
    test(&state).await;
    state.execute_ddl_sql(drop_all()).await.unwrap();
}

#[tokio::test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
async fn postgres_relation_counts() {
    let url = std::env::var("NAUTILUS_TEST_POSTGRES_URL")
        .expect("set NAUTILUS_TEST_POSTGRES_URL for the PostgreSQL relation count tests");
    on_server(
        DatabaseProvider::Postgres,
        "postgresql",
        url,
        async |state| run(state).await,
    )
    .await;
}

#[tokio::test]
#[ignore = "requires MySQL; set NAUTILUS_TEST_MYSQL_URL"]
async fn mysql_relation_counts() {
    let url = std::env::var("NAUTILUS_TEST_MYSQL_URL")
        .expect("set NAUTILUS_TEST_MYSQL_URL for the MySQL relation count tests");
    on_server(DatabaseProvider::Mysql, "mysql", url, async |state| {
        run(state).await
    })
    .await;
}
