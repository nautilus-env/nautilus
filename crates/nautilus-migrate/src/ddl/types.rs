use super::{DatabaseProvider, DdlGenerator};
use crate::error::{MigrationError, Result};
use crate::provider::ProviderStrategy;
use nautilus_schema::ast::StorageStrategy;
use nautilus_schema::ir::{CompositeFieldIr, FieldIr, ResolvedFieldType, ScalarType};

impl DdlGenerator {
    /// Render the provider's column type and array/composite storage strategy.
    ///
    /// SQLite's DECIMAL, DATETIME, TIMESTAMPTZ, FLOAT4 and CHAR(36) spellings
    /// preserve type information for pull; FLOAT4 also keeps a `Float4` apart
    /// from the `REAL` of a `Float`, on SQLite and PostgreSQL alike. MySQL
    /// DATETIME(6) and TIME(6) preserve fractional seconds; its native ENUM
    /// supports defaults and indexes without TEXT's restrictions. PostgreSQL
    /// user-defined type names are quoted to preserve their physical spelling.
    pub(super) fn generate_column_type(
        &self,
        field_type: &ResolvedFieldType,
        _is_optional: bool,
        is_array: bool,
        storage_strategy: Option<StorageStrategy>,
    ) -> Result<String> {
        let strategy = ProviderStrategy::new(self.provider);

        if is_array {
            if let ResolvedFieldType::Scalar(scalar) = field_type {
                if self.provider == DatabaseProvider::Postgres {
                    let base = self.scalar_to_pg_type(scalar)?;
                    return Ok(format!("{}[]", base));
                }
                if let Some(storage_sql) = strategy.array_storage_sql(storage_strategy) {
                    return Ok(storage_sql.to_string());
                }
                return Err(MigrationError::ValidationError(
                    strategy.native_array_support_error(),
                ));
            } else if let ResolvedFieldType::Enum { db_name, .. } = field_type {
                if self.provider == DatabaseProvider::Postgres {
                    return Ok(format!("{}[]", self.quote_type_identifier(db_name)));
                }
                if let Some(storage_sql) = strategy.array_storage_sql(storage_strategy) {
                    return Ok(storage_sql.to_string());
                }
                return Err(MigrationError::ValidationError(
                    strategy.native_array_support_error(),
                ));
            } else if let ResolvedFieldType::CompositeType { type_name, db_name } = field_type {
                if strategy.supports_user_defined_types() {
                    return Ok(format!("{}[]", self.quote_type_identifier(db_name)));
                }
                if let Some(storage_sql) = strategy.composite_storage_sql(storage_strategy) {
                    return Ok(storage_sql.to_string());
                }
                return Err(MigrationError::ValidationError(
                    strategy.native_composite_support_error(type_name, true),
                ));
            } else {
                return Ok("".to_string());
            }
        }

        let base_type = match field_type {
            ResolvedFieldType::Scalar(scalar) => match scalar {
                ScalarType::String => match self.provider {
                    DatabaseProvider::Postgres => "TEXT",
                    DatabaseProvider::Sqlite => "TEXT",
                    DatabaseProvider::Mysql => "VARCHAR(255)",
                },
                ScalarType::Boolean => match self.provider {
                    DatabaseProvider::Postgres => "BOOLEAN",
                    DatabaseProvider::Sqlite => "INTEGER",
                    DatabaseProvider::Mysql => "BOOLEAN",
                },
                ScalarType::Int => match self.provider {
                    DatabaseProvider::Postgres => "INTEGER",
                    DatabaseProvider::Sqlite => "INTEGER",
                    DatabaseProvider::Mysql => "INT",
                },
                ScalarType::BigInt => match self.provider {
                    DatabaseProvider::Postgres => "BIGINT",
                    DatabaseProvider::Sqlite => "INTEGER",
                    DatabaseProvider::Mysql => "BIGINT",
                },
                ScalarType::SmallInt => "SMALLINT",
                ScalarType::Float => match self.provider {
                    DatabaseProvider::Postgres => "DOUBLE PRECISION",
                    DatabaseProvider::Sqlite => "REAL",
                    DatabaseProvider::Mysql => "DOUBLE",
                },
                ScalarType::Float4 => match self.provider {
                    DatabaseProvider::Mysql => "FLOAT",
                    DatabaseProvider::Postgres | DatabaseProvider::Sqlite => "FLOAT4",
                },
                ScalarType::Decimal { precision, scale } => match self.provider {
                    DatabaseProvider::Postgres => &format!("DECIMAL({}, {})", precision, scale),
                    DatabaseProvider::Sqlite => &format!("DECIMAL({}, {})", precision, scale),
                    DatabaseProvider::Mysql => &format!("DECIMAL({}, {})", precision, scale),
                },
                ScalarType::DateTime => match self.provider {
                    DatabaseProvider::Postgres => "TIMESTAMP",
                    DatabaseProvider::Sqlite => "DATETIME",
                    DatabaseProvider::Mysql => "DATETIME(6)",
                },
                ScalarType::DateTimeTz => match self.provider {
                    DatabaseProvider::Mysql => "DATETIME(6)",
                    DatabaseProvider::Postgres | DatabaseProvider::Sqlite => "TIMESTAMPTZ",
                },
                ScalarType::Date => "DATE",
                ScalarType::Time => match self.provider {
                    DatabaseProvider::Mysql => "TIME(6)",
                    DatabaseProvider::Postgres | DatabaseProvider::Sqlite => "TIME",
                },
                ScalarType::Interval => "INTERVAL",
                ScalarType::Inet => "INET",
                ScalarType::Cidr => "CIDR",
                ScalarType::Bytes => match self.provider {
                    DatabaseProvider::Postgres => "BYTEA",
                    DatabaseProvider::Sqlite => "BLOB",
                    DatabaseProvider::Mysql => "BLOB",
                },
                ScalarType::Json => match self.provider {
                    DatabaseProvider::Postgres => "JSONB",
                    DatabaseProvider::Sqlite => "JSON",
                    DatabaseProvider::Mysql => "JSON",
                },
                ScalarType::Citext => "CITEXT",
                ScalarType::Hstore => "HSTORE",
                ScalarType::Ltree => "LTREE",
                ScalarType::Geometry => "GEOMETRY",
                ScalarType::Geography => "GEOGRAPHY",
                ScalarType::Vector { dimension } => {
                    return Ok(format!("VECTOR({})", dimension));
                }
                ScalarType::Jsonb => "JSONB",
                ScalarType::Xml => "XML",
                ScalarType::Char { length } => {
                    return Ok(format!("CHAR({})", length));
                }
                ScalarType::VarChar { length } => {
                    return Ok(format!("VARCHAR({})", length));
                }
                ScalarType::Uuid => match self.provider {
                    DatabaseProvider::Postgres => "UUID",
                    DatabaseProvider::Sqlite => "CHAR(36)",
                    DatabaseProvider::Mysql => "CHAR(36)",
                },
            },
            ResolvedFieldType::Enum {
                enum_name,
                db_name,
                variants,
                ..
            } => match self.provider {
                DatabaseProvider::Postgres => return Ok(self.quote_type_identifier(db_name)),
                DatabaseProvider::Mysql => {
                    return mysql_enum_type(
                        enum_name,
                        variants
                            .iter()
                            .map(|variant| field_type.enum_db_label(variant)),
                    );
                }
                DatabaseProvider::Sqlite => "TEXT",
            },
            ResolvedFieldType::Relation(_) => return Ok("".to_string()),
            ResolvedFieldType::CompositeType { type_name, db_name } => {
                if strategy.supports_user_defined_types() {
                    return Ok(self.quote_type_identifier(db_name));
                }
                if let Some(storage_sql) = strategy.composite_storage_sql(storage_strategy) {
                    storage_sql
                } else {
                    return Err(MigrationError::ValidationError(
                        strategy.native_composite_support_error(type_name, false),
                    ));
                }
            }
        };

        Ok(base_type.to_string())
    }

