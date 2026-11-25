//! `mode: "insensitive"` on every operator of a text field, in a plain filter,
//! a relation filter, an include, a count, a mutation and a `having`: both
//! sides are folded with `LOWER`, and the wildcards of `contains` stay
//! literal.

mod common;

use common::{call_rpc_json, parse_ir, sqlite_state};

use nautilus_engine::EngineState;
use nautilus_migrate::{DatabaseProvider, DdlGenerator};
use nautilus_protocol::{
    PROTOCOL_VERSION, QUERY_COUNT, QUERY_CREATE, QUERY_FIND_FIRST, QUERY_FIND_MANY, QUERY_GROUP_BY,
    QUERY_UPDATE_MANY,
};
use serde_json::{Value as JsonValue, json};

/// The tables of [`schema`], in an order they can be dropped in.
const TABLES: [&str; 2] = ["ci_notes", "ci_people"];

/// The schema on `provider`; `code` is a `VarChar` where the provider has one.
fn schema(provider: &str) -> String {
    let code = if provider == "sqlite" {
        "String"
    } else {
        "VarChar(8)"
    };
    format!(
        r#"
datasource db {{
  provider = "{provider}"
  url      = env("DATABASE_URL")
}}

model Person {{
  id    Int        @id
  email String
  name  String?
  code  {code}
  notes Note[]

  @@map("ci_people")
}}

model Note {{
  id       Int    @id
  title    String
  personId Int
  person   Person @relation(fields: [personId], references: [id])

  @@map("ci_notes")
}}
"#
    )
}

const PEOPLE: [(i64, &str, Option<&str>, &str); 7] = [
    (1, "Alice@Example.COM", Some("ALICE"), "AB-1"),
    (2, "alice@example.com", Some("alice"), "ab-2"),
    (3, "bob@Example.org", None, "CD-3"),
    (4, "Carol_100%@x.io", Some("Carol"), "cd_4"),
    (5, "CAROLX100%@x.io", Some("carl"), "EF-5"),
    (6, "ÉLODIE@x.fr", Some("Élodie"), "ef-6"),
    (7, "élodie@x.fr", Some("élodie"), "GH-7"),
];

const NOTES: [(i64, &str, i64); 4] = [
    (11, "Rust Tips", 1),
    (21, "cooking", 2),
    (31, "RUSTY nails", 3),
    (32, "rust belt", 3),
];

/// What the database folds on its own.
struct Folding {
    /// `LOWER` folds non-ASCII letters (SQLite folds only ASCII).
    unicode: bool,
    /// A plain `=` on text already ignores case (MySQL's default collation).
    default_eq_ignores_case: bool,
}

async fn call(state: &EngineState, method: &str, model: &str, args: JsonValue) -> JsonValue {
    call_rpc_json(
        state,
        method,
        json!({ "protocolVersion": PROTOCOL_VERSION, "model": model, "args": args }),
    )
    .await
}

fn ids(result: &JsonValue) -> Vec<i64> {
    result["data"]
        .as_array()
        .expect("data should be an array")
        .iter()
        .map(|row| {
            row["ci_people__id"]
                .as_i64()
                .expect("id should be an integer")
        })
        .collect()
}

async fn seed(state: &EngineState) {
    for (id, email, name, code) in PEOPLE {
        call_rpc_json(
            state,
            QUERY_CREATE,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "model": "Person",
                "data": { "id": id, "email": email, "name": name, "code": code }
            }),
        )
        .await;
    }
    for (id, title, person) in NOTES {
        call_rpc_json(
            state,
            QUERY_CREATE,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "model": "Note",
                "data": { "id": id, "title": title, "personId": person }
            }),
        )
        .await;
    }
}

async fn people(state: &EngineState, filter: JsonValue) -> Vec<i64> {
    let result = call(
        state,
        QUERY_FIND_MANY,
        "Person",
        json!({ "where": filter, "orderBy": [{ "id": "asc" }] }),
    )
    .await;
    ids(&result)
}

fn insensitive(mut operators: JsonValue) -> JsonValue {
    operators["mode"] = json!("insensitive");
    operators
}

