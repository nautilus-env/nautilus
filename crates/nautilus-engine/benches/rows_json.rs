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
use nautilus_engine::bench::{ChildField, GroupKey, HydratedRows, IncludeChildren, group_key};
use nautilus_engine::conversion::data_result;
use nautilus_protocol::{MIN_PROTOCOL_VERSION, PROTOCOL_VERSION, RowFormat};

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
                        data_result(black_box(data), RowFormat::for_version(version))
                            .expect("serialize"),
                    )
                });
            });
        }
    }
    group.finish();
}

/// `parents` author rows with their `children` posts each, as include
/// hydration keeps them.
fn build_rows_with_includes(parents: usize, children: usize) -> HydratedRows {
    let authors: Vec<Row> = (0..parents)
        .map(|p| {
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
            ])
        })
        .collect();
    let posts: Vec<Row> = (0..parents * children)
        .map(|n| {
            let (p, c) = (n / children, n % children);
            Row::new(vec![
                ("posts__id".to_string(), Value::I64(n as i64)),
                (
                    "posts__title".to_string(),
                    Value::String(format!("Post {c} of author {p}")),
                ),
                ("posts__views".to_string(), Value::I64(c as i64 * 3)),
                (
                    "posts__published".to_string(),
                    Value::Bool(c.is_multiple_of(2)),
                ),
                ("posts__score".to_string(), Value::F64(c as f64 * 0.25)),
                ("posts__author_id".to_string(), Value::I64(p as i64)),
            ])
        })
        .collect();
    let fields = ["id", "title", "views", "published", "score", "author_id"]
        .into_iter()
        .zip(["id", "title", "views", "published", "score", "authorId"])
        .map(|(column, name)| ChildField::new(format!("posts__{column}"), name))
        .collect();
    let keys: Vec<Option<GroupKey>> = (0..parents)
        .map(|p| Some(group_key(&Value::I64(p as i64))))
        .collect();
    let include = IncludeChildren::grouped(
        "posts_json",
        true,
        fields,
        HydratedRows::flat(posts),
        "posts__author_id",
        &keys,
    );
    HydratedRows::new(authors, vec![include])
}

fn bench_data_result_with_includes(c: &mut Criterion) {
    let mut group = c.benchmark_group("data_result_with_includes");
    let data = build_rows_with_includes(1_000, 10);
    for (format, version) in [
        ("keyed", MIN_PROTOCOL_VERSION),
        ("compact", PROTOCOL_VERSION),
    ] {
        group.bench_with_input(BenchmarkId::new(format, "1000x10"), &data, |b, data| {
            b.iter(|| {
                black_box(
                    data_result(black_box(data), RowFormat::for_version(version))
                        .expect("serialize"),
                )
            });
        });
    }
    group.finish();
}

criterion_group!(benches, bench_data_result, bench_data_result_with_includes);
criterion_main!(benches);
