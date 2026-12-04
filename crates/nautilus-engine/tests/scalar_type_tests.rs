//! The date, time, interval, network and narrow numeric scalars, written,
//! read, filtered, ordered and aggregated through the engine.

mod common;

use common::{call_rpc_json, call_rpc_response, parse_ir, sqlite_state};

use nautilus_engine::EngineState;
use nautilus_migrate::{DatabaseProvider, DdlGenerator};
use nautilus_protocol::{
    PROTOCOL_VERSION, QUERY_AGGREGATE, QUERY_CREATE, QUERY_FIND_MANY, QUERY_UPDATE,
};
use serde_json::{Value as JsonValue, json};

fn schema(provider: &str) -> String {
    let json_lists = if provider == "postgresql" {
        ""
    } else {
        r#"
model Roster {
  id       Int          @id @default(autoincrement())
  holidays Date[]       @store(json)
  stops    DateTimeTz[] @store(json)
}
"#
    };
    let postgres_only = if provider == "postgresql" {
        r#"
model Host {
  id      Int        @id @default(autoincrement())
  address Inet
  network Cidr?
  uptime  Interval
  windows Interval[]
  ratios  Float4[]
  days    Date[]
  seen    DateTimeTz[]
}
"#
    } else {
        ""
    };
    format!(
        r#"
datasource db {{
  provider = "{provider}"
  url      = env("DATABASE_URL")
}}

model Shift {{
  id        Int        @id @default(autoincrement())
  day       Date
  starts    Time
  startsAt  DateTimeTz
  touchedAt DateTimeTz @updatedAt
  seats     SmallInt
  ratio     Float4
  seenAt    DateTime?
}}
{postgres_only}{json_lists}"#
    )
}

async fn call(state: &EngineState, method: &str, model: &str, params: JsonValue) -> JsonValue {
    let mut body = json!({ "protocolVersion": PROTOCOL_VERSION, "model": model });
    for (key, value) in params.as_object().unwrap() {
        body[key] = value.clone();
    }
    call_rpc_json(state, method, body).await
}

async fn error_message(
    state: &EngineState,
    method: &str,
    model: &str,
    params: JsonValue,
) -> String {
    let mut body = json!({ "protocolVersion": PROTOCOL_VERSION, "model": model });
    for (key, value) in params.as_object().unwrap() {
        body[key] = value.clone();
    }
    call_rpc_response(state, method, body)
        .await
        .error
        .unwrap_or_else(|| panic!("{method} on {model} should fail"))
        .message
}

fn rows(result: &JsonValue) -> &Vec<JsonValue> {
    result["data"].as_array().expect("data should be an array")
}

fn column(result: &JsonValue, key: &str) -> Vec<JsonValue> {
    rows(result).iter().map(|row| row[key].clone()).collect()
}

