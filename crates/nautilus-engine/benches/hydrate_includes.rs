//! Benchmark for the in-memory half of a batched include.
//!
//! Given the parent rows and every child row the batched query loaded, groups
//! the children by parent and writes the result in each row format, or turns
//! the children into the JSON an embedded caller reads. The child query itself
//! is out of scope (network/DB bound). Rows share their column names, as
//! decoded rows do, and are built and dropped outside the measurement.

use std::hint::black_box;
use std::sync::Arc;

use criterion::{BatchSize, BenchmarkId, Criterion, criterion_group, criterion_main};
use nautilus_connector::Row;
use nautilus_core::Value;
use nautilus_engine::bench::{ChildField, GroupKey, HydratedRows, IncludeChildren, group_key};
use nautilus_engine::conversion::data_result;
use nautilus_protocol::RowFormat;

/// The column names of `table`, shared by every row as a decoder shares them.
fn names(table: &str, columns: &[&str]) -> Vec<Arc<str>> {
    columns
        .iter()
        .map(|column| Arc::from(format!("{table}__{column}")))
        .collect()
}

fn row(names: &[Arc<str>], values: Vec<Value>) -> Row {
    let mut row = Row::with_capacity(names.len());
    for (name, value) in names.iter().zip(values) {
        row.push_column(Arc::clone(name), value);
    }
    row
}

fn authors(count: usize) -> Vec<Row> {
    let names = names("authors", &["id", "name", "email"]);
    (0..count)
        .map(|id| {
            row(
                &names,
                vec![
                    Value::I64(id as i64),
                    Value::String(format!("Author {id}")),
                    Value::String(format!("author-{id}@example.com")),
                ],
            )
        })
        .collect()
}

fn posts(count: usize, author_of: impl Fn(usize) -> usize) -> Vec<Row> {
    let names = names(
        "posts",
        &["id", "title", "views", "published", "score", "author_id"],
    );
    (0..count)
        .map(|id| {
            row(
                &names,
                vec![
                    Value::I64(id as i64),
                    Value::String(format!("Post {id}")),
                    Value::I32((id % 1000) as i32),
                    Value::Bool(id.is_multiple_of(2)),
                    Value::F64(id as f64 * 0.25),
                    Value::I64(author_of(id) as i64),
                ],
            )
        })
        .collect()
}

fn author_fields() -> Vec<ChildField> {
    vec![
        ChildField::new("authors__id", "id"),
        ChildField::new("authors__name", "name"),
        ChildField::new("authors__email", "email"),
    ]
}

fn post_fields() -> Vec<ChildField> {
    vec![
        ChildField::new("posts__id", "id"),
        ChildField::new("posts__title", "title"),
        ChildField::new("posts__views", "views"),
        ChildField::new("posts__published", "published"),
        ChildField::new("posts__score", "score"),
        ChildField::new("posts__author_id", "authorId"),
    ]
}

/// One include of a workload: parents, the children of all of them, and how
/// a child names its parent.
struct Shape {
    name: &'static str,
    build: fn() -> (Vec<Row>, Vec<Row>),
    parent_key: &'static str,
    child_key: &'static str,
    column: &'static str,
    many: bool,
    fields: fn() -> Vec<ChildField>,
}

/// 1,000 authors with 10 posts each.
fn authors_with_posts() -> (Vec<Row>, Vec<Row>) {
    (authors(1_000), posts(10_000, |id| id / 10))
}

/// 2,000 posts, each with its author, 200 authors shared between them.
fn posts_with_author() -> (Vec<Row>, Vec<Row>) {
    (posts(2_000, |id| id % 200), authors(200))
}

const SHAPES: [Shape; 2] = [
    Shape {
        name: "1000x10",
        build: authors_with_posts,
        parent_key: "authors__id",
        child_key: "posts__author_id",
        column: "posts_json",
        many: true,
        fields: post_fields,
    },
    Shape {
        name: "to_one_2000_of_200",
        build: posts_with_author,
        parent_key: "posts__author_id",
        child_key: "authors__id",
        column: "author_json",
        many: false,
        fields: author_fields,
    },
];

fn hydrate(shape: &Shape, parents: Vec<Row>, children: Vec<Row>) -> HydratedRows {
    let keys: Vec<Option<GroupKey>> = parents
        .iter()
        .map(|row| row.get(shape.parent_key).map(group_key))
        .collect();
    let include = IncludeChildren::grouped(
        shape.column,
        shape.many,
        (shape.fields)(),
        HydratedRows::flat(children),
        shape.child_key,
        &keys,
    );
    HydratedRows::new(parents, vec![include])
}

fn bench_hydrate_includes(c: &mut Criterion) {
    let mut group = c.benchmark_group("hydrate_includes");
    for shape in &SHAPES {
        for (format_name, format) in [("keyed", RowFormat::Keyed), ("compact", RowFormat::Compact)]
        {
            group.bench_function(BenchmarkId::new(format_name, shape.name), |b| {
                b.iter_batched(
                    shape.build,
                    |(parents, children)| {
                        let rows = hydrate(shape, parents, children);
                        let json = data_result(&rows, format).expect("serialize");
                        black_box((rows, json))
                    },
                    BatchSize::LargeInput,
                );
            });
        }
        group.bench_function(BenchmarkId::new("embedded", shape.name), |b| {
            b.iter_batched(
                shape.build,
                |(parents, children)| black_box(hydrate(shape, parents, children).into_rows()),
                BatchSize::LargeInput,
            );
        });
    }
    group.finish();
}

criterion_group!(benches, bench_hydrate_includes);
criterion_main!(benches);
