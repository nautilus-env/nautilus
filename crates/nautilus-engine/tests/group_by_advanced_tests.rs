mod common;

use common::{call_rpc_json, call_rpc_response, sqlite_state};
use nautilus_engine::EngineState;
use nautilus_protocol::{
    PROTOCOL_VERSION, ProtocolError, QUERY_AGGREGATE, QUERY_CREATE, QUERY_FIND_MANY,
    QUERY_GROUP_BY, QUERY_UPDATE,
};
use serde_json::json;

fn schema_source() -> &'static str {
    r#"
datasource db {
  provider = "sqlite"
  url      = "sqlite::memory:"
}

model Metric {
  id     Int    @id @default(autoincrement()) @map("metric_id")
  bucket String @map("bucket_name")
  label  String @map("metric_label")
  points Int    @map("points_value")

  @@map("metrics")
}
"#
}

async fn seed_metrics(state: &EngineState) {
    for (bucket, label, points) in [
        ("gold", "gold-b", 20),
        ("gold", "gold-a", 50),
        ("silver", "silver-b", 10),
        ("silver", "silver-a", 30),
        ("bronze", "bronze-a", 5),
    ] {
        let _ = call_rpc_json(
            state,
            QUERY_CREATE,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "model": "Metric",
                "data": {
                    "bucket": bucket,
                    "label": label,
                    "points": points
                }
            }),
        )
        .await;
    }
}

#[tokio::test]
async fn field_names_take_precedence_over_another_fields_column_alias() {
    let schema = schema_source().replace("points_value", "bucket");
    let (state, _temp_dir) = sqlite_state("overlapping-field-names", &schema).await;
    seed_metrics(&state).await;

    let rows = call_rpc_json(
        &state,
        QUERY_FIND_MANY,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "Metric",
            "args": {"orderBy": [{"bucket": "desc"}, {"id": "asc"}], "take": 1}
        }),
    )
    .await;
    assert_eq!(rows["data"][0]["metrics__metric_id"], 3);

    let updated = call_rpc_json(
        &state,
        QUERY_UPDATE,
        json!({
            "protocolVersion": PROTOCOL_VERSION, "model": "Metric",
            "filter": {"points": 20}, "data": {"bucket": "silver"},
        }),
    )
    .await;
    assert_eq!(updated["data"][0]["metrics__metric_id"], 1);
    assert_eq!(updated["data"][0]["metrics__bucket"], 20);

    let groups = call_rpc_json(
        &state,
        QUERY_GROUP_BY,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "Metric",
            "args": {
                "by": ["bucket"], "orderBy": [{"bucket": "desc"}], "count": true,
                "where": {"bucket": {"in": ["gold", "silver"]}}
            }
        }),
    )
    .await;
    assert_eq!(
        groups["data"],
        json!([
            {"bucket": "silver", "_count": {"_all": 3}},
            {"bucket": "gold", "_count": {"_all": 1}}
        ])
    );
}

#[tokio::test]
async fn group_by_orders_by_aggregate_and_returns_multi_aggregate_payloads() {
    let (state, temp_dir) = sqlite_state("group-by-advanced-tests", schema_source()).await;
    seed_metrics(&state).await;

    let grouped = call_rpc_json(
        &state,
        QUERY_GROUP_BY,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "Metric",
            "args": {
                "by": ["bucket"],
                "count": {
                    "_all": true,
                    "label": true
                },
                "sum": {
                    "points": true
                },
                "min": {
                    "label": true
                },
                "max": {
                    "points": true
                },
                "orderBy": [
                    { "_sum": { "points": "desc" } },
                    { "bucket": "asc" }
                ]
            }
        }),
    )
    .await;

    let rows = grouped["data"]
        .as_array()
        .expect("groupBy should return a data array");
    assert_eq!(rows.len(), 3);

    assert_eq!(rows[0]["bucket"], json!("gold"));
    assert_eq!(rows[0]["_count"]["_all"], json!(2));
    assert_eq!(rows[0]["_count"]["label"], json!(2));
    assert_eq!(rows[0]["_sum"]["points"], json!(70));
    assert_eq!(rows[0]["_min"]["label"], json!("gold-a"));
    assert_eq!(rows[0]["_max"]["points"], json!(50));

    assert_eq!(rows[1]["bucket"], json!("silver"));
    assert_eq!(rows[1]["_count"]["_all"], json!(2));
    assert_eq!(rows[1]["_sum"]["points"], json!(40));
    assert_eq!(rows[1]["_min"]["label"], json!("silver-a"));
    assert_eq!(rows[1]["_max"]["points"], json!(30));

    assert_eq!(rows[2]["bucket"], json!("bronze"));
    assert_eq!(rows[2]["_count"]["_all"], json!(1));
    assert_eq!(rows[2]["_sum"]["points"], json!(5));

    drop(state);
    drop(temp_dir);
}

#[tokio::test]
async fn group_by_having_filters_on_aggregate_values() {
    let (state, temp_dir) = sqlite_state("group-by-advanced-tests", schema_source()).await;
    seed_metrics(&state).await;

    let grouped = call_rpc_json(
        &state,
        QUERY_GROUP_BY,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "Metric",
            "args": {
                "by": ["bucket"],
                "count": {
                    "_all": true
                },
                "sum": {
                    "points": true
                },
                "having": {
                    "_count": {
                        "_all": { "gt": 1 }
                    },
                    "_sum": {
                        "points": { "gte": 40 }
                    }
                },
                "orderBy": [
                    { "bucket": "asc" }
                ]
            }
        }),
    )
    .await;

    let rows = grouped["data"]
        .as_array()
        .expect("groupBy should return a data array");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["bucket"], json!("gold"));
    assert_eq!(rows[0]["_count"]["_all"], json!(2));
    assert_eq!(rows[0]["_sum"]["points"], json!(70));
    assert_eq!(rows[1]["bucket"], json!("silver"));
    assert_eq!(rows[1]["_count"]["_all"], json!(2));
    assert_eq!(rows[1]["_sum"]["points"], json!(40));

    drop(state);
    drop(temp_dir);
}

