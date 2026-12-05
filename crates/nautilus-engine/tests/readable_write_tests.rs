//! Values a write accepts are stored as something the table reads back: a
//! JSON document of any shape, a composite stored as JSON, and on SQLite a
//! decimal, which the column holds as a 64-bit float.

mod common;

use common::{call_rpc_json, call_rpc_response, parse_ir, sqlite_state};

use nautilus_engine::{EnginePoolOptions, EngineState};
use nautilus_migrate::{DatabaseProvider, DdlGenerator};
use nautilus_protocol::{
    PROTOCOL_VERSION, QUERY_CREATE, QUERY_CREATE_MANY, QUERY_FIND_MANY, QUERY_UPDATE,
    QUERY_UPDATE_MANY, error::ERR_INVALID_REQUEST_PARAMS,
};
use serde_json::{Value as JsonValue, json};

fn document_schema(provider: &str) -> String {
    format!(
        r#"
datasource db {{
  provider = "{provider}"
  url      = env("DATABASE_URL")
}}

model Doc {{
  id   Int   @id
  body Json?
}}
"#
    )
}

const LEDGER_SCHEMA: &str = r#"
datasource db {
  provider = "sqlite"
  url      = env("DATABASE_URL")
}

type Address {
  city String
}

model Ledger {
  id     Int             @id
  amount Decimal(38, 0)?
  home   Address?        @store(json)
  past   Address[]       @store(json)
}
"#;

async fn call(state: &EngineState, model: &str, method: &str, params: JsonValue) -> JsonValue {
    call_rpc_json(state, method, with_model(model, params)).await
}

async fn refusal(state: &EngineState, model: &str, method: &str, params: JsonValue) -> String {
    let response = call_rpc_response(state, method, with_model(model, params.clone())).await;
    let error = response
        .error
        .unwrap_or_else(|| panic!("{method} with {params} should be refused"));
    error.message
}

fn with_model(model: &str, params: JsonValue) -> JsonValue {
    let mut body = json!({ "protocolVersion": PROTOCOL_VERSION, "model": model });
    for (key, value) in params.as_object().unwrap() {
        body[key] = value.clone();
    }
    body
}