    /// Return the canonical SQL type string for a field (used by the diff engine).
    ///
    /// SQL keywords are lowercased for comparison with the inspector.
    /// Quoted PostgreSQL type names and MySQL enum labels keep their case.
    pub fn column_type_sql(&self, field: &FieldIr) -> Result<String> {
        self.generate_column_type(
            &field.field_type,
            !field.is_required,
            field.is_array,
            field.storage_strategy,
        )
        .map(normalize_generated_type)
    }

    /// Return the comparison type for a composite field, using the same storage
    /// mapping and case normalization as [`Self::column_type_sql`].
    pub fn column_type_sql_for_composite(&self, field: &CompositeFieldIr) -> Result<String> {
        self.generate_column_type(
            &field.field_type,
            !field.is_required,
            field.is_array,
            field.storage_strategy,
        )
        .map(normalize_generated_type)
    }

    /// Map scalar type to PostgreSQL base type for arrays
    pub(super) fn scalar_to_pg_type(&self, scalar: &ScalarType) -> Result<String> {
        Ok(match scalar {
            ScalarType::String => "TEXT",
            ScalarType::Boolean => "BOOLEAN",
            ScalarType::Int => "INTEGER",
            ScalarType::BigInt => "BIGINT",
            ScalarType::SmallInt => "SMALLINT",
            ScalarType::Float => "DOUBLE PRECISION",
            ScalarType::Float4 => "FLOAT4",
            ScalarType::Decimal { precision, scale } => {
                return Ok(format!("DECIMAL({}, {})", precision, scale));
            }
            ScalarType::DateTime => "TIMESTAMP",
            ScalarType::DateTimeTz => "TIMESTAMPTZ",
            ScalarType::Date => "DATE",
            ScalarType::Time => "TIME",
            ScalarType::Interval => "INTERVAL",
            ScalarType::Inet => "INET",
            ScalarType::Cidr => "CIDR",
            ScalarType::Bytes => "BYTEA",
            ScalarType::Json => "JSONB",
            ScalarType::Uuid => "UUID",
            ScalarType::Citext => "CITEXT",
            ScalarType::Hstore => "HSTORE",
            ScalarType::Ltree => "LTREE",
            ScalarType::Geometry => "GEOMETRY",
            ScalarType::Geography => "GEOGRAPHY",
            ScalarType::Vector { dimension } => {
                return Ok(format!("VECTOR({})", dimension));
            }
            ScalarType::Jsonb => "JSONB",
            ScalarType::Xml => "XML",
            ScalarType::Char { length } => {
                return Ok(format!("CHAR({})", length));
            }
            ScalarType::VarChar { length } => {
                return Ok(format!("VARCHAR({})", length));
            }
        }
        .to_string())
    }
}

/// Render a MySQL native column enum: `ENUM('DRAFT', 'PUBLISHED')`.
///
/// A variant containing a quote is escaped by doubling it, the only escape
/// MySQL accepts inside a string literal in ANSI_QUOTES mode as well.
fn normalize_generated_type(sql: String) -> String {
    if sql.starts_with('"') {
        sql
    } else {
        crate::utils::lowercase_outside_quotes(&sql)
    }
}

fn mysql_enum_type<'a>(enum_name: &str, variants: impl Iterator<Item = &'a str>) -> Result<String> {
    let labels = variants
        .map(|label| {
            if label.ends_with(' ') {
                return Err(MigrationError::ValidationError(format!(
                    "MySQL trims trailing spaces from ENUM labels, so {label:?} in enum {enum_name} cannot be stored as declared"
                )));
            }
            Ok(crate::utils::quote_enum_label(DatabaseProvider::Mysql, label))
        })
        .collect::<Result<Vec<_>>>()?;
    if labels.is_empty() {
        Ok("TEXT".to_string())
    } else {
        Ok(format!("ENUM({})", labels.join(", ")))
    }
}
