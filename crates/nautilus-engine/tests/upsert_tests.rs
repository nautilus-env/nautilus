mod common;

use common::{call_rpc_json, call_rpc_response, parse_ir, sqlite_state};
use nautilus_engine::EngineState;
use nautilus_migrate::{DatabaseProvider, DdlGenerator};
use nautilus_protocol::{
    PROTOCOL_VERSION, ProtocolError, QUERY_FIND_MANY, QUERY_UPSERT, TRANSACTION_COMMIT,
    TRANSACTION_START,
};
use serde_json::{Value, json};

fn schema_source(provider: &str, table: &str) -> String {
    format!(
        r#"
datasource db {{
  provider = "{provider}"
  url = env("DATABASE_URL")
}}

model Customer {{
  id BigInt @id @default(autoincrement())
  email String @unique @map("customer_email")
  note String
  visits Int @default(0)
  updatedAt DateTime @updatedAt @map("updated_at")
  @@map("{table}")
}}

model Booking {{
  id Int @id @default(autoincrement())
  room String
  night Int
  note String
  @@unique([room, night])
  @@map("{table}_bookings")
}}
"#
    )
}

async fn upsert(
    state: &EngineState,
    model: &str,
    filter: Value,
    create: Value,
    update: Value,
    return_data: bool,
) -> Value {
    call_rpc_json(
        state,
        QUERY_UPSERT,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": model,
            "filter": filter,
            "create": create,
            "update": update,
            "returnData": return_data,
        }),
    )
    .await
}