async fn shifts(state: &EngineState) {
    for (day, starts, starts_at, seats, ratio) in [
        (
            "2026-03-01",
            "09:30:00",
            "2026-03-01T09:30:00+01:00",
            3,
            0.1,
        ),
        ("2026-01-15", "18:00:00.25", "2026-01-15T18:00:00Z", 40, 2.5),
        ("2026-02-10", "07:05", "2026-02-10 07:05:00", 12, 0.3),
    ] {
        let created = call(
            state,
            QUERY_CREATE,
            "Shift",
            json!({ "data": {
                "day": day, "starts": starts, "startsAt": starts_at, "seats": seats, "ratio": ratio
            } }),
        )
        .await;
        let row = &rows(&created)[0];
        assert_eq!(row["Shift__day"], json!(day));
        assert_eq!(row["Shift__seats"], json!(seats));
        assert_eq!(
            row["Shift__ratio"],
            json!(ratio),
            "a Float4 comes back in the digits it was written with"
        );
        assert!(row["Shift__touchedAt"].as_str().unwrap().ends_with('Z'));
    }

    let all = call(
        state,
        QUERY_FIND_MANY,
        "Shift",
        json!({ "args": { "orderBy": [{ "day": "asc" }] } }),
    )
    .await;
    assert_eq!(
        column(&all, "Shift__day"),
        [
            json!("2026-01-15"),
            json!("2026-02-10"),
            json!("2026-03-01")
        ]
    );
    assert_eq!(
        column(&all, "Shift__starts"),
        [json!("18:00:00.250"), json!("07:05:00"), json!("09:30:00")]
    );
    assert_eq!(
        column(&all, "Shift__startsAt"),
        [
            json!("2026-01-15T18:00:00Z"),
            json!("2026-02-10T07:05:00Z"),
            json!("2026-03-01T08:30:00Z")
        ],
        "an instant is read back in UTC whatever offset it was written with"
    );

    let by_ratio = call(
        state,
        QUERY_FIND_MANY,
        "Shift",
        json!({ "args": { "where": { "ratio": 0.1 } } }),
    )
    .await;
    assert_eq!(
        column(&by_ratio, "Shift__seats"),
        [json!(3)],
        "a 32-bit column compares equal to the value written to it"
    );

    let filtered = call(
        state,
        QUERY_FIND_MANY,
        "Shift",
        json!({ "args": {
            "where": {
                "day": { "gte": "2026-02-01" },
                "starts": { "lt": "09:00" },
                "startsAt": { "lt": "2026-02-10T08:00:00+00:00" }
            }
        } }),
    )
    .await;
    assert_eq!(column(&filtered, "Shift__seats"), [json!(12)]);

    let latest = call(
        state,
        QUERY_FIND_MANY,
        "Shift",
        json!({ "args": { "orderBy": [{ "startsAt": "desc" }], "take": 1 } }),
    )
    .await;
    assert_eq!(column(&latest, "Shift__day"), [json!("2026-03-01")]);

    let before = rows(&latest)[0]["Shift__touchedAt"].clone();
    let updated = call(
        state,
        QUERY_UPDATE,
        "Shift",
        json!({
            "filter": { "day": "2026-03-01" },
            "data": { "seats": { "increment": 5 }, "ratio": 1.5 }
        }),
    )
    .await;
    let row = &rows(&updated)[0];
    assert_eq!(row["Shift__seats"], json!(8));
    assert_eq!(row["Shift__ratio"], json!(1.5));
    let after = &row["Shift__touchedAt"];
    assert!(
        after != &before && nautilus_core::parse_datetime_tz(after.as_str().unwrap()).is_some(),
        "@updatedAt moves on an update: {before} then {after}"
    );
    let fraction = after
        .as_str()
        .unwrap()
        .split_once('.')
        .map_or(0, |(_, rest)| rest.trim_end_matches('Z').len());
    assert!(
        fraction <= 6,
        "@updatedAt is written to the microsecond: {after}"
    );

    let aggregated = call(
        state,
        QUERY_AGGREGATE,
        "Shift",
        json!({ "args": {
            "sum": { "seats": true },
            "avg": { "ratio": true },
            "min": { "day": true, "starts": true },
            "max": { "startsAt": true, "ratio": true }
        } }),
    )
    .await;
    let totals = &rows(&aggregated)[0];
    assert_eq!(totals["_sum"]["seats"], json!(60));
    assert!((totals["_avg"]["ratio"].as_f64().unwrap() - 1.4333).abs() < 1e-3);
    assert_eq!(totals["_min"]["day"], json!("2026-01-15"));
    assert_eq!(totals["_min"]["starts"], json!("07:05:00"));
    assert_eq!(totals["_max"]["startsAt"], json!("2026-03-01T08:30:00Z"));
    assert_eq!(totals["_max"]["ratio"], json!(2.5));
}

