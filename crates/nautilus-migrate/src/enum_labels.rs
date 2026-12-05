//! Enum labels that a schema change leaves behind in the database.
//!
//! The database knows an enum only by its labels, never by the variant names of
//! the schema, so a variant whose `@map` changed looks like one label removed
//! and another added. Rows still holding the old label would no longer match
//! any variant. [`EnumLabelRename`] is how the user says the label was renamed:
//! [`plan_enum_label_renames`] turns it into changes that rewrite the label in
//! place, and [`StrayEnumLabels`] reports the stored labels that nothing
//! accounts for.

use std::collections::HashSet;
use std::fmt;
use std::fmt::Write as _;
use std::str::FromStr;

use nautilus_core::TableName;
use nautilus_schema::ir::{EnumIr, FieldIr, ResolvedFieldType, SchemaIr};

use crate::change::Change;
use crate::ddl::DatabaseProvider;
use crate::error::{MigrationError, Result};
use crate::live::{LiveColumn, LiveSchema, model_table};
use crate::provider::ProviderStrategy;
use crate::utils::{parse_inline_enum_variants, quote_enum_label};

/// A label stored for an enum variant whose `@map` changed, renamed in place
/// rather than dropped. Spelled `Enum.old=new` on the command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumLabelRename {
    /// Logical enum name, as the schema declares it.
    pub enum_name: String,
    /// The label the database holds.
    pub from: String,
    /// The label the schema now declares for the same variant.
    pub to: String,
}

impl FromStr for EnumLabelRename {
    type Err = String;

    fn from_str(spec: &str) -> std::result::Result<Self, Self::Err> {
        let invalid = || format!("expected ENUM.OLD=NEW, got {spec:?}");
        let (enum_name, labels) = spec.split_once('.').ok_or_else(invalid)?;
        let (from, to) = labels.split_once('=').ok_or_else(invalid)?;
        if enum_name.is_empty() || from.is_empty() || to.is_empty() {
            return Err(invalid());
        }
        Ok(Self {
            enum_name: enum_name.to_owned(),
            from: from.to_owned(),
            to: to.to_owned(),
        })
    }
}

impl fmt::Display for EnumLabelRename {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}={}", self.enum_name, self.from, self.to)
    }
}

/// Labels stored in an enum column that its enum in the target schema does
/// not declare.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrayEnumLabels {
    /// The table holding the column.
    pub table: TableName,
    /// The column's database name.
    pub column: String,
    /// Logical name of the column's enum.
    pub enum_name: String,
    /// The labels, sorted.
    pub labels: Vec<String>,
    /// Labels of the enum that the column's type does not have yet, in
    /// declaration order: the likely new names of `labels`. Empty where the
    /// column admits any text and so cannot tell.
    pub new_labels: Vec<String>,
}

/// Where the statements that rename enum labels will run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenameDestination {
    /// The inspected database, as `db push` applies them. A label that only
    /// rows hold is rewritten in the columns whose rows hold it.
    InspectedDatabase,
    /// A migration file, which runs on other databases. A label that only rows
    /// hold is rewritten in every column of the enum, whatever the inspected
    /// rows contain.
    MigrationFile,
}

/// The live schema as it will be once the declared renames have run, and the
/// changes that run them.
#[derive(Debug, Clone)]
pub struct EnumRenamePlan {
    /// The inspected schema with the renamed labels in place. Diff the target
    /// against it, and give it to the [`DiffApplier`](crate::DiffApplier).
    pub live: LiveSchema,
    /// [`Change::RenameEnumLabels`] and [`Change::RelabelEnumColumn`] changes,
    /// to run before the rest of the diff.
    pub changes: Vec<Change>,
}