#[tokio::test]
async fn upsert_rejects_unhandled_keys_before_writing_either_branch() {
    let (state, _dir) = sqlite_state("upsert-branch-input", r#"
datasource db { provider = "sqlite" url = "sqlite::memory:" }
model Parent { id Int @id name String children Child[] }
model Child { id Int @id parentId Int parent Parent @relation(fields: [parentId], references: [id]) }
"#).await;

    let valid_create = json!({"id": 1, "name": "kept"});
    for (create, update, message) in [
        (
            json!({"id": 1, "name": "dropped?", "nmae": "typo"}),
            json!({}),
            "no field 'nmae'",
        ),
        (
            valid_create.clone(),
            json!({"nmae": "typo"}),
            "no field 'nmae'",
        ),
        (
            json!({"id": 1, "name": "dropped?", "children": {"create": {"id": 1}}}),
            json!({}),
            "create does not support nested writes",
        ),
        (
            valid_create.clone(),
            json!({"children": {"deleteMany": true}}),
            "update does not support nested writes",
        ),
    ] {
        let response = call_rpc_response(
            &state,
            QUERY_UPSERT,
            json!({
                "protocolVersion": PROTOCOL_VERSION, "model": "Parent", "filter": {"id": 1},
                "create": create, "update": update,
            }),
        )
        .await;
        let error = response.error.expect("unhandled upsert input must fail");
        assert!(error.message.contains(message), "{}", error.message);
    }
    let rows = call_rpc_json(
        &state,
        QUERY_FIND_MANY,
        json!({
            "protocolVersion": PROTOCOL_VERSION, "model": "Parent",
        }),
    )
    .await;
    assert_eq!(rows["data"], json!([]));
    let created = upsert(
        &state,
        "Parent",
        json!({"id": 1}),
        valid_create,
        json!({}),
        true,
    )
    .await;
    assert_eq!(created["data"][0]["Parent__name"], "kept");
}

async fn empty_update_returns_the_existing_row(state: &EngineState, table: &str) {
    let created = upsert(
        state,
        "Customer",
        json!({"email": "a@example.com"}),
        json!({
            "email": "a@example.com", "note": "original", "updatedAt": "2001-01-01T00:00:00Z",
        }),
        json!({}),
        true,
    )
    .await;
    let existing = upsert(
        state,
        "Customer",
        json!({"email": "a@example.com"}),
        json!({
            "email": "a@example.com", "note": "replacement", "updatedAt": "2020-01-01T00:00:00Z",
        }),
        json!({}),
        true,
    )
    .await;
    assert_eq!(created["count"], json!(1));
    assert_eq!(existing["count"], json!(1));
    assert_eq!(existing["data"], created["data"]);
    assert_eq!(
        existing["data"][0][format!("{table}__note")],
        json!("original")
    );

    let conflict = upsert(
        state,
        "Customer",
        json!({"email": "a@example.com"}),
        json!({
            "email": "a@example.com", "note": "replacement",
        }),
        json!({}),
        false,
    )
    .await;
    assert_eq!(conflict["count"], json!(0));
    let inserted = upsert(
        state,
        "Customer",
        json!({"email": "b@example.com"}),
        json!({
            "email": "b@example.com", "note": "second",
        }),
        json!({}),
        false,
    )
    .await;
    assert_eq!(inserted["count"], json!(1));

    let updated = upsert(
        state,
        "Customer",
        json!({"email": "a@example.com"}),
        json!({
            "email": "a@example.com", "note": "unused",
        }),
        json!({"note": "changed"}),
        true,
    )
    .await;
    assert_eq!(
        updated["data"][0][format!("{table}__id")],
        created["data"][0][format!("{table}__id")]
    );
    assert_eq!(
        updated["data"][0][format!("{table}__note")],
        json!("changed")
    );

    let key = json!({"night": 7, "room": "A"});
    let first = upsert(
        state,
        "Booking",
        key.clone(),
        json!({
            "room": "A", "night": 7, "note": "original",
        }),
        json!({}),
        true,
    )
    .await;
    let second = upsert(
        state,
        "Booking",
        key,
        json!({
            "room": "A", "night": 7, "note": "replacement",
        }),
        json!({}),
        true,
    )
    .await;
    assert_eq!(second["count"], json!(1));
    assert_eq!(second["data"], first["data"]);

    let rows = call_rpc_json(
        state,
        QUERY_FIND_MANY,
        json!({
            "protocolVersion": PROTOCOL_VERSION, "model": "Booking", "args": {},
        }),
    )
    .await;
    assert_eq!(rows["data"].as_array().unwrap().len(), 1);
}

/// `increment` in the update half reads the stored row. PostgreSQL refused
/// the column it names as ambiguous between the table and `EXCLUDED`.
async fn an_operator_in_the_update_reads_the_stored_row(state: &EngineState, table: &str) {
    let filter = json!({ "email": "ops@example.com" });
    let create = json!({ "email": "ops@example.com", "note": "first", "visits": 1 });
    let increment = |by: i64| json!({ "visits": { "increment": by } });
    let first = upsert(
        state,
        "Customer",
        filter.clone(),
        create.clone(),
        increment(1),
        true,
    )
    .await;
    assert_eq!(first["data"][0][format!("{table}__visits")], json!(1));
    let second = upsert(state, "Customer", filter, create, increment(2), true).await;
    assert_eq!(second["data"][0][format!("{table}__visits")], json!(3));
}

async fn upsert_requires_the_same_unique_key_in_where_and_create(state: &EngineState, table: &str) {
    let booked = upsert(
        state,
        "Booking",
        json!({"room": {"eq": "B"}, "night": 2}),
        json!({"room": "B", "night": 2, "note": "original"}),
        json!({"note": "updated"}),
        true,
    )
    .await;
    assert_eq!(
        booked["data"][0][format!("{table}_bookings__note")],
        "original"
    );

    for filter in [
        json!({"room": "B", "night": 1}),
        json!({"room": "B", "night": {"gt": 1}}),
        json!({"room": "B", "night": null}),
    ] {
        let response = call_rpc_response(
            state,
            QUERY_UPSERT,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "model": "Booking", "filter": filter,
                "create": {"room": "B", "night": 2, "note": "unused"},
                "update": {"note": "wrong row"},
            }),
        )
        .await;
        assert!(response.error.is_some(), "accepted selector {filter}");
    }

    let rows = call_rpc_json(
        state,
        QUERY_FIND_MANY,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "Booking", "args": {"where": {"room": "B"}},
        }),
    )
    .await;
    assert_eq!(rows["data"], booked["data"]);
}

#[tokio::test]
async fn sqlite_upsert_requires_the_same_unique_key_in_where_and_create() {
    let (state, _dir) = sqlite_state("target-upsert", &schema_source("sqlite", "customers")).await;
    upsert_requires_the_same_unique_key_in_where_and_create(&state, "customers").await;
}

async fn concurrent_upserts_can_commit_after_a_conflict(state: &EngineState, table: &str) {
    upsert(
        state,
        "Customer",
        json!({"id": 80}),
        json!({
            "id": 80, "email": "taken@example.com", "note": "existing",
        }),
        json!({}),
        true,
    )
    .await;
    let tx = call_rpc_json(
        state,
        TRANSACTION_START,
        json!({"protocolVersion": PROTOCOL_VERSION}),
    )
    .await;
    let payload = |id, email| {
        json!({
            "protocolVersion": PROTOCOL_VERSION, "model": "Customer", "transactionId": tx["id"],
            "filter": {"id": id}, "create": {"id": id, "email": email, "note": "new"}, "update": {},
        })
    };
    let (conflict, saved) = tokio::join!(
        call_rpc_response(state, QUERY_UPSERT, payload(81, "taken@example.com")),
        call_rpc_json(state, QUERY_UPSERT, payload(82, "fresh@example.com")),
    );
    assert_eq!(
        conflict.error.unwrap().code,
        nautilus_protocol::error::ERR_UNIQUE_CONSTRAINT
    );
    assert_eq!(saved["count"], 1);
    call_rpc_json(
        state,
        TRANSACTION_COMMIT,
        json!({"protocolVersion": PROTOCOL_VERSION, "id": tx["id"]}),
    )
    .await;
    let rows = call_rpc_json(state, QUERY_FIND_MANY, json!({
        "protocolVersion": PROTOCOL_VERSION, "model": "Customer", "args": {"where": {"id": {"in": [81, 82]}}},
    })).await;
    assert_eq!(rows["data"].as_array().unwrap().len(), 1);
    assert_eq!(rows["data"][0][format!("{table}__id")], 82);
}

