use super::{DatabaseProvider, DdlGenerator};
use crate::error::{MigrationError, Result};
use crate::utils::{quote_enum_label, strip_outer_parens};
use nautilus_schema::ir::{DefaultValue, FieldIr, FunctionCall, ResolvedFieldType, ScalarType};

/// SQLite's current time spelled as the connector binds a `DateTime`: `T`
/// between date and time, and milliseconds only when there are some. SQLite
/// compares datetimes as text, and `CURRENT_TIMESTAMP` puts a space there, so
/// its values never equalled those the engine writes, and sorted before them
/// on the same day.
const SQLITE_NOW: &str = "replace(strftime('%Y-%m-%dT%H:%M:%f', 'now'), '.000', '')";

/// Whether `sql` is the `DEFAULT` SQLite gives `now()` and `@updatedAt`,
/// with or without the parentheses introspection drops.
pub(crate) fn is_sqlite_now(sql: &str) -> bool {
    strip_outer_parens(sql.trim()) == SQLITE_NOW
}

/// Whether a default function is written as a `DEFAULT` clause. Not
/// `autoincrement()`, which belongs to the column definition; not the
/// identifiers the engine generates, which have no SQL form; and not a bare
/// `dbgenerated()`, which leaves the column's default to the database.
fn writes_sql_default(function: &FunctionCall) -> bool {
    function.name != "autoincrement"
        && function.id_generator().is_none()
        && (function.name != "dbgenerated" || function.db_generated_sql().is_some())
}

/// Whether `sql` is a number or a keyword constant, which MySQL and SQLite
/// take as a `DEFAULT` without parentheses. MySQL rewrites these when they
/// come in parentheses (`(-1)` reads back as `-(1)`, `(CURRENT_TIMESTAMP)` as
/// `now()`), which the diff would see as a change on every run.
fn is_bare_default_literal(sql: &str) -> bool {
    if [
        "NULL",
        "TRUE",
        "FALSE",
        "CURRENT_TIMESTAMP",
        "CURRENT_DATE",
        "CURRENT_TIME",
    ]
    .iter()
    .any(|keyword| sql.eq_ignore_ascii_case(keyword))
    {
        return true;
    }
    let unsigned = sql.strip_prefix(['-', '+']).unwrap_or(sql);
    unsigned.bytes().any(|byte| byte.is_ascii_digit())
        && unsigned
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.')
        && unsigned.bytes().filter(|&byte| byte == b'.').count() <= 1
}

impl DdlGenerator {
    /// The `DEFAULT` expression of a `dbgenerated("…")`: as written on
    /// PostgreSQL, which takes any expression there; on MySQL and SQLite, in
    /// parentheses unless it is a number or a keyword constant, because they
    /// take nothing else bare (and MySQL takes only an expression on a `TEXT`
    /// or `JSON` column, so a string goes in parentheses too).
    fn db_generated_default_sql(&self, sql: &str) -> String {
        let sql = sql.trim();
        match self.provider {
            DatabaseProvider::Postgres => sql.to_string(),
            DatabaseProvider::Mysql | DatabaseProvider::Sqlite
                if is_bare_default_literal(sql) || strip_outer_parens(sql) != sql =>
            {
                sql.to_string()
            }
            DatabaseProvider::Mysql | DatabaseProvider::Sqlite => format!("({sql})"),
        }
    }

    /// The `DEFAULT` the schema gives a column, if it gives one in SQL (see
    /// [`writes_sql_default`]).
    pub(crate) fn declared_default_sql(&self, field: &FieldIr) -> Result<Option<String>> {
        match &field.default_value {
            Some(DefaultValue::Function(function)) if !writes_sql_default(function) => Ok(None),
            Some(default) => self
                .generate_default_value(default, &field.field_type)
                .map(Some),
            None => Ok(None),
        }
    }