/// Check that each rename names an enum of `schema`, a label the enum no
/// longer declares and one it does.
pub fn validate_enum_label_renames(renames: &[EnumLabelRename], schema: &SchemaIr) -> Result<()> {
    let invalid = |rename: &EnumLabelRename, reason: String| {
        MigrationError::ValidationError(format!("--rename-enum-label {rename}: {reason}"))
    };
    let mut sources = HashSet::new();
    let mut destinations = HashSet::new();
    for rename in renames {
        let Some(enum_ir) = schema.enums.get(&rename.enum_name) else {
            return Err(invalid(
                rename,
                format!("the schema declares no enum {}", rename.enum_name),
            ));
        };
        let labels: Vec<&str> = enum_ir.db_variants().collect();
        if !labels.contains(&rename.to.as_str()) {
            return Err(invalid(
                rename,
                format!(
                    "{:?} is not a label of {}, whose labels are {}",
                    rename.to,
                    rename.enum_name,
                    quoted_list(&labels)
                ),
            ));
        }
        if labels.contains(&rename.from.as_str()) {
            return Err(invalid(
                rename,
                format!(
                    "{:?} is still a label of {}, so its rows keep their variant",
                    rename.from, rename.enum_name
                ),
            ));
        }
        if !sources.insert((&rename.enum_name, &rename.from)) {
            return Err(invalid(
                rename,
                format!("{:?} is renamed twice", rename.from),
            ));
        }
        if !destinations.insert((&rename.enum_name, &rename.to)) {
            return Err(invalid(
                rename,
                format!("two labels are renamed to {:?}", rename.to),
            ));
        }
    }
    Ok(())
}

/// The stray labels that no rename accounts for.
pub fn unrenamed_stray_labels(
    stray: &[StrayEnumLabels],
    renames: &[EnumLabelRename],
) -> Vec<StrayEnumLabels> {
    stray
        .iter()
        .filter_map(|column| {
            let labels: Vec<String> = column
                .labels
                .iter()
                .filter(|label| {
                    !renames
                        .iter()
                        .any(|r| r.enum_name == column.enum_name && &r.from == *label)
                })
                .cloned()
                .collect();
            (!labels.is_empty()).then(|| StrayEnumLabels {
                labels,
                ..column.clone()
            })
        })
        .collect()
}

/// Plan the declared renames against the inspected schema.
///
/// A rename takes effect where the database still holds its old label: in the
/// enum type on PostgreSQL, in the column's `ENUM` on MySQL, and in the rows of
/// SQLite columns and of MySQL JSON lists, as `stray` reports them, or in every
/// such column when the destination is a migration file. A rename with nothing
/// to rename is dropped, so the same declaration can be repeated.
pub fn plan_enum_label_renames(
    live: &LiveSchema,
    target: &SchemaIr,
    provider: DatabaseProvider,
    renames: &[EnumLabelRename],
    stray: &[StrayEnumLabels],
    destination: RenameDestination,
) -> EnumRenamePlan {
    let mut planned = live.clone();
    let mut changes = Vec::new();

    let mut enum_names: Vec<&str> = renames.iter().map(|r| r.enum_name.as_str()).collect();
    enum_names.sort_unstable();
    enum_names.dedup();

    for enum_name in enum_names {
        let Some(enum_ir) = target.enums.get(enum_name) else {
            continue;
        };
        let pairs: Vec<(&str, &str)> = renames
            .iter()
            .filter(|r| r.enum_name == enum_name)
            .map(|r| (r.from.as_str(), r.to.as_str()))
            .collect();

        if provider == DatabaseProvider::Postgres {
            let Some(labels) = planned.enums.get_mut(&enum_ir.db_name) else {
                continue;
            };
            let active = renames_present_in(&pairs, labels);
            if active.is_empty() {
                continue;
            }
            for label in labels.iter_mut() {
                if let Some((_, to)) = active.iter().find(|(from, _)| from == label) {
                    label.clone_from(to);
                }
            }
            for table in planned.tables.values_mut() {
                for column in &mut table.columns {
                    if column.col_type == enum_ir.db_name {
                        relabel_live_column(column, provider, &active);
                    }
                }
            }
            changes.push(Change::RenameEnumLabels {
                name: enum_ir.db_name.clone(),
                renames: active,
            });
            continue;
        }

        for column in enum_columns(live, target) {
            if column.enum_ir.logical_name != enum_name {
                continue;
            }
            let list = column.field.is_array;
            let active = if provider == DatabaseProvider::Mysql && !list {
                let Some(labels) = parse_inline_enum_variants(&column.live.col_type) else {
                    continue;
                };
                renames_present_in(&pairs, &labels)
            } else if destination == RenameDestination::MigrationFile {
                owned_pairs(pairs.iter().copied())
            } else {
                let held = stray
                    .iter()
                    .find(|s| s.table == column.table && s.column == column.field.db_name)
                    .map_or(&[][..], |s| s.labels.as_slice());
                owned_pairs(
                    pairs
                        .iter()
                        .copied()
                        .filter(|(from, _)| held.iter().any(|label| label == from)),
                )
            };
            if active.is_empty() {
                continue;
            }
            if provider == DatabaseProvider::Mysql
                && !list
                && let Some(planned_column) = planned
                    .tables
                    .get_mut(&column.table)
                    .and_then(|t| t.columns.iter_mut().find(|c| c.name == column.live.name))
            {
                relabel_live_column(planned_column, provider, &active);
            }
            changes.push(Change::RelabelEnumColumn {
                table: column.table.clone(),
                column: column.field.db_name.clone(),
                list,
                renames: active,
            });
        }
    }

    EnumRenamePlan {
        live: planned,
        changes,
    }
}