#[tokio::test]
async fn sqlite_an_operator_in_the_update_reads_the_stored_row() {
    let (state, _dir) =
        sqlite_state("operator-upsert", &schema_source("sqlite", "customers")).await;
    an_operator_in_the_update_reads_the_stored_row(&state, "customers").await;
}

#[tokio::test]
async fn sqlite_empty_update_returns_the_existing_row() {
    let (state, _dir) = sqlite_state("empty-upsert", &schema_source("sqlite", "customers")).await;
    empty_update_returns_the_existing_row(&state, "customers").await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
async fn postgres_empty_update_returns_the_existing_row() {
    let url = std::env::var("NAUTILUS_TEST_POSTGRES_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .expect("set NAUTILUS_TEST_POSTGRES_URL for the PostgreSQL regression test");
    let table = format!("empty_upsert_{}", uuid::Uuid::new_v4().simple());
    let schema = parse_ir(&schema_source("postgresql", &table));
    let ddl = DdlGenerator::new(DatabaseProvider::Postgres)
        .generate_create_tables(&schema)
        .unwrap();
    let state = EngineState::new(schema, url, None).await.unwrap();
    state.execute_ddl_sql(ddl).await.unwrap();
    empty_update_returns_the_existing_row(&state, &table).await;
    an_operator_in_the_update_reads_the_stored_row(&state, &table).await;
    upsert_requires_the_same_unique_key_in_where_and_create(&state, &table).await;
    concurrent_upserts_can_commit_after_a_conflict(&state, &table).await;
    state
        .execute_ddl_sql(vec![
            format!("DROP TABLE \"{table}_bookings\""),
            format!("DROP TABLE \"{table}\""),
        ])
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires MySQL; set NAUTILUS_TEST_MYSQL_URL"]
async fn mysql_upsert_updates_only_the_selected_unique_key() {
    let url = std::env::var("NAUTILUS_TEST_MYSQL_URL").expect("set NAUTILUS_TEST_MYSQL_URL");
    let table = format!("target_upsert_{}", uuid::Uuid::new_v4().simple());
    let source = schema_source("mysql", &table)
        .replace("email String", "email VarChar(100)")
        .replace("room String", "room VarChar(100)");
    let schema = parse_ir(&source);
    let ddl = DdlGenerator::new(DatabaseProvider::Mysql)
        .generate_create_tables(&schema)
        .unwrap();
    let state = EngineState::new(schema, url, None).await.unwrap();
    state.execute_ddl_sql(ddl).await.unwrap();
    upsert_requires_the_same_unique_key_in_where_and_create(&state, &table).await;

    let original = upsert(
        &state,
        "Customer",
        json!({"id": 1}),
        json!({"id": 1, "email": "first@example.com", "note": "original"}),
        json!({}),
        true,
    )
    .await;
    for return_data in [false, true] {
        let response = call_rpc_response(
            &state,
            QUERY_UPSERT,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "model": "Customer", "filter": {"id": 2}, "returnData": return_data,
                "create": {"id": 2, "email": "first@example.com", "note": "insert"},
                "update": {"note": "wrong row"},
            }),
        )
        .await;
        assert_eq!(
            response.error.unwrap().code,
            ProtocolError::UniqueConstraintViolation(String::new()).code()
        );
    }
    let rows = call_rpc_json(
        &state,
        QUERY_FIND_MANY,
        json!({"protocolVersion": PROTOCOL_VERSION, "model": "Customer"}),
    )
    .await;
    assert_eq!(rows["data"], original["data"]);

    let changed = upsert(
        &state,
        "Customer",
        json!({"email": "first@example.com"}),
        json!({"id": 2, "email": "first@example.com", "note": "insert"}),
        json!({"id": 3, "email": "changed@example.com", "note": "updated"}),
        true,
    )
    .await;
    assert_eq!(changed["data"][0][format!("{table}__id")], 3);
    assert_eq!(changed["data"][0][format!("{table}__note")], "updated");
    concurrent_upserts_can_commit_after_a_conflict(&state, &table).await;

    state
        .execute_ddl_sql(vec![
            format!("DROP TABLE `{table}_bookings`"),
            format!("DROP TABLE `{table}`"),
        ])
        .await
        .unwrap();
}