async fn every_operator_ignores_case(state: &EngineState, folding: &Folding) {
    let cases: Vec<(&str, JsonValue, Vec<i64>)> = vec![
        ("email", json!({ "eq": "alice@example.com" }), vec![1, 2]),
        ("email", json!({ "eq": "ALICE@EXAMPLE.COM" }), vec![1, 2]),
        (
            "email",
            json!({ "not": "ALICE@example.com" }),
            vec![3, 4, 5, 6, 7],
        ),
        (
            "email",
            json!({ "in": ["ALICE@example.com", "BOB@EXAMPLE.ORG", null] }),
            vec![1, 2, 3],
        ),
        (
            "email",
            json!({ "notIn": ["ALICE@example.com", "BOB@EXAMPLE.ORG"] }),
            vec![4, 5, 6, 7],
        ),
        ("email", json!({ "contains": "EXAMPLE" }), vec![1, 2, 3]),
        ("email", json!({ "contains": "L_100%" }), vec![4]),
        ("email", json!({ "startsWith": "CAROL" }), vec![4, 5]),
        ("email", json!({ "endsWith": ".IO" }), vec![4, 5]),
        ("email", json!({ "like": "A%" }), vec![1, 2]),
        ("name", json!({ "gte": "B", "lt": "D" }), vec![4, 5]),
        ("name", json!({ "eq": null }), vec![3]),
        (
            "name",
            json!({ "startsWith": "AL", "isNull": false }),
            vec![1, 2],
        ),
        (
            "code",
            json!({ "in": ["ab-1", "AB-2", "cd_4"] }),
            vec![1, 2, 4],
        ),
        ("code", json!({ "endsWith": "_4" }), vec![4]),
    ];
    for (field, operators, expected) in cases {
        let filter = json!({ field: insensitive(operators) });
        assert_eq!(people(state, filter.clone()).await, expected, "{filter}");
    }

    let long: Vec<String> = (1..=12)
        .map(|n| format!("NOBODY{n}@X.IO"))
        .chain(["ALICE@example.com".to_string()])
        .collect();
    assert_eq!(
        people(
            state,
            json!({ "email": insensitive(json!({ "in": long })) })
        )
        .await,
        vec![1, 2],
        "a list of thirteen values"
    );

    let accented = people(
        state,
        json!({ "email": insensitive(json!({ "eq": "élodie@x.fr" })) }),
    )
    .await;
    assert_eq!(accented, if folding.unicode { vec![6, 7] } else { vec![7] });

    assert_eq!(
        people(
            state,
            json!({ "email": { "eq": "alice@example.com", "mode": "default" } })
        )
        .await,
        if folding.default_eq_ignores_case {
            vec![1, 2]
        } else {
            vec![2]
        }
    );
}

/// The `findMany` plan cache keys a folded predicate apart from a plain one
/// on the same column and operator, and replays each with new values.
async fn cached_plans_keep_the_mode(state: &EngineState, folding: &Folding) {
    let plain = |folded: Vec<i64>, exact: Vec<i64>| {
        if folding.default_eq_ignores_case {
            folded
        } else {
            exact
        }
    };
    for (operators, expected) in [
        (
            insensitive(json!({ "eq": "ALICE@EXAMPLE.COM" })),
            vec![1, 2],
        ),
        (insensitive(json!({ "eq": "BOB@EXAMPLE.ORG" })), vec![3]),
        (
            json!({ "eq": "ALICE@EXAMPLE.COM" }),
            plain(vec![1, 2], vec![]),
        ),
        (
            json!({ "eq": "alice@example.com" }),
            plain(vec![1, 2], vec![2]),
        ),
        (insensitive(json!({ "eq": "carol_100%@X.IO" })), vec![4]),
    ] {
        let filter = json!({ "code": { "isNull": false }, "email": operators });
        assert_eq!(people(state, filter.clone()).await, expected, "{filter}");
    }
}