/// A column of the target schema typed by one of its enums, present in the
/// live database.
pub(crate) struct EnumColumn<'a> {
    pub(crate) table: TableName,
    pub(crate) field: &'a FieldIr,
    pub(crate) enum_ir: &'a EnumIr,
    pub(crate) live: &'a LiveColumn,
}

/// Enum columns of managed models that already exist, ordered by table and
/// column. Computed columns are left out: their values are not stored by
/// writes, so nothing renames them.
pub(crate) fn enum_columns<'a>(live: &'a LiveSchema, target: &'a SchemaIr) -> Vec<EnumColumn<'a>> {
    let mut columns = Vec::new();
    for model in crate::ddl::managed_models(target) {
        let table = model_table(model);
        let Some(live_table) = live.tables.get(&table) else {
            continue;
        };
        for field in crate::ddl::managed_scalar_fields(model) {
            let ResolvedFieldType::Enum { enum_name, .. } = &field.field_type else {
                continue;
            };
            if field.computed.is_some() {
                continue;
            }
            let (Some(enum_ir), Some(live_column)) = (
                target.enums.get(enum_name),
                live_table.columns.iter().find(|c| c.name == field.db_name),
            ) else {
                continue;
            };
            columns.push(EnumColumn {
                table: table.clone(),
                field,
                enum_ir,
                live: live_column,
            });
        }
    }
    columns.sort_by(|a, b| (&a.table, &a.field.db_name).cmp(&(&b.table, &b.field.db_name)));
    columns
}

/// One query that lists the labels a column stores outside its enum.
pub(crate) struct StrayLabelProbe {
    pub(crate) table: TableName,
    pub(crate) column: String,
    pub(crate) enum_name: String,
    pub(crate) new_labels: Vec<String>,
    pub(crate) sql: String,
}