/// A list stored as JSON is converted element by element: each element is
/// checked, and an instant is stored in UTC.
async fn json_stored_lists(state: &EngineState) {
    let created = call(
        state,
        QUERY_CREATE,
        "Roster",
        json!({ "data": {
            "holidays": ["2026-12-25", "2027-01-01"],
            "stops": ["2026-01-01T01:00:00+01:00"]
        } }),
    )
    .await;
    let row = &rows(&created)[0];
    assert_eq!(row["Roster__holidays"], json!(["2026-12-25", "2027-01-01"]));
    assert_eq!(row["Roster__stops"], json!(["2026-01-01T00:00:00Z"]));

    let message = error_message(
        state,
        QUERY_CREATE,
        "Roster",
        json!({ "data": { "holidays": ["2026-12-25", "Christmas"], "stops": [] } }),
    )
    .await;
    assert!(
        message.contains("'Christmas' is not a valid Date"),
        "got {message:?}"
    );
}

async fn rejected_inputs(state: &EngineState) {
    let stored = rows(&call(state, QUERY_FIND_MANY, "Shift", json!({})).await).len();
    let valid = json!({
        "day": "2026-01-01", "starts": "10:00", "startsAt": "2026-01-01T10:00:00Z",
        "seats": 1, "ratio": 1.0
    });
    for (field, value, expected) in [
        ("seats", json!(40_000), "SmallInt"),
        ("day", json!("2026-02-30"), "YYYY-MM-DD"),
        ("day", json!("2026-01-01T00:00:00Z"), "YYYY-MM-DD"),
        ("starts", json!("25:00"), "HH:MM:SS"),
        ("startsAt", json!("yesterday"), "RFC 3339"),
        ("ratio", json!(1e300), "Float4"),
        ("seenAt", json!("not a date"), "DateTime"),
        ("seenAt", json!("2026-01-02T03:04Z"), "DateTime"),
        ("seenAt", json!(1_767_323_045), "DateTime"),
    ] {
        let mut data = valid.clone();
        data[field] = value.clone();
        let message = error_message(state, QUERY_CREATE, "Shift", json!({ "data": data })).await;
        assert!(
            message.contains(expected),
            "{field} = {value}: expected a message naming {expected:?}, got {message:?}"
        );
    }
    assert_eq!(
        rows(&call(state, QUERY_FIND_MANY, "Shift", json!({})).await).len(),
        stored,
        "a refused write must leave no row behind"
    );
}

/// Digits past the microsecond are dropped before they reach the server, so
/// they are never rounded: not out of range on 9999-12-31, not to a `TIME` of
/// `24:00:00`, and not forward into 2000.
async fn sub_microsecond_fractions(state: &EngineState) {
    for (day, starts, starts_at, seen_at, expected) in [
        (
            "9999-12-31",
            "23:59:59.999999999",
            "9999-12-31T23:59:59.999999999Z",
            "9999-12-31T23:59:59.999999999Z",
            (
                "23:59:59.999999",
                "9999-12-31T23:59:59.999999Z",
                "9999-12-31T23:59:59.999999Z",
            ),
        ),
        (
            "1999-12-31",
            "12:00:00.0000005",
            "2000-01-01T01:59:59.9999995+02:00",
            "1999-12-31T23:59:59.9999995Z",
            (
                "12:00:00",
                "1999-12-31T23:59:59.999999Z",
                "1999-12-31T23:59:59.999999Z",
            ),
        ),
    ] {
        let created = call(
            state,
            QUERY_CREATE,
            "Shift",
            json!({ "data": {
                "day": day, "starts": starts, "startsAt": starts_at, "seenAt": seen_at,
                "seats": 1, "ratio": 1.0
            } }),
        )
        .await;
        let row = &rows(&created)[0];
        assert_eq!(
            (
                &row["Shift__starts"],
                &row["Shift__startsAt"],
                &row["Shift__seenAt"]
            ),
            (&json!(expected.0), &json!(expected.1), &json!(expected.2)),
            "{seen_at} keeps its whole microseconds"
        );
        let found = call(
            state,
            QUERY_FIND_MANY,
            "Shift",
            json!({ "args": { "where": {
                "id": row["Shift__id"], "starts": starts, "startsAt": starts_at, "seenAt": seen_at
            } } }),
        )
        .await;
        assert_eq!(
            rows(&found).len(),
            1,
            "the value written finds its row: {seen_at}"
        );
    }
}

