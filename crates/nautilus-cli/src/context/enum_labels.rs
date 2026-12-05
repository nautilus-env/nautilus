//! Enum labels a schema change would strand in the rows, and the
//! `--rename-enum-label` declarations that rewrite them instead.

use anyhow::{Context, bail};
use nautilus_migrate::{
    Change, DatabaseProvider, EnumLabelRename, LiveSchema, MigrationSession, RenameDestination,
    SchemaDiff, StrayEnumLabels, plan_enum_label_renames, unrenamed_stray_labels,
};
use nautilus_schema::ir::SchemaIr;

/// Diff `schema` against `live` after the declared label renames.
///
/// Stops when rows hold an enum label that the schema no longer declares and
/// no rename accounts for: after the change no client could read those values.
/// Returns the live schema the changes apply to, with the renames in place,
/// and the changes, renames first.
pub async fn diff_renaming_enum_labels(
    session: &mut MigrationSession<'_>,
    live: &LiveSchema,
    schema: &SchemaIr,
    provider: DatabaseProvider,
    renames: &[EnumLabelRename],
    destination: RenameDestination,
) -> anyhow::Result<(LiveSchema, Vec<Change>)> {
    let stray = session
        .stray_enum_labels(live, schema)
        .await
        .context("Failed to read the enum labels stored in the database")?;
    let unrenamed = unrenamed_stray_labels(&stray, renames);
    if !unrenamed.is_empty() {
        bail!("{}", stray_labels_message(&unrenamed));
    }

    let plan = plan_enum_label_renames(live, schema, provider, renames, &stray, destination);
    let mut changes = plan.changes;
    changes.extend(SchemaDiff::compute(&plan.live, schema, provider));
    Ok((plan.live, changes))
}

fn stray_labels_message(stray: &[StrayEnumLabels]) -> String {
    let mut message = String::from("Rows hold enum labels that the schema no longer declares:");
    for column in stray {
        message.push_str(&format!(
            "\n  {}.{} ({}): {}",
            column.table,
            column.column,
            column.enum_name,
            quoted(&column.labels)
        ));
    }

    let mut suggestions: Vec<String> = Vec::new();
    for column in stray {
        let guess = match (column.labels.as_slice(), column.new_labels.as_slice()) {
            ([_], [only]) => Some(only.as_str()),
            _ => None,
        };
        for label in &column.labels {
            let suggestion = format!(
                "--rename-enum-label {}.{}={}",
                column.enum_name,
                label,
                guess.unwrap_or("NEW")
            );
            if !suggestions.contains(&suggestion) {
                suggestions.push(suggestion);
            }
        }
    }
    message.push_str(
        "\nNo client could read them after this change. If a variant's @map changed, \
         rename its stored label to the new one with ",
    );
    message.push_str(&suggestions.join(" "));
    message.push_str("; otherwise update or delete those rows first.");
    message
}

fn quoted(labels: &[String]) -> String {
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
    fn message_names_the_column_and_fills_the_flag_when_one_label_is_new() {
        let stray = [StrayEnumLabels {
            table: "T".into(),
            column: "s".into(),
            enum_name: "Status".into(),
            labels: vec!["active".into()],
            new_labels: vec!["is_active".into()],
        }];
        let message = stray_labels_message(&stray);
        assert!(message.contains("T.s (Status): \"active\""), "{message}");
        assert!(
            message.contains("--rename-enum-label Status.active=is_active;"),
            "{message}"
        );
    }

    #[test]
    fn message_leaves_the_new_label_open_when_the_database_cannot_tell() {
        let stray = [StrayEnumLabels {
            table: "T".into(),
            column: "s".into(),
            enum_name: "Status".into(),
            labels: vec!["a".into(), "b".into()],
            new_labels: Vec::new(),
        }];
        let message = stray_labels_message(&stray);
        assert!(
            message.contains("--rename-enum-label Status.a=NEW --rename-enum-label Status.b=NEW;"),
            "{message}"
        );
    }
}