/// The queries that find stray labels. A PostgreSQL enum column or a MySQL
/// `ENUM` is read only when its type still has a label the schema dropped: the
/// type admits no other. SQLite columns and MySQL JSON lists admit any text,
/// so they are always read.
pub(crate) fn stray_label_probes(
    provider: DatabaseProvider,
    live: &LiveSchema,
    target: &SchemaIr,
) -> Vec<StrayLabelProbe> {
    enum_columns(live, target)
        .into_iter()
        .filter_map(|column| {
            let sql = stray_label_sql(provider, live, &column)?;
            let type_labels = match provider {
                DatabaseProvider::Postgres => live.enums.get(&column.enum_ir.db_name).cloned(),
                DatabaseProvider::Mysql if !column.field.is_array => {
                    parse_inline_enum_variants(&column.live.col_type)
                }
                _ => None,
            };
            let new_labels = type_labels
                .map(|held| {
                    column
                        .enum_ir
                        .db_variants()
                        .filter(|label| !held.iter().any(|h| h == label))
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            Some(StrayLabelProbe {
                table: column.table.clone(),
                column: column.field.db_name.clone(),
                enum_name: column.enum_ir.logical_name.clone(),
                new_labels,
                sql,
            })
        })
        .collect()
}

fn stray_label_sql(
    provider: DatabaseProvider,
    live: &LiveSchema,
    column: &EnumColumn<'_>,
) -> Option<String> {
    let table = ProviderStrategy::new(provider).quote_table(&column.table);
    let col = provider.quote_identifier(&column.field.db_name);
    let labels: Vec<&str> = column.enum_ir.db_variants().collect();
    let known = labels
        .iter()
        .map(|label| quote_enum_label(provider, label))
        .collect::<Vec<_>>()
        .join(", ");
    let keeps_every_label =
        |live_labels: &[String]| live_labels.iter().all(|l| labels.contains(&l.as_str()));
    let list = column.field.is_array;

    match provider {
        DatabaseProvider::Postgres => {
            let db_name = column.enum_ir.db_name.as_str();
            let live_type = column.live.col_type.as_str();
            let native = if list {
                live_type.strip_suffix("[]") == Some(db_name)
            } else {
                live_type == db_name
            };
            if !native || keeps_every_label(live.enums.get(db_name)?) {
                return None;
            }
            Some(if list {
                format!(
                    "SELECT DISTINCT CAST(e.label AS TEXT) FROM {table} AS r \
                     CROSS JOIN LATERAL unnest(r.{col}) AS e(label) \
                     WHERE CAST(e.label AS TEXT) NOT IN ({known})"
                )
            } else {
                format!(
                    "SELECT DISTINCT CAST({col} AS TEXT) FROM {table} \
                     WHERE CAST({col} AS TEXT) NOT IN ({known})"
                )
            })
        }
        DatabaseProvider::Mysql if list => {
            column.live.col_type.eq_ignore_ascii_case("json").then(|| {
                format!(
                    "SELECT DISTINCT CAST(e.label AS CHAR) FROM {table} AS r, \
                 JSON_TABLE(r.{col}, '$[*]' COLUMNS (label TEXT PATH '$')) AS e \
                 WHERE e.label IS NOT NULL AND e.label COLLATE utf8mb4_bin NOT IN ({known})"
                )
            })
        }
        DatabaseProvider::Mysql => {
            if keeps_every_label(&parse_inline_enum_variants(&column.live.col_type)?) {
                return None;
            }
            Some(format!(
                "SELECT DISTINCT CAST({col} AS CHAR) FROM {table} \
                 WHERE CAST({col} AS CHAR) NOT IN ({known})"
            ))
        }
        DatabaseProvider::Sqlite if list => Some(format!(
            "SELECT DISTINCT CAST(e.value AS TEXT) FROM {table} AS r, \
             json_each(CASE WHEN json_valid(r.{col}) THEN r.{col} END) AS e \
             WHERE e.type <> 'null' AND CAST(e.value AS TEXT) NOT IN ({known})"
        )),
        DatabaseProvider::Sqlite => Some(format!(
            "SELECT DISTINCT CAST({col} AS TEXT) FROM {table} \
             WHERE {col} IS NOT NULL AND CAST({col} AS TEXT) NOT IN ({known})"
        )),
    }
}

/// `ALTER TYPE … RENAME VALUE` for each pair, in order.
pub(crate) fn rename_enum_labels_sql(name: &str, renames: &[(String, String)]) -> Vec<String> {
    let provider = DatabaseProvider::Postgres;
    renames
        .iter()
        .map(|(from, to)| {
            format!(
                "ALTER TYPE {} RENAME VALUE {} TO {}",
                provider.quote_identifier(name),
                quote_enum_label(provider, from),
                quote_enum_label(provider, to),
            )
        })
        .collect()
}

/// Statements that rewrite the labels one column stores.
///
/// `column` is the column as it must end up; a MySQL `ENUM` is restated from
/// it after passing through a `VARCHAR`, since an `ENUM` cannot hold the old
/// and the new label at once when they differ only in case.
pub(crate) fn relabel_column_sql(
    provider: DatabaseProvider,
    table: &TableName,
    column_name: &str,
    list: bool,
    renames: &[(String, String)],
    column: Option<&LiveColumn>,
) -> Result<Vec<String>> {
    let quoted_table = ProviderStrategy::new(provider).quote_table(table);
    let col = provider.quote_identifier(column_name);
    match (provider, list) {
        (DatabaseProvider::Sqlite, false) | (DatabaseProvider::Mysql, false) => {
            let literal = |label: &str| text_literal(provider, label, false);
            let mut cases = String::new();
            for (from, to) in renames {
                write!(cases, " WHEN {} THEN {}", literal(from), literal(to))
                    .expect("writing to a string cannot fail");
            }
            let sources = renames
                .iter()
                .map(|(from, _)| literal(from))
                .collect::<Vec<_>>()
                .join(", ");
            let update = format!(
                "UPDATE {quoted_table} SET {col} = CASE {col}{cases} END WHERE {col} IN ({sources})"
            );
            if provider == DatabaseProvider::Sqlite {
                return Ok(vec![update]);
            }

            let unsupported = || {
                MigrationError::UnsupportedChange(format!(
                    "{table}.{column_name} is not a MySQL ENUM column, so its labels cannot be renamed"
                ))
            };
            let column = column.ok_or_else(unsupported)?;
            let labels = parse_inline_enum_variants(&column.col_type).ok_or_else(unsupported)?;
            let width = labels
                .iter()
                .chain(renames.iter().flat_map(|(from, to)| [from, to]))
                .map(|label| label.chars().count())
                .max()
                .unwrap_or(1)
                .max(1);
            let not_null = if column.nullable { "" } else { " NOT NULL" };
            let default = column
                .default_value
                .as_deref()
                .map(|default| format!(" DEFAULT {default}"))
                .unwrap_or_default();
            Ok(vec![
                format!(
                    "ALTER TABLE {quoted_table} MODIFY COLUMN {col} VARCHAR({width}){not_null}"
                ),
                update,
                format!(
                    "ALTER TABLE {quoted_table} MODIFY COLUMN {col} {}{not_null}{default}",
                    mysql_enum_type(&labels)
                ),
            ])
        }
        (DatabaseProvider::Sqlite, true) => {
            let literal = |label: &str| text_literal(provider, label, false);
            let mut cases = String::new();
            for (from, to) in renames {
                write!(
                    cases,
                    " WHEN e.type = 'text' AND e.value = {} THEN {}",
                    literal(from),
                    literal(to)
                )
                .expect("writing to a string cannot fail");
            }
            let sources = renames
                .iter()
                .map(|(from, _)| literal(from))
                .collect::<Vec<_>>()
                .join(", ");
            Ok(vec![format!(
                "UPDATE {quoted_table} SET {col} = (SELECT json_group_array(CASE{cases} ELSE e.value END ORDER BY e.key) \
                 FROM json_each({quoted_table}.{col}) AS e) \
                 WHERE json_valid({col}) AND EXISTS (SELECT 1 FROM json_each(CASE WHEN json_valid({quoted_table}.{col}) THEN {quoted_table}.{col} END) AS e \
                 WHERE e.type = 'text' AND e.value IN ({sources}))"
            )])
        }
        (DatabaseProvider::Mysql, true) => {
            let literal = |label: &str| text_literal(provider, label, true);
            let mut cases = String::new();
            for (from, to) in renames {
                write!(
                    cases,
                    " WHEN JSON_TYPE(e.label) = 'STRING' AND JSON_UNQUOTE(e.label) = {} THEN CAST(JSON_QUOTE({}) AS JSON)",
                    literal(from),
                    literal(to)
                )
                .expect("writing to a string cannot fail");
            }
            let holds_any = renames
                .iter()
                .map(|(from, _)| format!("JSON_CONTAINS({col}, JSON_QUOTE({}))", literal(from)))
                .collect::<Vec<_>>()
                .join(" OR ");
            // A windowed JSON_ARRAYAGG keeps the window's order; the plain
            // aggregate leaves the element order undefined.
            Ok(vec![format!(
                "UPDATE {quoted_table} SET {col} = (SELECT JSON_ARRAYAGG(CASE{cases} ELSE e.label END) OVER (ORDER BY e.position) \
                 FROM JSON_TABLE({quoted_table}.{col}, '$[*]' COLUMNS (position FOR ORDINALITY, label JSON PATH '$')) AS e \
                 ORDER BY e.position DESC LIMIT 1) WHERE {holds_any}"
            )])
        }
        (DatabaseProvider::Postgres, _) => Err(MigrationError::UnsupportedChange(format!(
            "{table}.{column_name}: PostgreSQL renames enum labels in the type"
        ))),
    }
}

/// Apply `renames` to a live column of the renamed enum: the labels of a MySQL
/// `ENUM` type, and a default naming a renamed label.
pub(crate) fn relabel_live_column(
    column: &mut LiveColumn,
    provider: DatabaseProvider,
    renames: &[(String, String)],
) {
    let rename = |label: &str| {
        renames
            .iter()
            .find(|(from, _)| from == label)
            .map(|(_, to)| to.clone())
    };
    if provider == DatabaseProvider::Mysql
        && let Some(labels) = parse_inline_enum_variants(&column.col_type)
    {
        let labels: Vec<String> = labels
            .into_iter()
            .map(|label| rename(&label).unwrap_or(label))
            .collect();
        column.col_type = mysql_enum_type(&labels);
    }
    if let Some(default) = &column.default_value
        && let Some((label, suffix)) = default_label(default)
        && let Some(to) = rename(&label)
    {
        column.default_value = Some(format!("{}{suffix}", quote_enum_label(provider, &to)));
    }
}

/// The label a default names, with the cast that follows it: `'active'::status`
/// gives `active` and `::status`.
fn default_label(default: &str) -> Option<(String, &str)> {
    let body = default.trim().strip_prefix('\'')?;
    let mut label = String::new();
    let mut chars = body.char_indices().peekable();
    let end = loop {
        let (index, ch) = chars.next()?;
        match ch {
            '\'' if chars.next_if(|(_, next)| *next == '\'').is_some() => label.push('\''),
            '\'' => break index + 1,
            ch => label.push(ch),
        }
    };
    let suffix = &body[end..];
    (suffix.is_empty() || suffix.starts_with("::")).then_some((label, suffix))
}

fn mysql_enum_type(labels: &[String]) -> String {
    let labels = labels
        .iter()
        .map(|label| quote_enum_label(DatabaseProvider::Mysql, label))
        .collect::<Vec<_>>()
        .join(", ");
    format!("enum({labels})")
}

/// A text literal. On MySQL a label with a backslash goes through a hex
/// literal, whose bytes do not depend on `NO_BACKSLASH_ESCAPES`; `binary`
/// compares it byte for byte, as JSON strings compare.
fn text_literal(provider: DatabaseProvider, label: &str, binary: bool) -> String {
    let literal = if provider == DatabaseProvider::Mysql && label.contains('\\') {
        format!(
            "CONVERT({} USING utf8mb4)",
            quote_enum_label(provider, label)
        )
    } else {
        format!("'{}'", label.replace('\'', "''"))
    };
    if binary {
        format!("{literal} COLLATE utf8mb4_bin")
    } else {
        literal
    }
}

fn renames_present_in(pairs: &[(&str, &str)], labels: &[String]) -> Vec<(String, String)> {
    let holds = |label: &str| labels.iter().any(|l| l == label);
    owned_pairs(
        pairs
            .iter()
            .copied()
            .filter(|(from, to)| holds(from) && !holds(to)),
    )
}

fn owned_pairs<'a>(pairs: impl Iterator<Item = (&'a str, &'a str)>) -> Vec<(String, String)> {
    pairs
        .map(|(from, to)| (from.to_owned(), to.to_owned()))
        .collect()
}

fn quoted_list(labels: &[&str]) -> String {
    labels
        .iter()
        .map(|label| format!("{label:?}"))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rename_spec_splits_at_the_first_dot_and_equals_sign() {
        let rename: EnumLabelRename = "Status.active=is.active=yes".parse().unwrap();
        assert_eq!(rename.enum_name, "Status");
        assert_eq!(rename.from, "active");
        assert_eq!(rename.to, "is.active=yes");
        assert_eq!(rename.to_string(), "Status.active=is.active=yes");

        for spec in ["Status", "Status.active", ".a=b", "Status.=b", "Status.a="] {
            assert!(spec.parse::<EnumLabelRename>().is_err(), "{spec}");
        }
    }

    #[test]
    fn default_label_reads_the_literal_and_its_cast() {
        assert_eq!(
            default_label("'active'::status"),
            Some(("active".to_owned(), "::status"))
        );
        assert_eq!(default_label("'it''s'"), Some(("it's".to_owned(), "")));
        assert_eq!(default_label("now()"), None);
        assert_eq!(default_label("'a' || 'b'"), None);
    }
}