async fn hosts(state: &EngineState) {
    for (address, network, uptime) in [
        ("192.168.1.5/24", Some("10.0.0.0/8"), "P1M2DT3H"),
        ("10.0.0.1", None, "PT90M"),
        ("2001:db8::1/64", Some("2001:db8::/32"), "P-1D"),
    ] {
        call(
            state,
            QUERY_CREATE,
            "Host",
            json!({ "data": {
                "address": address,
                "network": network,
                "uptime": uptime,
                "windows": ["PT1H", "P1D", "P1Y2M"],
                "ratios": [0.1, 0.25],
                "days": ["2026-01-01", "2026-12-31"],
                "seen": ["2026-01-01T01:00:00+01:00"]
            } }),
        )
        .await;
    }

    let all = call(
        state,
        QUERY_FIND_MANY,
        "Host",
        json!({ "args": { "orderBy": [{ "uptime": "asc" }] } }),
    )
    .await;
    assert_eq!(
        column(&all, "Host__address"),
        [
            json!("2001:db8::1/64"),
            json!("10.0.0.1"),
            json!("192.168.1.5/24")
        ]
    );
    assert_eq!(
        column(&all, "Host__uptime"),
        [json!("P-1D"), json!("PT1H30M"), json!("P1M2DT3H")]
    );
    assert_eq!(
        column(&all, "Host__network"),
        [json!("2001:db8::/32"), json!(null), json!("10.0.0.0/8")]
    );
    let first = &rows(&all)[0];
    assert_eq!(first["Host__windows"], json!(["PT1H", "P1D", "P1Y2M"]));
    assert_eq!(first["Host__ratios"], json!([0.1, 0.25]));
    assert_eq!(first["Host__days"], json!(["2026-01-01", "2026-12-31"]));
    assert_eq!(first["Host__seen"], json!(["2026-01-01T00:00:00Z"]));

    let filtered = call(
        state,
        QUERY_FIND_MANY,
        "Host",
        json!({ "args": { "where": {
            "address": { "in": ["10.0.0.1", "192.168.1.5/24"] },
            "uptime": { "gt": "PT2H" }
        } } }),
    )
    .await;
    assert_eq!(
        column(&filtered, "Host__address"),
        [json!("192.168.1.5/24")]
    );

    let message = error_message(
        state,
        QUERY_CREATE,
        "Host",
        json!({ "data": { "address": "10.0.0.1", "uptime": "1 day" } }),
    )
    .await;
    assert!(message.contains("ISO 8601"), "got {message:?}");
}

#[tokio::test]
async fn sqlite_stores_and_compares_the_date_time_and_narrow_numeric_scalars() {
    let (state, _dir) = sqlite_state("scalar-types", &schema("sqlite")).await;
    shifts(&state).await;
}

#[tokio::test]
async fn sqlite_checks_each_element_of_a_json_stored_list() {
    let (state, _dir) = sqlite_state("scalar-types-lists", &schema("sqlite")).await;
    json_stored_lists(&state).await;
}

#[tokio::test]
async fn sqlite_rejects_malformed_values_of_the_new_scalars_by_name() {
    let (state, _dir) = sqlite_state("scalar-types-errors", &schema("sqlite")).await;
    rejected_inputs(&state).await;
}