    /// Render a default while preserving literal case and escaping.
    ///
    /// Boolean literals follow introspection: TRUE/FALSE on PostgreSQL, 1/0 on
    /// MySQL and SQLite. MySQL timestamp defaults match the column's precision.
    pub(crate) fn generate_default_value(
        &self,
        default: &DefaultValue,
        field_type: &ResolvedFieldType,
    ) -> Result<String> {
        match default {
            DefaultValue::String(s) if self.provider == DatabaseProvider::Mysql => {
                Ok(quote_enum_label(self.provider, s))
            }
            DefaultValue::String(s) => Ok(format!("'{}'", s.replace('\'', "''"))),
            DefaultValue::Number(n) => Ok(n.clone()),
            DefaultValue::Boolean(b) => match self.provider {
                DatabaseProvider::Postgres => Ok(if *b { "TRUE" } else { "FALSE" }.to_string()),
                DatabaseProvider::Mysql | DatabaseProvider::Sqlite => {
                    Ok(if *b { "1" } else { "0" }.to_string())
                }
            },
            DefaultValue::Function(func) => match func.name.as_str() {
                "autoincrement" => Ok("AUTOINCREMENT".to_string()),
                "uuid" if matches!(func.args.as_slice(), [version] if version == "4") => match self.provider {
                    DatabaseProvider::Postgres => Ok("gen_random_uuid()".to_string()),
                    DatabaseProvider::Sqlite => Ok(concat!(
                        "(lower(hex(randomblob(4))||'-'||hex(randomblob(2))||'-4'||",
                        "substr(hex(randomblob(2)),2)||'-'||substr('89ab',(random() & 3)+1,1)||",
                        "substr(hex(randomblob(2)),2)||'-'||hex(randomblob(6))))",
                    ).to_string()),
                    DatabaseProvider::Mysql => Ok(concat!(
                        "(lower(concat(hex(random_bytes(4)),char(45),hex(random_bytes(2)),char(45,52),",
                        "substr(hex(random_bytes(2)),2),char(45),hex((128 + (ord(random_bytes(1)) % 64))),",
                        "hex(random_bytes(1)),char(45),hex(random_bytes(6)))))",
                    ).to_string()),
                },
                "uuid" if func.args.is_empty() => match self.provider {
                    DatabaseProvider::Postgres => Ok("gen_random_uuid()".to_string()),
                    DatabaseProvider::Sqlite => Ok("(lower(hex(randomblob(4)))||'-'||lower(hex(randomblob(2)))||'-'||lower(hex(randomblob(2)))||'-'||lower(hex(randomblob(2)))||'-'||lower(hex(randomblob(6))))".to_string()),
                    DatabaseProvider::Mysql => Ok("(UUID())".to_string()),
                },
                "uuid" | "uuidv7"
                    if func.name == "uuidv7" || matches!(func.args.as_slice(), [version] if version == "7") => match self.provider {
                    DatabaseProvider::Postgres => Ok("uuidv7()".to_string()),
                    DatabaseProvider::Sqlite => Err(MigrationError::ValidationError(
                        "uuidv7() defaults are not supported by SQLite".to_string(),
                    )),
                    DatabaseProvider::Mysql => Err(MigrationError::ValidationError(
                        "uuidv7() defaults are not supported by MySQL".to_string(),
                    )),
                },
                "uuid" => Err(MigrationError::ValidationError(
                    "uuid() takes no arguments or one integer version, 4 or 7".to_string(),
                )),
                "now" => Ok(self.now_default_sql(field_type)),
                _ if !writes_sql_default(func) => Err(MigrationError::ValidationError(format!(
                    "{}() has no SQL DEFAULT to write",
                    func.name
                ))),
                "dbgenerated" => Ok(self.db_generated_default_sql(
                    func.db_generated_sql().unwrap_or_default(),
                )),
                _ => Ok(format!("{}()", func.name)),
            },
            DefaultValue::Array(values) => self.generate_array_default_value(values, field_type),
            DefaultValue::EnumVariant(variant) => {
                Ok(quote_enum_label(self.provider, field_type.enum_db_label(variant)))
            }
        }
    }

    fn generate_array_default_value(
        &self,
        values: &[DefaultValue],
        field_type: &ResolvedFieldType,
    ) -> Result<String> {
        match self.provider {
            DatabaseProvider::Postgres => {
                let elements = values
                    .iter()
                    .map(|value| self.generate_postgres_array_element(value, field_type))
                    .collect::<Result<Vec<_>>>()?;
                let cast_type = self.postgres_array_cast_type(field_type)?;
                Ok(format!("ARRAY[{}]::{}[]", elements.join(", "), cast_type))
            }
            DatabaseProvider::Sqlite => {
                let json = self.generate_json_array_literal(values, field_type)?;
                Ok(format!("'{}'", json.replace('\'', "''")))
            }
            DatabaseProvider::Mysql => {
                let json = self.generate_json_array_literal(values, field_type)?;
                let literal = json.replace('\\', "\\\\").replace('\'', "''");
                Ok(format!("('{literal}')"))
            }
        }
    }

