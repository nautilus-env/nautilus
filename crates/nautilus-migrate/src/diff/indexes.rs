//! Index diff pass, and the matching rules that decide whether a declared index
//! and an inspected one describe the same physical index.

use std::collections::HashSet;

use nautilus_schema::ir::{BasicIndexType, IndexColumnOrder, IndexKind, ModelIr, SchemaIr};

use super::DiffAccumulator;
use crate::change::Change;
use crate::ddl::DatabaseProvider;
use crate::ddl::indexes::secondary_index_name;
use crate::live::{LiveIndex, LiveIndexKind, LiveTable};
use crate::normalize::predicates::normalize_check_expr;
use crate::normalize::sql_text::lex_catalog_expr;
use crate::utils::default_index_name;
use nautilus_core::TableName;

impl DiffAccumulator {
    /// Diff the indexes of one table, matching on the ordered column list,
    /// uniqueness, access method, and — for explicitly named indexes — name.
    pub(super) fn diff_indexes(
        &mut self,
        table_name: &TableName,
        live_table: &LiveTable,
        model: &ModelIr,
        schema: &SchemaIr,
        unmanaged_columns: &std::collections::HashSet<&str>,
    ) {
        let target_indexes = collect_target_indexes(self.provider, schema, model);
        let rebuilt_columns: HashSet<_> = if self.provider == DatabaseProvider::Postgres {
            self.changes
                .iter()
                .filter_map(|change| match change {
                    Change::ComputedExprChanged { table, column, .. } if table == table_name => {
                        Some(column.clone())
                    }
                    _ => None,
                })
                .collect()
        } else {
            HashSet::new()
        };

        let mut retained: HashSet<&str> = live_table
            .indexes
            .iter()
            .filter(|i| {
                target_indexes.iter().any(|target| indexes_match(target, i))
                    || i.columns
                        .iter()
                        .any(|column| unmanaged_columns.contains(column.as_str()))
            })
            .map(|i| i.name.as_str())
            .collect();

        let mut added_names = HashSet::new();
        for ti in &target_indexes {
            let existing = live_table.indexes.iter().find(|li| indexes_match(ti, li));
            if existing.is_none() || index_uses_rebuilt_column(ti, &rebuilt_columns) {
                let index_name = existing
                    .map_or(&ti.effective_name, |index| &index.name)
                    .clone();
                if !ti.unique {
                    added_names.insert(index_name.clone());
                }
                self.changes.push(Change::IndexAdded {
                    table: table_name.clone(),
                    columns: ti.columns.clone(),
                    orders: ti.orders.clone().unwrap_or_default(),
                    unique: ti.unique,
                    kind: ti.kind.clone(),
                    index_name: Some(index_name),
                    predicate: ti.predicate.clone(),
                });
            }
        }

        if self.provider == DatabaseProvider::Mysql {
            retain_mysql_foreign_key_indexes(live_table, &self.changes, &mut retained);
            // The added index replaces its namesake in one ALTER TABLE: a
            // separate DROP INDEX fails while a foreign key needs the index.
            retained.extend(
                live_table
                    .indexes
                    .iter()
                    .filter(|li| !li.unique && added_names.contains(&li.name))
                    .map(|li| li.name.as_str()),
            );
        }
        for li in &live_table.indexes {
            if !retained.contains(li.name.as_str()) {
                self.changes.push(Change::IndexDropped {
                    table: table_name.clone(),
                    columns: li.columns.clone(),
                    orders: li.orders.clone(),
                    unique: li.unique,
                    index_name: li.name.clone(),
                });
            }
        }
    }
}

fn index_uses_rebuilt_column(index: &TargetIndex, rebuilt_columns: &HashSet<String>) -> bool {
    !rebuilt_columns.is_empty()
        && (index.columns.iter().any(|column| rebuilt_columns.contains(column))
            || index.predicate.as_deref().is_some_and(|sql| {
                lex_catalog_expr(sql, DatabaseProvider::Postgres, false).is_some_and(|tokens| {
                    tokens.iter().any(|token| {
                        matches!(&token.kind, nautilus_schema::TokenKind::Ident(column) if rebuilt_columns.contains(column))
                    })
                })
            }))
}

/// InnoDB creates an index when a new foreign key has no index with its
/// columns as the leading key. The catalog does not distinguish that index
/// from an explicit one. Keep a non-unique covering index when a surviving
/// constraint would otherwise lose its last one.
fn retain_mysql_foreign_key_indexes<'a>(
    table: &'a LiveTable,
    changes: &[Change],
    retained: &mut HashSet<&'a str>,
) {
    let mut foreign_keys: Vec<_> = table.foreign_keys.iter().collect();
    foreign_keys.sort_by_key(|fk| std::cmp::Reverse(fk.columns.len()));
    for fk in foreign_keys {
        if table.primary_key.starts_with(&fk.columns)
            || changes.iter().any(|change| {
                matches!(change, Change::ForeignKeyDropped {
                table: changed_table, constraint_name,
            } if *changed_table == table.name && *constraint_name == fk.constraint_name)
            })
        {
            continue;
        }
        let covering = table.indexes.iter().filter(|i| {
            i.kind == LiveIndexKind::Basic(BasicIndexType::BTree)
                && i.columns.starts_with(&fk.columns)
        });
        if covering.clone().any(|i| retained.contains(i.name.as_str())) {
            continue;
        }
        if let Some(index) = covering
            .filter(|i| !i.unique)
            .min_by_key(|i| (i.columns.len(), &i.name))
        {
            retained.insert(&index.name);
        }
    }
}