#[tokio::test]
async fn group_by_rejects_the_prisma_aggregate_spelling() {
    let (state, temp_dir) = sqlite_state("group-by-prisma-spelling", schema_source()).await;
    seed_metrics(&state).await;

    let response = call_rpc_response(
        &state,
        QUERY_GROUP_BY,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "Metric",
            "args": {
                "by": ["bucket"],
                "_count": true
            }
        }),
    )
    .await;

    let error = response.error.expect("_count should be rejected");
    assert!(error.message.contains("unknown argument '_count'"));
    assert!(error.message.contains("did you mean 'count'?"));

    drop(state);
    drop(temp_dir);
}

#[tokio::test]
async fn aggregate_and_group_by_validate_each_projection() {
    let (state, _temp_dir) = sqlite_state("aggregate-projections", schema_source()).await;
    seed_metrics(&state).await;

    for (method, grouped) in [(QUERY_AGGREGATE, false), (QUERY_GROUP_BY, true)] {
        let params = |mut args: serde_json::Value| {
            if grouped {
                args["by"] = json!(["bucket"]);
                args["orderBy"] = json!([{"bucket": "asc"}]);
            }
            json!({"protocolVersion": PROTOCOL_VERSION, "model": "Metric", "args": args})
        };
        let rows = call_rpc_json(
            &state,
            method,
            params(json!({"count": {"_all": true, "label": false}, "max": false})),
        )
        .await;
        assert_eq!(
            rows["data"][0]["_count"],
            json!({"_all": if grouped { 1 } else { 5 }})
        );

        for (invalid, arg) in [
            ("count", json!({"count": "yes", "sum": {"points": true}})),
            ("sum.points", json!({"sum": {"points": 1}, "count": true})),
            ("max", json!({"max": ["points"], "count": true})),
            (
                "count.label",
                json!({"count": {"_all": true, "label": null}}),
            ),
        ] {
            let response = call_rpc_response(&state, method, params(arg)).await;
            let error = response.error.unwrap();
            assert_eq!(
                error.code,
                ProtocolError::InvalidParams(String::new()).code()
            );
            assert!(error.message.contains(invalid), "{}", error.message);
        }
    }
}

#[tokio::test]
async fn group_by_orders_by_grouped_fields_or_aggregates() {
    let (state, _temp_dir) = sqlite_state("group-by-ordering", schema_source()).await;
    seed_metrics(&state).await;
    let params = |order| {
        json!({"protocolVersion": PROTOCOL_VERSION, "model": "Metric", "args": {
            "by": ["bucket"], "orderBy": [order], "take": 1
        }})
    };

    let result = call_rpc_json(
        &state,
        QUERY_GROUP_BY,
        params(json!({"bucket_name": "asc"})),
    )
    .await;
    assert_eq!(result["data"], json!([{"bucket": "bronze"}]));
    let result = call_rpc_json(
        &state,
        QUERY_GROUP_BY,
        params(json!({"_sum": {"points": "desc"}})),
    )
    .await;
    assert_eq!(result["data"], json!([{"bucket": "gold"}]));

    let response =
        call_rpc_response(&state, QUERY_GROUP_BY, params(json!({"points": "asc"}))).await;
    let error = response.error.unwrap();
    assert_eq!(
        error.code,
        ProtocolError::InvalidParams(String::new()).code()
    );
    assert!(error.message.contains("points"), "{}", error.message);
}

#[tokio::test]
async fn group_by_validates_pagination_types_and_ranges() {
    let (state, _temp_dir) = sqlite_state("group-by-pagination", schema_source()).await;
    seed_metrics(&state).await;
    let params = |limits: serde_json::Value| {
        let mut args = json!({"by": ["bucket"], "orderBy": [{"bucket": "asc"}]});
        args.as_object_mut()
            .unwrap()
            .extend(limits.as_object().unwrap().clone());
        json!({"protocolVersion": PROTOCOL_VERSION, "model": "Metric", "args": args})
    };

    let rows = call_rpc_json(
        &state,
        QUERY_GROUP_BY,
        params(json!({"take": 1, "skip": 1})),
    )
    .await;
    assert_eq!(rows["data"], json!([{"bucket": "gold"}]));

    for (field, invalid) in [
        ("take", json!("1")),
        ("take", json!(-1)),
        ("take", json!(i64::from(i32::MAX) + 1)),
        ("skip", json!(-1)),
        ("skip", json!(u64::from(u32::MAX) + 1)),
    ] {
        let response =
            call_rpc_response(&state, QUERY_GROUP_BY, params(json!({field: invalid}))).await;
        let error = response.error.unwrap();
        assert_eq!(
            error.code,
            ProtocolError::InvalidParams(String::new()).code()
        );
        assert!(error.message.contains(field), "{}", error.message);
    }
}

#[tokio::test]
async fn group_by_rejects_an_unknown_argument() {
    let (state, temp_dir) = sqlite_state("group-by-unknown-arg", schema_source()).await;
    seed_metrics(&state).await;

    let response = call_rpc_response(
        &state,
        QUERY_GROUP_BY,
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "model": "Metric",
            "args": {
                "by": ["bucket"],
                "count": true,
                "nope": 1
            }
        }),
    )
    .await;

    let error = response
        .error
        .expect("an unknown argument should be rejected");
    assert!(error.message.contains("unknown argument 'nope'"));

    drop(state);
    drop(temp_dir);
}