    fn generate_postgres_array_element(
        &self,
        value: &DefaultValue,
        field_type: &ResolvedFieldType,
    ) -> Result<String> {
        match value {
            DefaultValue::String(s) => Ok(format!("'{}'", s.replace('\'', "''"))),
            DefaultValue::Number(n) => Ok(n.clone()),
            DefaultValue::Boolean(b) => Ok(if *b { "TRUE" } else { "FALSE" }.to_string()),
            DefaultValue::EnumVariant(variant) => Ok(quote_enum_label(
                self.provider,
                field_type.enum_db_label(variant),
            )),
            _ => Err(MigrationError::ValidationError(
                "Array defaults can only contain literal values".to_string(),
            )),
        }
    }

    fn postgres_array_cast_type(&self, field_type: &ResolvedFieldType) -> Result<String> {
        match field_type {
            ResolvedFieldType::Scalar(scalar) => self.scalar_to_pg_type(scalar),
            ResolvedFieldType::Enum { db_name, .. } => Ok(self.quote_type_identifier(db_name)),
            ResolvedFieldType::CompositeType { db_name, .. } => {
                Ok(self.quote_type_identifier(db_name))
            }
            ResolvedFieldType::Relation(_) => Err(MigrationError::ValidationError(
                "Relation fields cannot have array defaults".to_string(),
            )),
        }
    }

    fn generate_json_array_literal(
        &self,
        values: &[DefaultValue],
        field_type: &ResolvedFieldType,
    ) -> Result<String> {
        let elements = values
            .iter()
            .map(|value| self.generate_json_array_element(value, field_type))
            .collect::<Result<Vec<_>>>()?;
        Ok(format!("[{}]", elements.join(",")))
    }

    fn generate_json_array_element(
        &self,
        value: &DefaultValue,
        field_type: &ResolvedFieldType,
    ) -> Result<String> {
        match value {
            DefaultValue::String(s) => Ok(json_string_literal(s)),
            DefaultValue::EnumVariant(variant) => {
                Ok(json_string_literal(field_type.enum_db_label(variant)))
            }
            DefaultValue::Number(n) => Ok(n.clone()),
            DefaultValue::Boolean(b) => Ok(b.to_string()),
            DefaultValue::Array(values) => self.generate_json_array_literal(values, field_type),
            DefaultValue::Function(_) => Err(MigrationError::ValidationError(
                "Array defaults can only contain literal values".to_string(),
            )),
        }
    }

    /// Return the default used by the diff, preserving literal case because
    /// changes can emit it verbatim. Exclude the defaults that have no
    /// `DEFAULT` clause — `autoincrement()`, which belongs to the column
    /// definition, the identifiers the engine generates and a bare
    /// `dbgenerated()` — and include the implicit default supplied by
    /// `@updatedAt` so a later push does not propose dropping it.
    pub fn column_default_sql(&self, field: &FieldIr) -> Result<Option<String>> {
        if field.default_value.is_none() && field.is_updated_at {
            return Ok(Some(self.now_default_sql(&field.field_type)));
        }
        self.declared_default_sql(field)
    }

    /// The `DEFAULT` expression of `now()`, which an `@updatedAt` column is
    /// also created with.
    pub(super) fn now_default_sql(&self, field_type: &ResolvedFieldType) -> String {
        match self.provider {
            DatabaseProvider::Postgres => "CURRENT_TIMESTAMP".to_string(),
            DatabaseProvider::Mysql => self.mysql_current_timestamp(field_type),
            DatabaseProvider::Sqlite => format!("({SQLITE_NOW})"),
        }
    }

    /// MySQL's `CURRENT_TIMESTAMP` at the precision a `DateTime` or
    /// `DateTimeTz` column carries.
    pub(super) fn mysql_current_timestamp(&self, field_type: &ResolvedFieldType) -> String {
        match field_type {
            ResolvedFieldType::Scalar(ScalarType::DateTime | ScalarType::DateTimeTz) => {
                "CURRENT_TIMESTAMP(6)".to_string()
            }
            _ => "CURRENT_TIMESTAMP".to_string(),
        }
    }
}

fn json_string_literal(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