async fn column(state: &EngineState, model: &str, field: &str) -> Vec<JsonValue> {
    let found = call(
        state,
        model,
        QUERY_FIND_MANY,
        json!({ "args": { "orderBy": [{ "id": "asc" }] } }),
    )
    .await;
    found["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row[format!("{model}__{field}")].clone())
        .collect()
}

/// A string, a number or a boolean is a document of its own, and a string
/// that spells JSON stays a string.
async fn json_documents(state: &EngineState) {
    let documents = [
        json!("text"),
        json!("{\"a\":1}"),
        json!("42"),
        json!(true),
        json!(7),
        json!(1.5),
        json!([1, "a"]),
        json!({ "a": 1 }),
        json!(null),
    ];
    for (index, document) in documents.iter().enumerate() {
        let created = call(
            state,
            "Doc",
            QUERY_CREATE,
            json!({ "data": { "id": index + 1, "body": document } }),
        )
        .await;
        assert_eq!(&created["data"][0]["Doc__body"], document);
    }
    call(
        state,
        "Doc",
        QUERY_CREATE_MANY,
        json!({ "data": [{ "id": 100, "body": "unread" }], "returnData": false }),
    )
    .await;
    call(
        state,
        "Doc",
        QUERY_UPDATE,
        json!({ "filter": { "id": 1 }, "data": { "body": "changed" } }),
    )
    .await;

    let mut expected = documents.to_vec();
    expected[0] = json!("changed");
    expected.push(json!("unread"));
    assert_eq!(column(state, "Doc", "body").await, expected);
}

#[tokio::test]
async fn sqlite_stores_json_documents_of_every_shape() {
    let (state, _dir) = sqlite_state("json-documents", &document_schema("sqlite")).await;
    json_documents(&state).await;
}

async fn on_server(provider: DatabaseProvider, schema_provider: &str, url: String) {
    let drop_table = if schema_provider == "mysql" {
        "DROP TABLE IF EXISTS `Doc`"
    } else {
        "DROP TABLE IF EXISTS \"Doc\""
    };
    let ir = parse_ir(&document_schema(schema_provider));
    let one_connection = EnginePoolOptions::new().max_connections(1);
    let state = EngineState::new_with_engine_pool_options(ir.clone(), url, None, one_connection)
        .await
        .unwrap();
    state
        .execute_ddl_sql(vec![drop_table.to_string()])
        .await
        .unwrap();
    let ddl = DdlGenerator::new(provider)
        .generate_create_tables(&ir)
        .unwrap();
    state.execute_ddl_sql(ddl).await.unwrap();
    json_documents(&state).await;
    state
        .execute_ddl_sql(vec![drop_table.to_string()])
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
async fn postgres_stores_json_documents_of_every_shape() {
    let url = std::env::var("NAUTILUS_TEST_POSTGRES_URL")
        .expect("set NAUTILUS_TEST_POSTGRES_URL for the PostgreSQL tests");
    on_server(DatabaseProvider::Postgres, "postgresql", url).await;
}

#[tokio::test]
#[ignore = "requires MySQL; set NAUTILUS_TEST_MYSQL_URL"]
async fn mysql_stores_json_documents_of_every_shape() {
    let url = std::env::var("NAUTILUS_TEST_MYSQL_URL")
        .expect("set NAUTILUS_TEST_MYSQL_URL for the MySQL tests");
    on_server(DatabaseProvider::Mysql, "mysql", url).await;
}

#[tokio::test]
async fn sqlite_composite_stored_as_json_takes_only_objects() {
    let (state, _dir) = sqlite_state("composite-documents", LEDGER_SCHEMA).await;

    for (id, data) in [
        (1, json!({ "home": "Rome" })),
        (2, json!({ "home": 5 })),
        (3, json!({ "past": [{ "city": "Turin" }, "Rome"] })),
    ] {
        let mut data = data;
        data["id"] = json!(id);
        let message = refusal(&state, "Ledger", QUERY_CREATE, json!({ "data": data })).await;
        assert!(
            message.contains("Composite type 'Address' of field")
                && message.contains("expects a JSON object"),
            "{message}"
        );
    }

    call(
        &state,
        "Ledger",
        QUERY_CREATE,
        json!({ "data": { "id": 4, "home": { "city": "Rome" }, "past": [{ "city": "Turin" }] } }),
    )
    .await;
    assert_eq!(
        column(&state, "Ledger", "home").await,
        [json!({ "city": "Rome" })]
    );
    assert_eq!(
        column(&state, "Ledger", "past").await,
        [json!([{ "city": "Turin" }])]
    );
}

fn shipment_schema(provider: &str) -> String {
    let storage = if provider == "postgresql" {
        ""
    } else {
        "@store(json)"
    };
    format!(
        r#"
datasource db {{
  provider = "{provider}"
  url      = env("DATABASE_URL")
}}

enum ShipmentKind {{
  BOX
  BAG @map("bag")
}}

type ShipmentParcel {{
  city    String
  zipCode Int?          @map("zip_code")
  kind    ShipmentKind?
  sentAt  DateTime?
}}

model Shipment {{
  id     Int              @id
  parcel ShipmentParcel?  {storage}
  past   ShipmentParcel[] {storage}
}}
"#
    )
}

/// A composite value is checked against its type before anything is written,
/// whether the column stores it as JSON or as a PostgreSQL composite.
async fn composite_writes(state: &EngineState, stored_as_json: bool) {
    for (id, parcel) in [
        json!({}),
        json!({ "zipCode": 1 }),
        json!({ "city": null }),
        json!({ "city": 5 }),
        json!({ "city": "R", "zipCode": "notint" }),
        json!({ "city": "R", "bogus": 1 }),
        json!({ "city": "R", "kind": "NOPE" }),
        json!({ "city": "R", "kind": "bag" }),
        json!({ "city": "R", "sentAt": "not a date" }),
    ]
    .into_iter()
    .enumerate()
    {
        let message = refusal(
            state,
            "Shipment",
            QUERY_CREATE,
            json!({ "data": { "id": id, "parcel": parcel } }),
        )
        .await;
        assert!(message.contains("'parcel"), "{parcel}: {message}");
        let message = refusal(
            state,
            "Shipment",
            QUERY_CREATE,
            json!({ "data": { "id": id, "past": [{ "city": "R" }, parcel] } }),
        )
        .await;
        assert!(message.contains("'past[1]"), "{parcel}: {message}");
    }
    refusal(
        state,
        "Shipment",
        QUERY_CREATE_MANY,
        json!({ "data": [
            { "id": 1, "parcel": { "city": "Rome" } },
            { "id": 2, "parcel": { "city": "Rome", "bogus": 1 } }
        ] }),
    )
    .await;
    assert_eq!(
        column(state, "Shipment", "parcel").await,
        [] as [JsonValue; 0]
    );

    let created = call(
        state,
        "Shipment",
        QUERY_CREATE,
        json!({ "data": {
            "id": 1,
            "parcel": { "zip_code": 100, "kind": "BAG", "city": "Rome" },
            "past": [{ "city": "Turin" }, null]
        } }),
    )
    .await;
    let message = refusal(
        state,
        "Shipment",
        QUERY_UPDATE,
        json!({ "filter": { "id": 1 }, "data": { "parcel": { "zipCode": 5 } } }),
    )
    .await;
    assert!(message.contains("'parcel.city'"), "{message}");
    call(
        state,
        "Shipment",
        QUERY_UPDATE_MANY,
        json!({ "filter": { "id": 1 }, "data": { "past": { "set": [{ "city": "Milan", "kind": "BOX" }] } } }),
    )
    .await;

    let created = &created["data"][0]["Shipment__parcel"];
    if stored_as_json {
        assert_eq!(
            created,
            &json!({ "city": "Rome", "zipCode": 100, "kind": "BAG" })
        );
        assert_eq!(
            column(state, "Shipment", "past").await,
            [json!([{ "city": "Milan", "kind": "BOX" }])]
        );
    } else {
        assert_eq!(
            created,
            &json!({ "city": "Rome", "zipCode": 100, "kind": "BAG", "sentAt": null })
        );
        assert_eq!(
            column(state, "Shipment", "past").await,
            [json!([{ "city": "Milan", "zipCode": null, "kind": "BOX", "sentAt": null }])]
        );
    }
    assert_eq!(
        column(state, "Shipment", "parcel").await,
        std::slice::from_ref(created)
    );
}

#[tokio::test]
async fn sqlite_composite_values_are_checked_against_their_type() {
    let (state, _dir) = sqlite_state("composite-checked", &shipment_schema("sqlite")).await;
    composite_writes(&state, true).await;
}

async fn composite_writes_on_server(
    provider: DatabaseProvider,
    schema_provider: &str,
    url: String,
) {
    let cleanup: Vec<String> = if schema_provider == "mysql" {
        vec!["DROP TABLE IF EXISTS `Shipment`".to_string()]
    } else {
        [
            "DROP TABLE IF EXISTS \"Shipment\"",
            "DROP TYPE IF EXISTS \"shipmentparcel\"",
            "DROP TYPE IF EXISTS \"shipmentkind\"",
        ]
        .map(String::from)
        .to_vec()
    };
    let ir = parse_ir(&shipment_schema(schema_provider));
    let one_connection = EnginePoolOptions::new().max_connections(1);
    let state = EngineState::new_with_engine_pool_options(ir.clone(), url, None, one_connection)
        .await
        .unwrap();
    state.execute_ddl_sql(cleanup.clone()).await.unwrap();
    let ddl = DdlGenerator::new(provider)
        .generate_create_tables(&ir)
        .unwrap();
    state.execute_ddl_sql(ddl).await.unwrap();
    composite_writes(&state, schema_provider == "mysql").await;
    state.execute_ddl_sql(cleanup).await.unwrap();
}

#[tokio::test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
async fn postgres_arrays_inside_native_composites_round_trip() {
    let url = std::env::var("NAUTILUS_TEST_POSTGRES_URL").unwrap();
    let ir = parse_ir(
        r#"
datasource db { provider = "postgresql" url = env("DATABASE_URL") }
enum PackageState { READY @map("ready!") SENT }
type PackageDetails {
  labels String[]
  weights Int[]
  states PackageState[]
  documents Json[]
  payloads Bytes[]
}
model Package { id Int @id details PackageDetails history PackageDetails[] }
"#,
    );
    let state = EngineState::new_with_engine_pool_options(
        ir.clone(),
        url,
        None,
        EnginePoolOptions::new().max_connections(1),
    )
    .await
    .unwrap();
    let cleanup = [
        r#"DROP TABLE IF EXISTS "Package""#,
        r#"DROP TYPE IF EXISTS "packagedetails""#,
        r#"DROP TYPE IF EXISTS "packagestate""#,
    ]
    .map(str::to_owned)
    .to_vec();
    state.execute_ddl_sql(cleanup.clone()).await.unwrap();
    state
        .execute_ddl_sql(
            DdlGenerator::new(DatabaseProvider::Postgres)
                .generate_create_tables(&ir)
                .unwrap(),
        )
        .await
        .unwrap();

    let details = json!({
        "labels": ["", "NULL", null, "comma,brace{}", "quote\"", "slash\\", "hé"],
        "weights": [0, -42, null],
        "states": ["READY", "SENT"],
        "documents": [{"value": 4}, [1, 2], "{}"],
        "payloads": ["AP8=", ""],
    });
    let created = call(
        &state,
        "Package",
        QUERY_CREATE,
        json!({"data": {
            "id": 1, "details": details, "history": [details],
        }}),
    )
    .await;
    assert_eq!(created["data"][0]["Package__details"], details);
    assert_eq!(
        column(&state, "Package", "history").await,
        [json!([details])]
    );

    let empty = json!({"labels": [], "weights": [], "states": [], "documents": [], "payloads": []});
    call(
        &state,
        "Package",
        QUERY_UPDATE,
        json!({"filter": {"id": 1}, "data": {"details": empty}}),
    )
    .await;
    assert_eq!(column(&state, "Package", "details").await, [empty]);
    state.execute_ddl_sql(cleanup).await.unwrap();
}

#[tokio::test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
async fn postgres_composite_values_are_checked_against_their_type() {
    let url = std::env::var("NAUTILUS_TEST_POSTGRES_URL")
        .expect("set NAUTILUS_TEST_POSTGRES_URL for the PostgreSQL tests");
    composite_writes_on_server(DatabaseProvider::Postgres, "postgresql", url).await;
}

#[tokio::test]
#[ignore = "requires MySQL; set NAUTILUS_TEST_MYSQL_URL"]
async fn mysql_composite_values_are_checked_against_their_type() {
    let url = std::env::var("NAUTILUS_TEST_MYSQL_URL")
        .expect("set NAUTILUS_TEST_MYSQL_URL for the MySQL tests");
    composite_writes_on_server(DatabaseProvider::Mysql, "mysql", url).await;
}

#[tokio::test]
async fn sqlite_refuses_decimals_it_would_store_past_what_it_reads_back() {
    let (state, _dir) = sqlite_state("decimal-range", LEDGER_SCHEMA).await;

    for amount in [
        "79228162514264337593543950335",
        "-79228162514264337593543950335",
        "79228162514264333195497439232",
    ] {
        let response = call_rpc_response(
            &state,
            QUERY_CREATE,
            with_model("Ledger", json!({ "data": { "id": 1, "amount": amount } })),
        )
        .await;
        let error = response.error.expect("an out-of-range decimal is refused");
        assert_eq!(error.code, ERR_INVALID_REQUEST_PARAMS, "{}", error.message);
        assert!(
            error.message.contains("has more digits than SQLite keeps"),
            "{}",
            error.message
        );
    }

    let largest = "79228162514264300000000000000";
    call(
        &state,
        "Ledger",
        QUERY_CREATE,
        json!({ "data": { "id": 2, "amount": largest } }),
    )
    .await;
    for (method, filter) in [
        (QUERY_UPDATE, json!({ "id": 2 })),
        (QUERY_UPDATE_MANY, json!({})),
    ] {
        let message = refusal(
            &state,
            "Ledger",
            method,
            json!({ "filter": filter, "data": { "amount": { "multiply": 2 } } }),
        )
        .await;
        assert!(message.contains("integer overflow"), "{method}: {message}");
    }
    assert_eq!(column(&state, "Ledger", "amount").await, [json!(largest)]);
}
