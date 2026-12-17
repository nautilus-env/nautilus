//! Tables outside the inspected schemas that foreign keys point at, such as
//! Supabase's `auth.users`: `db pull` writes each one as an `@@external` model.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::escape_schema_string;
use super::naming::{TableNamingContext, join_logical_fields};
use super::types::render_column_type;
use crate::live::{LiveColumn, LiveIndex, LiveIndexKind, LiveSchema, LiveTable};
use crate::provider::DatabaseProvider;
use nautilus_core::TableName;

/// The tables that foreign keys of `live` reference without `live` holding
/// them, each reduced to the columns those keys reference.
///
/// Such a table was never inspected, so a column takes the type of the first
/// foreign-key column that points at it, and each referenced column set is
/// recorded as a unique index: whatever the table's key is, the database only
/// accepts a foreign key into columns that are unique.
pub(super) fn external_tables(live: &LiveSchema) -> Vec<LiveTable> {
    let mut owners: Vec<&TableName> = live.tables.keys().collect();
    owners.sort();

    let mut tables: BTreeMap<TableName, LiveTable> = BTreeMap::new();
    for owner_name in owners {
        let owner = &live.tables[owner_name];
        for fk in &owner.foreign_keys {
            if live.tables.contains_key(&fk.referenced_table)
                || live.views.contains_key(&fk.referenced_table)
            {
                continue;
            }
            let table = tables
                .entry(fk.referenced_table.clone())
                .or_insert_with(|| LiveTable {
                    name: fk.referenced_table.clone(),
                    columns: Vec::new(),
                    primary_key: Vec::new(),
                    indexes: Vec::new(),
                    check_constraints: Vec::new(),
                    foreign_keys: Vec::new(),
                });
            for (local, referenced) in fk.columns.iter().zip(&fk.referenced_columns) {
                if table
                    .columns
                    .iter()
                    .any(|column| &column.name == referenced)
                {
                    continue;
                }
                let Some(source) = owner.columns.iter().find(|column| &column.name == local) else {
                    continue;
                };
                table.columns.push(LiveColumn {
                    name: referenced.clone(),
                    col_type: source.col_type.clone(),
                    nullable: false,
                    default_value: None,
                    generated_expr: None,
                    computed_kind: None,
                    check_expr: None,
                    auto_increment: false,
                    self_updating: false,
                });
            }
            if !table
                .indexes
                .iter()
                .any(|index| index.columns == fk.referenced_columns)
            {
                table.indexes.push(LiveIndex {
                    name: String::new(),
                    columns: fk.referenced_columns.clone(),
                    orders: Vec::new(),
                    unique: true,
                    kind: LiveIndexKind::Unknown(None),
                    predicate: None,
                });
            }
        }
    }
    tables.into_values().collect()
}

/// Render the `@@external` model of one table from [`external_tables`]: its
/// referenced columns, marked unique, and where the table lives.
pub(super) fn render_external_model_block(
    live: &LiveSchema,
    provider: DatabaseProvider,
    table_name: &TableName,
    table_naming: &HashMap<TableName, TableNamingContext>,
) -> String {
    let table = &live.tables[table_name];
    let naming = &table_naming[table_name];
    let unique_columns: HashSet<&str> = table
        .indexes
        .iter()
        .filter(|index| index.columns.len() == 1)
        .map(|index| index.columns[0].as_str())
        .collect();

    let rendered: Vec<(&String, String, Vec<String>)> = table
        .columns
        .iter()
        .enumerate()
        .map(|(index, column)| {
            let logical = &naming.logical_field_order[index];
            let mut attrs = Vec::new();
            if unique_columns.contains(column.name.as_str()) {
                attrs.push("@unique".to_string());
            }
            if logical != &column.name {
                attrs.push(format!("@map(\"{}\")", escape_schema_string(&column.name)));
            }
            (logical, render_column_type(live, provider, column), attrs)
        })
        .collect();
    let name_w = rendered
        .iter()
        .map(|(name, ..)| name.len())
        .max()
        .unwrap_or(0);
    let type_w = rendered
        .iter()
        .map(|(_, ty, _)| ty.len())
        .max()
        .unwrap_or(0);

    let mut lines = vec![format!("model {} {{", naming.model_name)];
    for (name, ty, attrs) in &rendered {
        let line = format!("  {name:<name_w$}  {ty:<type_w$}  {}", attrs.join("  "));
        lines.push(line.trim_end().to_string());
    }
    for index in table.indexes.iter().filter(|index| index.columns.len() > 1) {
        lines.push(format!(
            "  @@unique([{}])",
            join_logical_fields(naming, &index.columns)
        ));
    }
    lines.extend(super::models::trigger_lines(
        live,
        table_name,
        naming,
        table_naming,
    ));
    lines.push(format!(
        "  @@map(\"{}\")",
        escape_schema_string(&table_name.name)
    ));
    if let Some(schema) = table_name.schema() {
        lines.push(format!("  @@schema(\"{}\")", escape_schema_string(schema)));
    }
    lines.push("  @@external".to_string());
    lines.push("}".to_string());
    lines.join("\n")
}