/// SQLite compares datetimes as text, so the time a column default writes has
/// to be spelled as the engine binds one.
#[tokio::test]
async fn sqlite_default_timestamps_compare_with_the_values_the_engine_binds() {
    let (state, _dir) = sqlite_state(
        "default-now",
        r#"
datasource db {
  provider = "sqlite"
  url      = env("DATABASE_URL")
}

model Stamp {
  id        Int        @id
  createdAt DateTime   @default(now())
  seenAt    DateTimeTz @default(now())
  touchedAt DateTime   @updatedAt
  label     String
}
"#,
    )
    .await;
    let ids = |args: JsonValue| {
        let state = &state;
        async move {
            column(
                &call(state, QUERY_FIND_MANY, "Stamp", json!({ "args": args })).await,
                "Stamp__id",
            )
        }
    };

    let created = call(
        &state,
        QUERY_CREATE,
        "Stamp",
        json!({ "data": { "id": 1, "label": "defaulted" } }),
    )
    .await;
    let row = rows(&created)[0].clone();
    for field in ["createdAt", "seenAt", "touchedAt"] {
        assert_eq!(
            ids(json!({ "where": { field: row[format!("Stamp__{field}")].clone() } })).await,
            [json!(1)],
            "{field} equals the value read back from it"
        );
    }

    let created_at = row["Stamp__createdAt"].as_str().unwrap().to_string();
    let midnight = format!("{}T00:00:00Z", &created_at[..10]);
    for field in ["createdAt", "seenAt", "touchedAt"] {
        assert_eq!(
            ids(json!({ "where": { field: { "gte": midnight } } })).await,
            [json!(1)],
            "{field} is later than the start of its own day"
        );
        assert_eq!(
            ids(json!({ "where": { field: { "lt": midnight } } })).await,
            Vec::<JsonValue>::new(),
            "{field} is not earlier than the start of its own day"
        );
    }

    call(
        &state,
        QUERY_CREATE,
        "Stamp",
        json!({ "data": {
            "id": 2, "label": "explicit", "createdAt": midnight, "seenAt": midnight
        } }),
    )
    .await;
    for field in ["createdAt", "seenAt"] {
        assert_eq!(
            ids(json!({ "orderBy": [{ field: "asc" }, { "id": "desc" }] })).await,
            [json!(2), json!(1)],
            "{field} sorts the defaulted row after the explicit one"
        );
    }
    let latest = call(
        &state,
        QUERY_AGGREGATE,
        "Stamp",
        json!({ "args": { "max": { "createdAt": true } } }),
    )
    .await;
    assert_eq!(rows(&latest)[0]["_max"]["createdAt"], json!(created_at));

    let updated = call(
        &state,
        QUERY_UPDATE,
        "Stamp",
        json!({ "filter": { "id": 1 }, "data": { "label": "touched" } }),
    )
    .await;
    let touched_at = rows(&updated)[0]["Stamp__touchedAt"].clone();
    assert_eq!(
        ids(json!({ "where": { "touchedAt": { "gte": row["Stamp__touchedAt"].clone() } } })).await,
        [json!(1), json!(2)],
        "the inserted and the updated value of @updatedAt compare as times"
    );
    assert_eq!(
        ids(json!({ "where": { "touchedAt": touched_at } })).await,
        [json!(1)]
    );
}

/// Run on fresh tables of a server database, dropped again afterwards.
async fn on_server(provider: DatabaseProvider, schema_provider: &str, url: String) {
    let quote = if schema_provider == "mysql" { '`' } else { '"' };
    let drop_tables = || {
        ["Shift", "Host", "Roster"]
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
    shifts(&state).await;
    rejected_inputs(&state).await;
    sub_microsecond_fractions(&state).await;
    if provider == DatabaseProvider::Postgres {
        hosts(&state).await;
    } else {
        json_stored_lists(&state).await;
    }
    state.execute_ddl_sql(drop_tables()).await.unwrap();
}

#[tokio::test]
#[ignore = "requires PostgreSQL; set NAUTILUS_TEST_POSTGRES_URL"]
async fn postgres_stores_and_compares_every_new_scalar() {
    let url = std::env::var("NAUTILUS_TEST_POSTGRES_URL")
        .expect("set NAUTILUS_TEST_POSTGRES_URL for the PostgreSQL scalar tests");
    on_server(DatabaseProvider::Postgres, "postgresql", url).await;
}

#[tokio::test]
#[ignore = "requires MySQL; set NAUTILUS_TEST_MYSQL_URL"]
async fn mysql_stores_and_compares_the_portable_new_scalars() {
    let url = std::env::var("NAUTILUS_TEST_MYSQL_URL")
        .expect("set NAUTILUS_TEST_MYSQL_URL for the MySQL scalar tests");
    on_server(DatabaseProvider::Mysql, "mysql", url).await;
}
