//! Benchmark for the engine row -> JSON wire serialization.
//!
//! `data_result` is the hottest serialization path: every `findMany` /
//! `findUnique` response flows through it, and what it returns is the text
//! the transport writes. It runs once per row format: the keyed objects of
//! protocol version 1 and the compact row set of version 2.

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use nautilus_connector::Row;
use nautilus_core::Value;
use nautilus_engine::conversion::{RowLayout, data_result};
use nautilus_protocol::{IncludeColumn, MIN_PROTOCOL_VERSION, PROTOCOL_VERSION, RowColumn};

/// Build `rows` rows with a 10-column shape representative of a typical model
/// (ints, uuid, strings, bool, float, decimal, datetime, array, json).
fn build_rows(rows: usize) -> Vec<Row> {
    let datetime = time::macros::datetime!(2026-02-18 10:30:45);

    (0..rows)
        .map(|r| {
            Row::new(vec![
                ("users__id".to_string(), Value::I64(r as i64)),
                (
                    "users__public_id".to_string(),
                    Value::Uuid(uuid::Uuid::from_u128(r as u128)),
                ),
                (
                    "users__email".to_string(),
                    Value::String(format!("user-{r}@example.com")),
                ),
                (
                    "users__bio".to_string(),
                    Value::String(
                        "Lorem ipsum dolor sit amet, consectetur adipiscing elit.".to_string(),
                    ),
                ),
                ("users__active".to_string(), Value::Bool(r % 2 == 0)),
                ("users__score".to_string(), Value::F64(r as f64 * 0.5)),
                (
                    "users__balance".to_string(),
                    Value::Decimal(rust_decimal::Decimal::new(r as i64 * 100 + 45, 2)),
                ),
                ("users__created_at".to_string(), Value::DateTime(datetime)),
                (
                    "users__tags".to_string(),
                    Value::Array(vec![
                        Value::String("alpha".to_string()),
                        Value::String("beta".to_string()),
                    ]),
                ),
                (
                    "users__meta".to_string(),
                    Value::Json(serde_json::json!({ "plan": "pro", "n": r })),
                ),
            ])
        })
        .collect()
}

fn bench_data_result(c: &mut Criterion) {
    let mut group = c.benchmark_group("data_result");
    for &rows in &[1_000usize, 10_000] {
        let data = build_rows(rows);
        for (format, version) in [
            ("keyed", MIN_PROTOCOL_VERSION),
            ("compact", PROTOCOL_VERSION),
        ] {
            // Criterion reports per-iteration time; one iteration = one full
            // result-set serialization.
            group.bench_with_input(BenchmarkId::new(format, rows), &data, |b, data| {
                b.iter(|| {
                    black_box(
                        data_result(black_box(data), RowLayout::flat(version)).expect("serialize"),
                    )
                });
            });
        }
    }
    group.finish();
}

/// `parents` author rows, each carrying `children` posts under `posts_json` as
/// include hydration attaches them.
fn build_rows_with_includes(parents: usize, children: usize) -> Vec<Row> {
    (0..parents)
        .map(|p| {
            let posts = (0..children)
                .map(|c| {
                    serde_json::json!({
                        "id": p * children + c,
                        "title": format!("Post {c} of author {p}"),
                        "views": c * 3,
                        "published": c % 2 == 0,
                        "score": c as f64 * 0.25,
                        "authorId": p,
                    })
                })
                .collect();
            Row::new(vec![
                ("authors__id".to_string(), Value::I64(p as i64)),
                (
                    "authors__name".to_string(),
                    Value::String(format!("Author {p}")),
                ),
                (
                    "authors__email".to_string(),
                    Value::String(format!("author-{p}@example.com")),
                ),
                (
                    "posts_json".to_string(),
                    Value::Json(serde_json::Value::Array(posts)),
                ),
            ])
        })
        .collect()
}

fn bench_data_result_with_includes(c: &mut Criterion) {
    let includes = vec![IncludeColumn {
        name: "posts_json".to_string(),
        many: true,
        columns: ["id", "title", "views", "published", "score", "authorId"]
            .into_iter()
            .map(|name| RowColumn::Value(name.to_string()))
            .collect(),
    }];
    let mut group = c.benchmark_group("data_result_with_includes");
    let data = build_rows_with_includes(1_000, 10);
    for (format, version) in [
        ("keyed", MIN_PROTOCOL_VERSION),
        ("compact", PROTOCOL_VERSION),
    ] {
        group.bench_with_input(BenchmarkId::new(format, "1000x10"), &data, |b, data| {
            b.iter(|| {
                black_box(
                    data_result(
                        black_box(data),
                        RowLayout::with_includes(version, &includes),
                    )
                    .expect("serialize"),
                )
            });
        });
    }
    group.finish();
}

criterion_group!(benches, bench_data_result, bench_data_result_with_includes);
criterion_main!(benches);