/// The rows a `groupBy` counted across its groups. MySQL's default collation
/// groups `ALICE` with `alice`, so the number of groups depends on the
/// database; the rows they hold do not.
fn grouped_rows(groups: &JsonValue) -> i64 {
    groups["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|group| group["_count"]["_all"].as_i64().unwrap())
        .sum()
}

async fn relations_counts_and_writes(state: &EngineState) {
    assert_eq!(
        people(
            state,
            json!({ "notes": { "some": { "title": insensitive(json!({ "contains": "rust" })) } } })
        )
        .await,
        vec![1, 3]
    );
    assert_eq!(
        people(
            state,
            json!({ "notes": { "every": { "title": insensitive(json!({ "startsWith": "RUST" })) } } })
        )
        .await,
        vec![1, 3, 4, 5, 6, 7]
    );

    let with_notes = call(
        state,
        QUERY_FIND_MANY,
        "Person",
        json!({
            "where": { "id": { "in": [1, 2, 3] } },
            "orderBy": [{ "id": "asc" }],
            "include": { "notes": {
                "where": { "title": insensitive(json!({ "startsWith": "rust" })) },
                "orderBy": [{ "id": "asc" }]
            } }
        }),
    )
    .await;
    let included: Vec<Vec<i64>> = with_notes["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|person| {
            person["notes_json"]
                .as_array()
                .unwrap()
                .iter()
                .map(|note| note["id"].as_i64().unwrap())
                .collect()
        })
        .collect();
    assert_eq!(included, vec![vec![11], vec![], vec![31, 32]]);

    let count = call(
        state,
        QUERY_COUNT,
        "Person",
        json!({ "where": { "email": insensitive(json!({ "endsWith": ".IO" })) } }),
    )
    .await;
    assert_eq!(count, json!({ "count": 2 }));

    let first = call(
        state,
        QUERY_FIND_FIRST,
        "Person",
        json!({
            "where": { "email": insensitive(json!({ "eq": "ALICE@example.com" })) },
            "orderBy": [{ "id": "desc" }]
        }),
    )
    .await;
    assert_eq!(ids(&first), vec![2]);

    let groups = call(
        state,
        QUERY_GROUP_BY,
        "Person",
        json!({
            "by": ["name"],
            "count": { "_all": true },
            "having": { "name": insensitive(json!({ "eq": "alice" })) }
        }),
    )
    .await;
    assert_eq!(grouped_rows(&groups), 2);

    let groups = call(
        state,
        QUERY_GROUP_BY,
        "Person",
        json!({
            "by": ["code"],
            "count": { "_all": true },
            "having": { "_max": { "email": insensitive(json!({ "startsWith": "ALICE" })) } }
        }),
    )
    .await;
    assert_eq!(grouped_rows(&groups), 2);

    let updated = call_rpc_json(
        state,
        QUERY_UPDATE_MANY,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "Person",
            "filter": { "email": insensitive(json!({ "contains": "EXAMPLE" })) },
            "data": { "code": "seen" }
        }),
    )
    .await;
    assert_eq!(updated["count"], json!(3));
    assert_eq!(
        people(
            state,
            json!({ "code": insensitive(json!({ "eq": "SEEN" })) })
        )
        .await,
        vec![1, 2, 3]
    );
}

async fn run(state: &EngineState, folding: Folding) {
    seed(state).await;
    every_operator_ignores_case(state, &folding).await;
    cached_plans_keep_the_mode(state, &folding).await;
    relations_counts_and_writes(state).await;
}

#[tokio::test]
async fn sqlite_insensitive_filters_fold_both_sides() {
    let (state, _dir) = sqlite_state("case-insensitive", &schema("sqlite")).await;
    run(
        &state,
        Folding {
            unicode: false,
            default_eq_ignores_case: false,
        },
    )
    .await;
}

/// Create fresh tables on a server database, run `test`, and leave nothing behind.
async fn on_server<F>(provider: DatabaseProvider, schema_provider: &str, url: String, test: F)
where
    F: AsyncFnOnce(&EngineState),
{
    let quote = if schema_provider == "mysql" { '`' } else { '"' };
    let drop_tables = || {
        TABLES
            .iter()
            .map(|table| format!("DROP TABLE IF EXISTS {quote}{table}{quote}"))
            .collect::<Vec<_>>()
    };
    let ir = parse_ir(&schema(schema_provider));
    let state = EngineState::new(ir.clone(), url, None).await.unwrap();
    state.execute_ddl_sql(drop_tables()).await.unwrap();
    let ddl = DdlGenerator::new(provider)
        .generate_create_tables(&ir)
        .unwrap();
    state.execute_ddl_sql(ddl).await.unwrap();
    test(&state).await;
    state.execute_ddl_sql(drop_tables()).await.unwrap();
}

#[tokio::test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
async fn postgres_insensitive_filters_fold_both_sides() {
    let url = std::env::var("NAUTILUS_TEST_POSTGRES_URL")
        .expect("set NAUTILUS_TEST_POSTGRES_URL for the PostgreSQL case-insensitive tests");
    on_server(
        DatabaseProvider::Postgres,
        "postgresql",
        url,
        async |state| {
            run(
                state,
                Folding {
                    unicode: true,
                    default_eq_ignores_case: false,
                },
            )
            .await
        },
    )
    .await;
}

#[tokio::test]
#[ignore = "requires MySQL; set NAUTILUS_TEST_MYSQL_URL"]
async fn mysql_insensitive_filters_fold_both_sides() {
    let url = std::env::var("NAUTILUS_TEST_MYSQL_URL")
        .expect("set NAUTILUS_TEST_MYSQL_URL for the MySQL case-insensitive tests");
    on_server(DatabaseProvider::Mysql, "mysql", url, async |state| {
        run(
            state,
            Folding {
                unicode: true,
                default_eq_ignores_case: true,
            },
        )
        .await
    })
    .await;
}
