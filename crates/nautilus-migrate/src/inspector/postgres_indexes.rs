//! Postgres-specific index inspection: turn raw `pg_indexes`-shaped rows
//! into a list of [`LiveIndex`] records carrying a typed [`LiveIndexKind`].

use crate::live::{LiveIndex, LiveIndexKind};
use nautilus_schema::ir::{
    BasicIndexType, IndexColumnOrder, NullsOrder, PgvectorIndex, PgvectorIndexOptions,
    PgvectorMethod, PgvectorOpClass, SortOrder,
};

/// One logical index, accumulated as the `pg_indexes` rows (one per column)
/// are folded by index name.
struct PgIndexAccum {
    name: String,
    unique: bool,
    method: String,
    columns: Vec<String>,
    orders: Vec<IndexColumnOrder>,
    opclass: Option<String>,
    with_options: Vec<(String, String)>,
    predicate: Option<String>,
}

/// Groups raw `pg_indexes` rows (one per index/column) into [`LiveIndex`]
/// entries, parsing the access method into a typed [`LiveIndexKind`].
pub(crate) fn group_pg_indexes(rows: Vec<sqlx::postgres::PgRow>) -> Vec<LiveIndex> {
    use sqlx::Row as _;

    let mut ordered: Vec<PgIndexAccum> = Vec::new();

    for row in rows {
        let index_name: String = row.try_get("index_name").unwrap_or_default();
        let column_name: String = row.try_get("column_name").unwrap_or_default();
        let is_unique: bool = row.try_get("is_unique").unwrap_or(false);
        let index_method: String = row.try_get("index_method").unwrap_or_default();
        let row_opclass: Option<String> = row.try_get("opclass").ok().flatten();
        let index_options: Option<Vec<String>> = row.try_get("index_options").ok().flatten();
        let with_options = normalize_pg_index_options(index_options.as_deref());
        let predicate: Option<String> = row
            .try_get::<Option<String>, _>("index_predicate")
            .ok()
            .flatten()
            .map(|raw| crate::normalize::predicates::normalize_pg_check_expr(&raw));
        let descending: bool = row.try_get("is_descending").unwrap_or(false);
        let nulls_first: bool = row.try_get("nulls_first").unwrap_or(false);
        let order = IndexColumnOrder::new(
            if descending {
                SortOrder::Desc
            } else {
                SortOrder::Asc
            },
            Some(if nulls_first {
                NullsOrder::First
            } else {
                NullsOrder::Last
            }),
        );

        if let Some(entry) = ordered.iter_mut().find(|entry| entry.name == index_name) {
            entry.columns.push(column_name);
            entry.orders.push(order);
            if entry.opclass.is_none() {
                entry.opclass = row_opclass;
            }
        } else {
            ordered.push(PgIndexAccum {
                name: index_name,
                unique: is_unique,
                method: index_method,
                columns: vec![column_name],
                orders: vec![order],
                opclass: row_opclass,
                with_options,
                predicate,
            });
        }
    }

    ordered
        .into_iter()
        .map(|index| LiveIndex {
            kind: parse_live_index_kind(
                &index.method,
                index.opclass.as_deref(),
                &index.with_options,
            ),
            name: index.name,
            columns: index.columns,
            orders: index.orders,
            unique: index.unique,
            predicate: index.predicate,
        })
        .collect()
}

/// Parses the `reloptions` array values returned by `pg_class` into
/// canonical `(key, value)` tuples sorted by key.
pub(crate) fn normalize_pg_index_options(options: Option<&[String]>) -> Vec<(String, String)> {
    let mut normalized = options
        .unwrap_or(&[])
        .iter()
        .filter_map(|entry| {
            let (key, value) = entry.split_once('=')?;
            Some((key.to_string(), value.to_string()))
        })
        .collect::<Vec<_>>();
    normalized.sort_by(|left, right| left.0.cmp(&right.0));
    normalized
}

/// Maps the database-reported access method (and its associated opclass /
/// `WITH (...)` options) onto a typed [`LiveIndexKind`].
fn parse_live_index_kind(
    method: &str,
    opclass: Option<&str>,
    with_options: &[(String, String)],
) -> LiveIndexKind {
    if let Ok(pgmethod) = method.parse::<PgvectorMethod>() {
        let parsed_opclass = opclass.and_then(|v| v.parse::<PgvectorOpClass>().ok());
        let options = parse_pgvector_options(with_options, pgmethod);
        return LiveIndexKind::Pgvector(PgvectorIndex {
            method: pgmethod,
            opclass: parsed_opclass,
            options,
        });
    }
    if let Ok(basic) = method.parse::<BasicIndexType>() {
        return LiveIndexKind::Basic(basic);
    }
    LiveIndexKind::Unknown(Some(method.to_string()))
}

fn parse_pgvector_options(
    with_options: &[(String, String)],
    method: PgvectorMethod,
) -> PgvectorIndexOptions {
    let mut options = PgvectorIndexOptions::default();
    for (key, value) in with_options {
        let parsed = value.parse::<u32>().ok();
        match (method, key.as_str()) {
            (PgvectorMethod::Hnsw, "m") => options.m = parsed,
            (PgvectorMethod::Hnsw, "ef_construction") => options.ef_construction = parsed,
            (PgvectorMethod::Ivfflat, "lists") => options.lists = parsed,
            _ => {}
        }
    }
    options
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_are_sorted_and_split() {
        let normalized = normalize_pg_index_options(Some(&[
            "ef_construction=64".to_string(),
            "m=16".to_string(),
        ]));
        assert_eq!(
            normalized,
            vec![
                ("ef_construction".to_string(), "64".to_string()),
                ("m".to_string(), "16".to_string())
            ]
        );
    }

    #[test]
    fn hnsw_with_options_parses_into_pgvector_index() {
        let kind = parse_live_index_kind(
            "hnsw",
            Some("vector_l2_ops"),
            &[
                ("ef_construction".to_string(), "64".to_string()),
                ("m".to_string(), "16".to_string()),
            ],
        );
        let LiveIndexKind::Pgvector(p) = kind else {
            panic!("expected pgvector kind");
        };
        assert_eq!(p.method, PgvectorMethod::Hnsw);
        assert_eq!(p.opclass, Some(PgvectorOpClass::L2Ops));
        assert_eq!(p.options.m, Some(16));
        assert_eq!(p.options.ef_construction, Some(64));
        assert_eq!(p.options.lists, None);
    }

    #[test]
    fn ivfflat_drops_hnsw_only_options() {
        let kind = parse_live_index_kind(
            "ivfflat",
            Some("vector_l2_ops"),
            &[
                ("lists".to_string(), "100".to_string()),
                ("m".to_string(), "16".to_string()),
            ],
        );
        let LiveIndexKind::Pgvector(p) = kind else {
            panic!("expected pgvector kind");
        };
        assert_eq!(p.method, PgvectorMethod::Ivfflat);
        assert_eq!(p.options.lists, Some(100));
        assert_eq!(p.options.m, None);
    }

    #[test]
    fn btree_resolves_to_basic() {
        assert_eq!(
            parse_live_index_kind("btree", None, &[]),
            LiveIndexKind::Basic(BasicIndexType::BTree)
        );
    }

    #[test]
    fn unknown_method_is_preserved() {
        let kind = parse_live_index_kind("rum", None, &[]);
        assert_eq!(kind, LiveIndexKind::Unknown(Some("rum".to_string())));
    }
}