/// An index declared in the target schema, normalised for comparison against
/// the live database.
struct TargetIndex {
    /// Physical column names in key order, as declared.
    columns: Vec<String>,
    /// Key order of each column. `None` for a `@@unique`, which declares no
    /// order and so accepts any.
    orders: Option<Vec<IndexColumnOrder>>,
    unique: bool,
    kind: IndexKind,
    predicate: Option<String>,
    effective_name: String,
    /// Only indexes with an explicit `map:`/`name:` require the physical name
    /// to match; auto-named ones are matched structurally.
    name_must_match: bool,
}

/// Collect the target indexes of `model`, merging `@@index` declarations and
/// `@@unique` constraints into a single comparable list.
fn collect_target_indexes(
    provider: DatabaseProvider,
    schema: &SchemaIr,
    model: &ModelIr,
) -> Vec<TargetIndex> {
    let resolve_cols = |fields: &[String]| -> Vec<String> {
        fields
            .iter()
            .map(|name| {
                model
                    .find_field(name)
                    .map(|f| f.db_name.clone())
                    .unwrap_or_else(|| name.clone())
            })
            .collect()
    };
    let mut idxs: Vec<TargetIndex> = Vec::new();

    for idx in &model.indexes {
        let cols = resolve_cols(&idx.fields);
        let ddl_name = idx
            .map
            .clone()
            .unwrap_or_else(|| secondary_index_name(provider, schema, model, &cols));
        idxs.push(TargetIndex {
            columns: cols,
            orders: Some(idx.orders.clone()),
            unique: false,
            kind: idx.kind.clone(),
            predicate: idx.predicate.clone(),
            effective_name: ddl_name,
            name_must_match: idx.map.is_some(),
        });
    }

    for uc in &model.unique_constraints {
        let cols = resolve_cols(&uc.fields);
        let ddl_name = default_index_name(provider, &model.db_name, &cols);
        idxs.push(TargetIndex {
            columns: cols,
            orders: None,
            unique: true,
            kind: IndexKind::Default,
            predicate: None,
            effective_name: ddl_name,
            name_must_match: false,
        });
    }

    idxs
}

/// Returns `true` when a target index and a live index describe the same
/// physical index.
///
/// Columns compare in key order: `(a, b)` and `(b, a)` hold the same values
/// but serve different queries, so a reordered declaration is a new index. The
/// direction of each column counts the same way.
fn indexes_match(target: &TargetIndex, live: &LiveIndex) -> bool {
    live.columns == target.columns
        && target.orders.as_ref().is_none_or(|orders| {
            (0..target.columns.len())
                .all(|i| IndexColumnOrder::at(orders, i) == IndexColumnOrder::at(&live.orders, i))
        })
        && live.unique == target.unique
        && (!target.name_must_match || live.name == target.effective_name)
        && index_kinds_match(&target.kind, &live.kind)
        && index_predicates_match(target.predicate.as_deref(), live.predicate.as_deref())
}

/// Compares a declared partial-index predicate against the one the database
/// reports.
///
/// Both PostgreSQL and SQLite re-render the predicate from their own parse
/// tree, so the stored text differs from the schema source in whitespace,
/// added parentheses and (on PostgreSQL) explicit casts on every literal.
/// Comparing the normalised forms — the same normalisation `CHECK` constraints
/// already use — avoids a permanent drop/recreate cycle for an index that has
/// not actually changed.
fn index_predicates_match(target: Option<&str>, live: Option<&str>) -> bool {
    match (target, live) {
        (None, None) => true,
        (Some(t), Some(l)) => normalize_check_expr(t) == normalize_check_expr(l),
        _ => false,
    }
}

/// Returns `true` when a target [`IndexKind`] and an inspected [`LiveIndexKind`]
/// describe the same access method.
///
/// The interesting subtlety is that a target schema with no `type:` argument
/// (`IndexKind::Default`) must compare equal to a live BTree index — which
/// the database reports either as `LiveIndexKind::Basic(BTree)` (Postgres,
/// MySQL) or `LiveIndexKind::Unknown(None)` (SQLite, which does not expose
/// access methods at all).
fn index_kinds_match(target: &IndexKind, live: &LiveIndexKind) -> bool {
    match (target, live) {
        (IndexKind::Default, LiveIndexKind::Unknown(None)) => true,
        (IndexKind::Default, LiveIndexKind::Basic(BasicIndexType::BTree)) => true,
        (IndexKind::Basic(BasicIndexType::BTree), LiveIndexKind::Unknown(None)) => true,
        (IndexKind::Basic(t), LiveIndexKind::Basic(l)) => t == l,
        (IndexKind::Pgvector(t), LiveIndexKind::Pgvector(l)) => t == l,
        _ => false,
    }
}
