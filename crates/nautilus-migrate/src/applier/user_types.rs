use super::DiffApplier;
use crate::error::{MigrationError, Result};
use nautilus_core::TableName;

impl DiffApplier<'_> {
    pub(super) fn sql_create_composite_type(&self, name: &str) -> Result<Vec<String>> {
        let ct = self
            .schema
            .composite_types
            .values()
            .find(|ct| ct.db_name == *name)
            .ok_or_else(|| {
                MigrationError::Other(format!(
                    "Composite type definition not found for '{}'",
                    name
                ))
            })?;
        Ok(vec![self.ddl.generate_composite_type(ct)?])
    }

    pub(super) fn sql_drop_type(&self, name: &str) -> String {
        self.strategy().drop_type_sql(name)
    }

    pub(super) fn sql_alter_composite_type(
        &self,
        name: &str,
        added_fields: &[(String, String)],
        dropped_fields: &[String],
        type_changed_fields: &[(String, String, String)],
    ) -> Vec<String> {
        let mut stmts: Vec<String> = Vec::new();
        for (field_name, sql_type) in added_fields {
            stmts.push(format!(
                "ALTER TYPE {} ADD ATTRIBUTE {} {}",
                self.type_q(name),
                self.q(field_name),
                sql_type,
            ));
        }
        for (field_name, _from, to) in type_changed_fields {
            stmts.push(format!(
                "ALTER TYPE {} ALTER ATTRIBUTE {} TYPE {} CASCADE",
                self.type_q(name),
                self.q(field_name),
                to,
            ));
        }
        for field_name in dropped_fields {
            stmts.push(format!(
                "ALTER TYPE {} DROP ATTRIBUTE {} CASCADE",
                self.type_q(name),
                self.q(field_name),
            ));
        }
        stmts
    }

    pub(super) fn sql_create_enum(&self, name: &str, variants: &[String]) -> String {
        if let Some(def) = self.schema.enums.values().find(|e| e.db_name == name) {
            return self.ddl.generate_enum_type(def);
        }

        self.strategy()
            .create_enum_sql(name, variants.iter().map(String::as_str))
    }

    /// Alter an enum type.
    ///
    /// Adding variants preserves the existing type. Removing or reordering
    /// variants recreates it and casts dependent columns across via text.
    pub(super) fn sql_alter_enum(
        &self,
        name: &str,
        added_variants: &[String],
        removed_variants: &[String],
        reordered: bool,
    ) -> Result<Vec<String>> {
        let enum_def = self.schema.enums.values().find(|e| e.db_name == name);
        if removed_variants.is_empty() && !reordered {
            let target_order: Vec<_> = enum_def
                .into_iter()
                .flat_map(|def| def.db_variants())
                .collect();
            let live_order = self.live.enums.get(name).map_or(&[][..], Vec::as_slice);
            let quote = |label: &str| crate::utils::quote_enum_label(self.ddl.provider(), label);
            return Ok(added_variants
                .iter()
                .map(|v| {
                    let mut statement = format!(
                        "ALTER TYPE {} ADD VALUE IF NOT EXISTS {}",
                        self.type_q(name),
                        quote(v)
                    );
                    if let Some(position) = target_order.iter().position(|label| label == v)
                        && let Some(next) = target_order[position + 1..]
                            .iter()
                            .find(|label| live_order.iter().any(|live| live == **label))
                    {
                        statement.push_str(" BEFORE ");
                        statement.push_str(&quote(next));
                    }
                    statement
                })
                .collect());
        }

        let enum_def = enum_def.ok_or_else(|| {
            MigrationError::Other(format!("Enum definition not found for '{}'", name))
        })?;

        let old_name = format!("{}_old", name);
        let variants_sql = enum_def
            .db_variants()
            .map(|v| crate::utils::quote_enum_label(self.ddl.provider(), v))
            .collect::<Vec<_>>()
            .join(", ");

        let mut stmts = vec![
            format!(
                "ALTER TYPE {} RENAME TO {}",
                self.type_q(name),
                self.q(&old_name)
            ),
            format!(
                "CREATE TYPE {} AS ENUM ({})",
                self.type_q(name),
                variants_sql
            ),
        ];

        for (table_name, table) in &self.live.tables {
            for col in &table.columns {
                let suffix = if col.col_type == name {
                    ""
                } else if col.col_type.strip_suffix("[]") == Some(name) {
                    "[]"
                } else {
                    continue;
                };
                let new_type = format!("{}{suffix}", self.type_q(name));
                let old_type = format!("{}{suffix}", self.type_q(&old_name));
                let old_type_unquoted = format!("{old_name}{suffix}");
                stmts.extend(self.recast_enum_column(
                    table_name,
                    col,
                    &new_type,
                    &old_type,
                    &old_type_unquoted,
                ));
            }
        }

        stmts.push(format!("DROP TYPE {}", self.type_q(&old_name)));
        Ok(stmts)
    }

    /// Statements that move one column from the renamed old enum type onto the
    /// freshly created one, preserving its DEFAULT across the cast.
    fn recast_enum_column(
        &self,
        table_name: &TableName,
        col: &crate::live::LiveColumn,
        new_type: &str,
        old_type: &str,
        old_type_unquoted: &str,
    ) -> Vec<String> {
        let mut stmts = Vec::new();

        if col.default_value.is_some() {
            stmts.push(format!(
                "ALTER TABLE {} ALTER COLUMN {} DROP DEFAULT",
                self.q_table(table_name),
                self.q(&col.name),
            ));
        }

        stmts.push(format!(
            "ALTER TABLE {} ALTER COLUMN {} TYPE {} \
             USING {}::text::{}",
            self.q_table(table_name),
            self.q(&col.name),
            new_type,
            self.q(&col.name),
            new_type,
        ));

        // The live default may name a label the new type no longer has.
        let default = match self.find_field(table_name, &col.name) {
            Ok(field) => self.ddl.column_default_sql(field).ok().flatten(),
            Err(_) => col.default_value.as_ref().map(|default| {
                default
                    .strip_suffix(&format!("::{old_type_unquoted}"))
                    .or_else(|| default.strip_suffix(&format!("::{old_type}")))
                    .unwrap_or(default)
                    .to_owned()
            }),
        };
        if let Some(expression) = default {
            stmts.push(format!(
                "ALTER TABLE {} ALTER COLUMN {} SET DEFAULT ({expression})::{new_type}",
                self.q_table(table_name),
                self.q(&col.name),
            ));
        }

        stmts
    }

    /// Quote a PostgreSQL type identifier without folding its case.
    fn type_q(&self, name: &str) -> String {
        self.provider.quote_identifier(name)
    }
}
