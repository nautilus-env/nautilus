use std::collections::{HashMap, HashSet};

use sqlx::PgPool;
use sqlx::postgres::PgRow;

use super::{SchemaInspector, group_pg_foreign_keys, group_pg_indexes};
use crate::error::{MigrationError, Result};
use crate::live::{
    ComputedKind, LiveColumn, LiveCompositeField, LiveCompositeType, LiveSchema, LiveTable,
};
use crate::normalize::defaults::normalize_pg_default;
use crate::normalize::predicates::{normalize_check_expr, normalize_pg_check_expr};
use crate::normalize::types::{normalize_pg_composite_field_type, normalize_pg_type};
use crate::provider::{DatabaseProvider, column_check_constraint_name};
use nautilus_core::TableName;
use nautilus_schema::ir::{PolicyCommand, PolicyIr, PolicyKind, RowLevelSecurity};

const TABLES_SQL: &str = "SELECT c.relname AS table_name, \
            c.relrowsecurity AS row_security, \
            c.relforcerowsecurity AS force_row_security \
     FROM pg_class c \
     JOIN pg_namespace n ON n.oid = c.relnamespace \
     WHERE n.nspname = $1 \
       AND c.relkind IN ('r', 'p') \
       AND c.relname !~ '^_nautilus_' \
     ORDER BY c.relname";

/// The row-level security policies of one schema's tables, with the roles by
/// name (`public` for the `0` that stands for every role) and the expressions
/// as PostgreSQL prints them.
const POLICIES_SQL: &str = "SELECT c.relname AS table_name, \
            p.polname::text AS name, \
            p.polcmd::text AS command, \
            p.polpermissive AS permissive, \
            ARRAY(SELECT CASE WHEN r = 0 THEN 'public' ELSE pg_get_userbyid(r)::text END \
                  FROM unnest(p.polroles) AS r) AS roles, \
            pg_get_expr(p.polqual, p.polrelid) AS using_expr, \
            pg_get_expr(p.polwithcheck, p.polrelid) AS check_expr \
     FROM pg_policy p \
     JOIN pg_class c ON c.oid = p.polrelid \
     JOIN pg_namespace n ON n.oid = c.relnamespace \
     WHERE n.nspname = $1 \
       AND c.relkind IN ('r', 'p') \
       AND c.relname !~ '^_nautilus_' \
     ORDER BY c.relname, p.polname";

/// The probe policy [`rewrite_policy_expressions`] creates on a temporary copy
/// of a table, read back by name.
const PROBE_POLICY_SQL: &str = "SELECT pg_get_expr(p.polqual, p.polrelid) \
     FROM pg_policy p \
     JOIN pg_class c ON c.oid = p.polrelid \
     WHERE c.relnamespace = pg_my_temp_schema() \
       AND c.relname = $1 \
       AND p.polname = 'nautilus_probe'";

const COMPACT_POLICY_SQL: &str = "SELECT pg_get_expr(expr, c.oid) AS original, \
            pg_get_expr(expr, c.oid, true) AS compact, \
            ARRAY(SELECT a.attname::text FROM pg_attribute a \
                  WHERE a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped \
                    AND a.atttypid = 'pg_catalog.text'::regtype) AS text_columns \
     FROM pg_policy p \
     JOIN pg_class c ON c.oid = p.polrelid \
     JOIN pg_namespace n ON n.oid = c.relnamespace \
     CROSS JOIN LATERAL (VALUES (p.polqual), (p.polwithcheck)) AS expressions(expr) \
     WHERE n.nspname = $1 AND c.relname = $2 AND expr IS NOT NULL";

/// NOTE: plain views only (`relkind = 'v'`). A materialized view has no row in
/// [`COLUMNS_SQL`], which reads the relation kinds `information_schema.columns`
/// covers, so listing one here would yield a view with no fields.
const VIEWS_SQL: &str = "SELECT c.relname AS table_name      FROM pg_class c      JOIN pg_namespace n ON n.oid = c.relnamespace      WHERE n.nspname = $1        AND c.relkind = 'v'        AND c.relname !~ '^_nautilus_'      ORDER BY c.relname";

/// The columns of every table and view in a schema, as
/// `information_schema.columns` describes them but read from the catalogs:
/// that view leaves out the columns of a table the connected role holds no
/// privilege on, and the diff would then propose adding every one of them.
/// A sequence counts as owned like `pg_get_serial_sequence` finds it, which
/// needs `USAGE` on the schema to resolve the table by name.
const COLUMNS_SQL: &str = "SELECT c.relname::text AS table_name, \
            a.attname::text AS column_name, \
            COALESCE(bt.typname, t.typname)::text AS udt_name, \
            pg_catalog.format_type(a.atttypid, a.atttypmod) AS formatted_type, \
            CASE WHEN a.attnotnull OR (t.typtype = 'd' AND t.typnotnull) \
                 THEN 'NO' ELSE 'YES' END AS is_nullable, \
            CASE WHEN a.attgenerated = '' THEN pg_get_expr(ad.adbin, ad.adrelid) END \
                AS column_default, \
            COALESCE(a.attgenerated = '' \
                AND pg_get_expr(ad.adbin, ad.adrelid) LIKE 'nextval(%' \
                AND EXISTS ( \
                    SELECT 1 FROM pg_depend d \
                    JOIN pg_class s ON s.oid = d.objid AND s.relkind = 'S' \
                    WHERE d.classid = 'pg_class'::regclass \
                      AND d.objsubid = 0 \
                      AND d.refclassid = 'pg_class'::regclass \
                      AND d.refobjid = c.oid \
                      AND d.refobjsubid = a.attnum \
                      AND d.deptype IN ('a', 'i')), false) AS owns_sequence_default, \
            information_schema._pg_char_max_length( \
                information_schema._pg_truetypid(a.*, t.*), \
                information_schema._pg_truetypmod(a.*, t.*))::integer AS character_maximum_length, \
            information_schema._pg_numeric_precision( \
                information_schema._pg_truetypid(a.*, t.*), \
                information_schema._pg_truetypmod(a.*, t.*))::integer AS numeric_precision, \
            information_schema._pg_numeric_scale( \
                information_schema._pg_truetypid(a.*, t.*), \
                information_schema._pg_truetypmod(a.*, t.*))::integer AS numeric_scale, \
            CASE WHEN a.attgenerated <> '' THEN pg_get_expr(ad.adbin, ad.adrelid) END \
                AS generation_expression \
     FROM pg_attribute a \
     JOIN pg_class c ON c.oid = a.attrelid \
     JOIN pg_namespace n ON n.oid = c.relnamespace \
     JOIN pg_type t ON t.oid = a.atttypid \
     LEFT JOIN pg_type bt ON t.typtype = 'd' AND bt.oid = t.typbasetype \
     LEFT JOIN pg_attrdef ad ON ad.adrelid = a.attrelid AND ad.adnum = a.attnum \
     WHERE n.nspname = $1 \
       AND c.relkind IN ('r', 'v', 'f', 'p') \
       AND c.relname !~ '^_nautilus_' \
       AND a.attnum > 0 \
       AND NOT a.attisdropped \
     ORDER BY c.relname, a.attnum";

/// Read from the catalogs for the same reason as [`COLUMNS_SQL`]:
/// `information_schema.table_constraints` hides the primary key of a table the
/// role can only `SELECT` from.
const PRIMARY_KEYS_SQL: &str = "SELECT t.relname::text AS table_name, \
            a.attname::text AS column_name \
     FROM pg_constraint con \
     JOIN pg_class t ON t.oid = con.conrelid \
     JOIN pg_namespace n ON n.oid = t.relnamespace \
     JOIN LATERAL unnest(con.conkey) WITH ORDINALITY AS k(attnum, ord) ON true \
     JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum = k.attnum \
     WHERE con.contype = 'p' \
       AND n.nspname = $1 \
       AND t.relname !~ '^_nautilus_' \
     ORDER BY t.relname, k.ord";

const INDEXES_SQL: &str = "SELECT \
         tbl.relname                                           AS table_name, \
         idx.relname                                           AS index_name, \
         con.conname                                           AS unique_constraint, \
         attr.attname                                          AS column_name, \
         ix.indisunique                                        AS is_unique, \
         am.amname                                             AS index_method, \
         CASE WHEN op.opcname LIKE 'vector_%' THEN op.opcname END AS opclass, \
         idx.reloptions                                         AS index_options, \
         pg_get_expr(ix.indpred, ix.indrelid)                   AS index_predicate, \
         (COALESCE(k.option, 0) & 1) = 1                        AS is_descending, \
         (COALESCE(k.option, 0) & 2) = 2                        AS nulls_first, \
         k.ord                                                  AS column_position \
     FROM pg_class       tbl \
     JOIN pg_namespace   ns   ON ns.oid            = tbl.relnamespace \
     JOIN pg_index       ix   ON tbl.oid           = ix.indrelid \
     JOIN pg_class       idx  ON idx.oid           = ix.indexrelid \
     LEFT JOIN pg_constraint con ON con.conrelid   = tbl.oid \
                                AND con.conindid  = idx.oid AND con.contype = 'u' \
     JOIN pg_am          am   ON am.oid            = idx.relam \
     JOIN unnest(ix.indkey::int[], ix.indclass::oid[], ix.indoption::int[]) \
          WITH ORDINALITY AS k(attnum, opclass_oid, option, ord) ON true \
     JOIN pg_attribute   attr ON attr.attrelid      = tbl.oid \
                             AND attr.attnum        = k.attnum \
     LEFT JOIN pg_opclass op  ON op.oid             = k.opclass_oid \
     WHERE ns.nspname = $1 \
       AND tbl.relname !~ '^_nautilus_' \
       AND tbl.relkind = 'r' \
       AND ix.indisprimary = false \
     ORDER BY tbl.relname, idx.relname, k.ord";

const CHECKS_SQL: &str = "SELECT t.relname AS table_name, \
            c.conname AS constraint_name, \
            pg_get_constraintdef(c.oid) AS constraint_def \
     FROM pg_constraint c \
     JOIN pg_class t ON t.oid = c.conrelid \
     JOIN pg_namespace n ON n.oid = t.relnamespace \
     WHERE c.contype = 'c' \
       AND n.nspname = $1 \
       AND t.relname !~ '^_nautilus_' \
     ORDER BY t.relname, c.conname";

const FOREIGN_KEYS_SQL: &str = "SELECT \
         t.relname                                    AS table_name, \
         c.conname                                    AS constraint_name, \
         a.attname                                    AS column_name, \
         rf.relname                                   AS referenced_table, \
         rn.nspname                                   AS referenced_schema, \
         ra.attname                                   AS referenced_column, \
         c.confdeltype::text                          AS delete_type, \
         c.confupdtype::text                          AS update_type \
     FROM pg_constraint c \
     JOIN pg_class t   ON t.oid  = c.conrelid \
     JOIN pg_class rf  ON rf.oid = c.confrelid \
     JOIN pg_namespace n  ON n.oid  = t.relnamespace \
     JOIN pg_namespace rn ON rn.oid = rf.relnamespace \
     JOIN LATERAL unnest(c.conkey, c.confkey) \
          WITH ORDINALITY AS u(local_att, ref_att, pos) ON true \
     JOIN pg_attribute a  \
       ON a.attrelid = c.conrelid  AND a.attnum = u.local_att \
     JOIN pg_attribute ra \
       ON ra.attrelid = c.confrelid AND ra.attnum = u.ref_att \
     WHERE c.contype = 'f' \
       AND n.nspname = $1 \
       AND t.relname !~ '^_nautilus_' \
     ORDER BY t.relname, c.conname, u.pos";

const ENUMS_SQL: &str = "SELECT t.typname AS enum_name, e.enumlabel AS variant \
     FROM pg_type t \
     JOIN pg_enum e ON t.oid = e.enumtypid \
     JOIN pg_namespace n ON n.oid = t.typnamespace \
     WHERE n.nspname = $1 \
     ORDER BY t.typname, e.enumsortorder";

const COMPOSITE_TYPES_SQL: &str = "SELECT t.typname AS composite_name, \
            a.attname AS field_name, \
            pg_catalog.format_type(a.atttypid, a.atttypmod) AS field_type \
     FROM pg_type t \
     JOIN pg_namespace n ON n.oid = t.typnamespace \
     JOIN pg_attribute a ON a.attrelid = t.typrelid \
     WHERE t.typtype = 'c' \
       AND n.nspname = $1 \
       AND a.attnum > 0 \
       AND NOT a.attisdropped \
       AND NOT EXISTS ( \
           SELECT 1 FROM pg_class c \
           WHERE c.reltype = t.oid \
             AND c.relkind IN ('r', 'v', 'm', 'p') \
       ) \
     ORDER BY t.typname, a.attnum";

const SCHEMAS_SQL: &str = "SELECT nspname FROM pg_namespace \
     WHERE nspname NOT LIKE 'pg%' AND nspname <> 'information_schema'";

const EXTENSIONS_SQL: &str = "SELECT e.extname, e.extversion, n.nspname AS extschema \
     FROM pg_extension e \
     JOIN pg_namespace n ON n.oid = e.extnamespace \
     WHERE e.extname <> 'plpgsql'";

impl SchemaInspector {
    pub(super) async fn inspect_postgres(
        &self,
        reset: Option<&nautilus_schema::ir::SchemaIr>,
    ) -> Result<LiveSchema> {
        let pool = PgPool::connect_with(postgres_connect_options(&self.url)?)
            .await
            .map_err(|e| MigrationError::Database(format!("PostgreSQL connection failed: {e}")))?;

        let mut live = LiveSchema::default();

        // A declared schema list is what makes a table name qualified: without
        // one the connection's `search_path` alone decides where an unqualified
        // name lands, and stamping a schema on it would make the diff propose
        // moving every table.
        let current_schema = fetch_current_schema(&pool).await?;
        let scanned: Vec<(String, Option<String>)> = if self.schemas.is_empty() {
            live.unqualified_schema = Some(current_schema.clone());
            vec![(current_schema.clone(), None)]
        } else {
            self.schemas
                .iter()
                .map(|schema| (schema.clone(), Some(schema.clone())))
                .collect()
        };

        for (schema_name, qualifier) in &scanned {
            let tables = fetch_tables(&pool, schema_name).await?;
            let view_names = fetch_relation_names(&pool, schema_name, VIEWS_SQL).await?;
            let mut metadata = TableMetadata::fetch(&pool, schema_name).await?;

            for (table_name, rls) in tables {
                let (table, check_names) =
                    metadata.build_table(table_name, schema_name, qualifier.clone(), &mut live)?;
                if rls != RowLevelSecurity::default() {
                    live.row_level_security.insert(table.name.clone(), rls);
                }
                if !check_names.is_empty() {
                    live.check_constraint_names
                        .insert(table.name.clone(), check_names);
                }
                live.tables.insert(table.name.clone(), table);
            }
            for view_name in view_names {
                let view = metadata.build_view(view_name, qualifier.clone())?;
                live.views.insert(view.name.clone(), view);
            }
            load_policies(&pool, schema_name, qualifier, &mut live).await?;
            super::postgres_functions::load_functions(&pool, schema_name, qualifier, &mut live)
                .await?;
            super::postgres_triggers::load_triggers(&pool, schema_name, qualifier, None, &mut live)
                .await?;
        }
        if !self.target_functions.is_empty() {
            super::postgres_functions::probe_signatures(&pool, &self.target_functions, &mut live)
                .await;
        }

        let key = |table: &TableName| {
            let mut table = table.clone();
            if self.schemas.is_empty() && table.schema() == Some(current_schema.as_str()) {
                table.schema = None;
            }
            table
        };
        let mut external: Vec<(TableName, Vec<String>)> = self
            .external_tables
            .iter()
            .map(|(table, declared)| (key(table), declared.clone()))
            .collect();
        for fk in live.tables.values().flat_map(|table| &table.foreign_keys) {
            let referenced = &fk.referenced_table;
            if !live.tables.contains_key(referenced)
                && !live.views.contains_key(referenced)
                && !external.iter().any(|(table, _)| table == referenced)
            {
                external.push((referenced.clone(), Vec::new()));
            }
        }
        super::postgres_triggers::load_external_triggers(
            &pool,
            &external,
            &scanned,
            &current_schema,
            &mut live,
        )
        .await?;

        let target_triggers: Vec<_> = self
            .target_triggers
            .iter()
            .map(|(table, triggers)| (key(table), triggers.clone()))
            .collect();
        super::postgres_triggers::probe_conditions(
            &pool,
            &current_schema,
            &target_triggers,
            &mut live,
        )
        .await;

        for (table, expressions) in &self.target_policies {
            let Some(existing) = live
                .policies
                .get(table)
                .filter(|_| live.tables.contains_key(table))
            else {
                continue;
            };
            let stored: HashSet<&str> = existing
                .iter()
                .flat_map(|policy| [policy.using.as_deref(), policy.check.as_deref()])
                .flatten()
                .collect();
            let pending: Vec<&str> = expressions
                .iter()
                .map(String::as_str)
                .filter(|expr| !stored.contains(expr))
                .collect();
            if pending.is_empty() {
                continue;
            }
            let mut rewritten =
                rewrite_policy_expressions(&pool, &current_schema, table, &pending).await;
            if rewritten.len() < pending.len()
                && let Ok(rows) =
                    sqlx::query_as::<_, (String, String, Vec<String>)>(COMPACT_POLICY_SQL)
                        .persistent(false)
                        .bind(table.schema().unwrap_or(&current_schema))
                        .bind(&table.name)
                        .fetch_all(&pool)
                        .await
            {
                for expr in pending {
                    if rewritten.contains_key(expr) {
                        continue;
                    }
                    if let Some((original, _, _)) =
                        rows.iter().find(|(_, compact, text_columns)| {
                            crate::normalize::policy::same_policy_expression(
                                compact,
                                expr,
                                text_columns,
                            )
                        })
                    {
                        rewritten.insert(expr.to_string(), original.clone());
                    }
                }
            }
            if !rewritten.is_empty() {
                live.policy_expressions.insert(table.clone(), rewritten);
            }
        }

        // Enum declarations use the connection's current schema even when all
        // managed tables live in other schemas.
        load_enums(&pool, &current_schema, &mut live).await?;
        if !self.schemas.is_empty() && !self.schemas.contains(&current_schema) {
            let used_types: HashSet<&str> = live
                .tables
                .values()
                .chain(live.views.values())
                .flat_map(|table| &table.columns)
                .map(|column| {
                    column
                        .col_type
                        .strip_suffix("[]")
                        .unwrap_or(&column.col_type)
                })
                .collect();
            live.enums.retain(|name, _| {
                self.target_enums.contains(name) || used_types.contains(name.as_str())
            });
        }
        for (schema_name, _) in &scanned {
            load_composite_types(&pool, schema_name, &mut live).await?;
        }
        load_extensions(&pool, &mut live).await?;
        super::postgres_jobs::load_jobs(&pool, &mut live).await?;
        if !self.schemas.is_empty() {
            load_schemas(&pool, &mut live).await?;
        }
        if !self.roles.is_empty() {
            super::postgres_privileges::load_privileges(
                &pool,
                &scanned,
                &current_schema,
                &self.roles,
                &mut live,
            )
            .await?;
        }

        if let Some(target) = reset {
            self.exclude_unmanaged_tables(&mut live, target)?;
            let namespaces: Vec<_> = scanned.iter().map(|(name, _)| name.as_str()).collect();
            let inbound = sqlx::query_as::<_, (String, String, String, String)>(
                "SELECT cn.nspname, c.relname, pn.nspname, p.relname \
                 FROM pg_constraint fk \
                 JOIN pg_class c ON c.oid = fk.conrelid \
                 JOIN pg_namespace cn ON cn.oid = c.relnamespace \
                 JOIN pg_class p ON p.oid = fk.confrelid \
                 JOIN pg_namespace pn ON pn.oid = p.relnamespace \
                 WHERE fk.contype = 'f' AND pn.nspname = ANY($1::text[]) \
                   AND NOT (cn.nspname = ANY($1::text[]))",
            )
            .bind(&namespaces)
            .fetch_all(&pool)
            .await?;
            for (child_schema, child, parent_schema, parent) in inbound {
                let qualifier = (!self.schemas.is_empty()).then_some(parent_schema);
                super::check_inbound_reference(
                    &live,
                    &TableName::qualified(child_schema, child),
                    &TableName::with_schema(qualifier, parent),
                )?;
            }
        }
        Ok(live)
    }
}

/// Catalog rows for every table of the inspected schema, grouped by table name.
///
/// Metadata is pulled with one query per kind and grouped in memory: querying
/// per table would cost five extra round-trips for every table in the schema on
/// each `db pull`/`db push`.
struct TableMetadata {
    columns: HashMap<String, Vec<PgRow>>,
    primary_keys: HashMap<String, Vec<PgRow>>,
    indexes: HashMap<String, Vec<PgRow>>,
    checks: HashMap<String, Vec<PgRow>>,
    foreign_keys: HashMap<String, Vec<PgRow>>,
}

impl TableMetadata {
    async fn fetch(pool: &PgPool, schema_name: &str) -> Result<Self> {
        Ok(Self {
            columns: fetch_grouped(pool, schema_name, COLUMNS_SQL, "column metadata").await?,
            primary_keys: fetch_grouped(
                pool,
                schema_name,
                PRIMARY_KEYS_SQL,
                "primary key metadata",
            )
            .await?,
            indexes: fetch_grouped(pool, schema_name, INDEXES_SQL, "index metadata").await?,
            checks: fetch_grouped(pool, schema_name, CHECKS_SQL, "CHECK constraints").await?,
            foreign_keys: fetch_grouped(
                pool,
                schema_name,
                FOREIGN_KEYS_SQL,
                "foreign key metadata",
            )
            .await?,
        })
    }

    /// Build a table snapshot, with the database names of its table-level
    /// CHECK constraints keyed on their comparison form.
    fn build_table(
        &mut self,
        table_name: String,
        schema_name: &str,
        schema: Option<String>,
        live: &mut LiveSchema,
    ) -> Result<(LiveTable, HashMap<String, String>)> {
        let mut columns = build_columns(&take_rows(&mut self.columns, &table_name), &table_name)?;
        let primary_key =
            build_primary_key(&take_rows(&mut self.primary_keys, &table_name), &table_name)?;
        let index_rows = take_rows(&mut self.indexes, &table_name);
        let name = TableName::with_schema(schema.clone(), table_name.as_str());
        let mut unique_constraints = HashMap::new();
        for row in &index_rows {
            let constraint: Option<String> = read_column(row, "unique_constraint", || {
                format!("unique constraint metadata for table {name}")
            })?;
            if let Some(constraint) = constraint {
                let index: String = read_column(row, "index_name", || {
                    format!("index metadata for table {name}")
                })?;
                unique_constraints.insert(index, constraint);
            }
        }
        if !unique_constraints.is_empty() {
            live.unique_constraint_names
                .insert(name.clone(), unique_constraints);
        }
        let indexes = group_pg_indexes(index_rows);
        let (check_constraints, check_names) = apply_check_constraints(
            &mut columns,
            &take_rows(&mut self.checks, &table_name),
            &table_name,
        )?;
        let foreign_keys = group_pg_foreign_keys(
            take_rows(&mut self.foreign_keys, &table_name),
            schema_name,
            schema.is_some(),
        );

        let table = LiveTable {
            name,
            columns,
            primary_key,
            indexes,
            check_constraints,
            foreign_keys,
        };
        Ok((table, check_names))
    }

    /// Build the column-only snapshot of a view.
    ///
    /// [`COLUMNS_SQL`] reports view columns alongside table columns, so the
    /// same grouped rows serve both; everything else a
    /// [`LiveTable`] carries is storage a view does not have.
    fn build_view(&mut self, view_name: String, schema: Option<String>) -> Result<LiveTable> {
        let mut columns = build_columns(&take_rows(&mut self.columns, &view_name), &view_name)?;
        for column in &mut columns {
            column.default_value = None;
            column.generated_expr = None;
            column.computed_kind = None;
            column.check_expr = None;
            column.auto_increment = false;
        }

        Ok(LiveTable {
            name: TableName::with_schema(schema, view_name),
            columns,
            primary_key: Vec::new(),
            indexes: Vec::new(),
            check_constraints: Vec::new(),
            foreign_keys: Vec::new(),
        })
    }
}

fn take_rows(grouped: &mut HashMap<String, Vec<PgRow>>, table_name: &str) -> Vec<PgRow> {
    grouped.remove(table_name).unwrap_or_default()
}

async fn load_schemas(pool: &PgPool, live: &mut LiveSchema) -> Result<()> {
    let rows = pg_query(SCHEMAS_SQL)
        .fetch_all(pool)
        .await
        .map_err(|e| MigrationError::Database(format!("failed to list PostgreSQL schemas: {e}")))?;

    for row in &rows {
        let name: String = read_column(row, "nspname", || "schema name".to_string())?;
        live.schemas.insert(name);
    }
    Ok(())
}

/// The schema unqualified names resolve to.
///
/// `current_schema()` is NULL when the role cannot use any schema on its
/// `search_path`. Unqualified statements then find nothing, and a
/// `DROP … IF EXISTS` would report success while the object stays, so that is
/// an error rather than a guess at `public`.
async fn fetch_current_schema(pool: &PgPool) -> Result<String> {
    let row = pg_query(
        "SELECT current_schema() AS schema_name, current_user::text AS role_name, \
                current_setting('search_path') AS search_path",
    )
    .fetch_one(pool)
    .await
    .map_err(|e| {
        MigrationError::Database(format!("failed to resolve current PostgreSQL schema: {e}"))
    })?;
    let schema_name: Option<String> = read_column(&row, "schema_name", || {
        "current PostgreSQL schema name".to_string()
    })?;
    if let Some(schema_name) = schema_name {
        return Ok(schema_name);
    }
    let role: String = read_column(&row, "role_name", || "current role".to_string())?;
    let search_path: String = read_column(&row, "search_path", || "search_path".to_string())?;
    Err(MigrationError::Database(format!(
        "role \"{role}\" cannot use any schema on its search_path ({search_path}): \
         grant it USAGE on the schema it manages (GRANT USAGE ON SCHEMA public TO \"{role}\") \
         or set its search_path to one it can use"
    )))
}

/// The tables of one schema, with their row-level security.
async fn fetch_tables(pool: &PgPool, schema_name: &str) -> Result<Vec<(String, RowLevelSecurity)>> {
    let rows = pg_query(TABLES_SQL)
        .bind(schema_name)
        .fetch_all(pool)
        .await
        .map_err(|e| {
            MigrationError::Database(format!(
                "failed to list tables in PostgreSQL schema \"{schema_name}\": {e}"
            ))
        })?;

    rows.iter()
        .map(|row| {
            let context = || format!("table metadata in PostgreSQL schema \"{schema_name}\"");
            let name: String = read_column(row, "table_name", context)?;
            let enabled: bool = read_column(row, "row_security", context)?;
            let force: bool = read_column(row, "force_row_security", context)?;
            Ok((name, RowLevelSecurity { enabled, force }))
        })
        .collect()
}

/// Read the policies of one schema's tables into [`LiveSchema::policies`].
async fn load_policies(
    pool: &PgPool,
    schema_name: &str,
    qualifier: &Option<String>,
    live: &mut LiveSchema,
) -> Result<()> {
    let rows = pg_query(POLICIES_SQL)
        .bind(schema_name)
        .fetch_all(pool)
        .await
        .map_err(|e| {
            MigrationError::Database(format!(
                "failed to list policies in PostgreSQL schema \"{schema_name}\": {e}"
            ))
        })?;

    for row in &rows {
        let context = || format!("policy metadata in PostgreSQL schema \"{schema_name}\"");
        let table_name: String = read_column(row, "table_name", context)?;
        let name: String = read_column(row, "name", context)?;
        let command: String = read_column(row, "command", context)?;
        let permissive: bool = read_column(row, "permissive", context)?;
        let roles: Vec<String> = read_column(row, "roles", context)?;
        let using: Option<String> = read_column(row, "using_expr", context)?;
        let check: Option<String> = read_column(row, "check_expr", context)?;
        let command = match command.as_str() {
            "r" => PolicyCommand::Select,
            "a" => PolicyCommand::Insert,
            "w" => PolicyCommand::Update,
            "d" => PolicyCommand::Delete,
            _ => PolicyCommand::All,
        };
        let table = TableName::with_schema(qualifier.clone(), table_name.as_str());
        live.policies.entry(table).or_default().push(PolicyIr {
            name,
            kind: if permissive {
                PolicyKind::Permissive
            } else {
                PolicyKind::Restrictive
            },
            command,
            roles: PolicyIr::canonical_roles(roles),
            using,
            check,
        });
    }
    Ok(())
}

/// The declared policy expressions of `table` as PostgreSQL stores them, by
/// declared text.
///
/// Each expression becomes the `USING` of a policy on a temporary copy of the
/// table, named like it so that references to the table resolve the same way,
/// and `pg_get_expr` prints it back; the transaction is rolled back. An
/// expression PostgreSQL rejects there, or every expression when the
/// connection may not create a temporary table (a read-only one), is left out.
async fn rewrite_policy_expressions(
    pool: &PgPool,
    current_schema: &str,
    table: &TableName,
    expressions: &[&str],
) -> HashMap<String, String> {
    let mut rewritten = HashMap::new();
    let Ok(mut tx) = pool.begin().await else {
        return rewritten;
    };
    if !matches!(
        sqlx::query_scalar::<_, String>("SHOW transaction_read_only")
            .persistent(false)
            .fetch_one(&mut *tx)
            .await
            .as_deref(),
        Ok("off")
    ) {
        return rewritten;
    }
    let source = nautilus_core::ident::quote_table_name(
        &TableName::qualified(
            table.schema().unwrap_or(current_schema),
            table.name.as_str(),
        ),
        '"',
    );
    let copy = nautilus_core::ident::quote_ident(&table.name, '"');
    let create_copy = format!("CREATE TEMP TABLE {copy} (LIKE {source})");
    // The table names are quoted, and the probe runs only the expressions the
    // schema itself declares, one prepared statement at a time.
    if sqlx::query(sqlx::AssertSqlSafe(create_copy))
        .persistent(false)
        .execute(&mut *tx)
        .await
        .is_err()
    {
        return rewritten;
    }

    for expr in expressions {
        if pg_query("SAVEPOINT nautilus_probe")
            .execute(&mut *tx)
            .await
            .is_err()
        {
            break;
        }
        let create_policy =
            format!("CREATE POLICY nautilus_probe ON pg_temp.{copy} USING ({expr})");
        if sqlx::query(sqlx::AssertSqlSafe(create_policy))
            .persistent(false)
            .execute(&mut *tx)
            .await
            .is_ok()
            && let Ok(Some(text)) = sqlx::query_scalar::<_, String>(PROBE_POLICY_SQL)
                .persistent(false)
                .bind(&table.name)
                .fetch_optional(&mut *tx)
                .await
        {
            rewritten.insert((*expr).to_string(), text);
        }
        if pg_query("ROLLBACK TO SAVEPOINT nautilus_probe")
            .execute(&mut *tx)
            .await
            .is_err()
        {
            break;
        }
    }
    let _ = tx.rollback().await;
    rewritten
}

async fn fetch_relation_names(
    pool: &PgPool,
    schema_name: &str,
    sql: &'static str,
) -> Result<Vec<String>> {
    let rows = pg_query(sql)
        .bind(schema_name)
        .fetch_all(pool)
        .await
        .map_err(|e| {
            MigrationError::Database(format!(
                "failed to list tables in PostgreSQL schema \"{schema_name}\": {e}"
            ))
        })?;

    rows.iter()
        .map(|row| {
            read_column(row, "table_name", || {
                format!("table metadata in PostgreSQL schema \"{schema_name}\"")
            })
        })
        .collect()
}

async fn fetch_grouped(
    pool: &PgPool,
    schema_name: &str,
    sql: &'static str,
    metadata_label: &str,
) -> Result<HashMap<String, Vec<PgRow>>> {
    let rows = pg_query(sql)
        .bind(schema_name)
        .fetch_all(pool)
        .await
        .map_err(|e| {
            MigrationError::Database(format!(
                "failed to fetch {metadata_label} in PostgreSQL schema \"{schema_name}\": {e}"
            ))
        })?;
    split_pg_rows_by_table(rows, metadata_label, schema_name)
}

fn build_columns(rows: &[PgRow], table_name: &str) -> Result<Vec<LiveColumn>> {
    let mut columns = Vec::with_capacity(rows.len());
    for row in rows {
        let col_name: String = read_column(row, "column_name", || {
            format!("column_name while inspecting table \"{table_name}\"")
        })?;
        let describe =
            |what: &str| format!("{what} for column \"{col_name}\" in table \"{table_name}\"");

        let udt_name: String = read_column(row, "udt_name", || describe("udt_name"))?;
        let is_nullable: String = read_column(row, "is_nullable", || describe("nullability"))?;
        let formatted_type: String =
            read_column(row, "formatted_type", || describe("formatted_type"))?;
        let column_default: Option<String> =
            read_column(row, "column_default", || describe("default value"))?;
        let owns_sequence_default: bool =
            read_column(row, "owns_sequence_default", || describe("owned sequence"))?;
        let character_maximum_length: Option<i32> =
            read_column(row, "character_maximum_length", || {
                describe("character_maximum_length")
            })?;
        let numeric_precision: Option<i32> =
            read_column(row, "numeric_precision", || describe("numeric_precision"))?;
        let numeric_scale: Option<i32> =
            read_column(row, "numeric_scale", || describe("numeric_scale"))?;
        let generation_expression: Option<String> =
            read_column(row, "generation_expression", || {
                describe("generation_expression")
            })?;

        let generated_expr = generation_expression.filter(|expr| !expr.is_empty());

        columns.push(LiveColumn {
            name: col_name,
            col_type: normalize_pg_type(
                &udt_name,
                numeric_precision,
                numeric_scale,
                character_maximum_length,
                Some(&formatted_type),
            ),
            nullable: is_nullable.eq_ignore_ascii_case("YES"),
            default_value: column_default.map(|default| normalize_pg_default(&default)),
            computed_kind: generated_expr.as_ref().map(|_| ComputedKind::Stored),
            generated_expr,
            check_expr: None,
            auto_increment: owns_sequence_default,
            self_updating: false,
        });
    }
    Ok(columns)
}

fn build_primary_key(rows: &[PgRow], table_name: &str) -> Result<Vec<String>> {
    rows.iter()
        .map(|row| {
            read_column(row, "column_name", || {
                format!("primary key metadata for table \"{table_name}\"")
            })
        })
        .collect()
}

/// Split CHECK constraints into per-column and table-level expressions, moving
/// the per-column ones onto their [`LiveColumn`].
///
/// A constraint is attributed to a column when its name follows the
/// name emitted by `db push` for an existing column. Everything else stays
/// a table-level constraint, keyed on its comparison form.
fn apply_check_constraints(
    columns: &mut [LiveColumn],
    rows: &[PgRow],
    table_name: &str,
) -> Result<(Vec<String>, HashMap<String, String>)> {
    let column_names: HashMap<String, &str> = columns
        .iter()
        .map(|column| {
            (
                column_check_constraint_name(DatabaseProvider::Postgres, table_name, &column.name),
                column.name.as_str(),
            )
        })
        .collect();

    let mut table_checks = Vec::new();
    let mut table_check_names = HashMap::new();
    let mut column_checks: HashMap<String, String> = HashMap::new();
    for row in rows {
        let con_name: String = read_column(row, "constraint_name", || {
            format!("CHECK constraint name for table \"{table_name}\"")
        })?;
        let constraint_def: String = read_column(row, "constraint_def", || {
            format!("CHECK constraint definition \"{con_name}\" on table \"{table_name}\"")
        })?;

        let expr = normalize_pg_check_expr(&constraint_def);
        match column_names.get(&con_name) {
            Some(column) => {
                column_checks.insert(column.to_string(), expr);
            }
            None => {
                table_check_names.insert(normalize_check_expr(&expr), con_name);
                table_checks.push(expr);
            }
        }
    }

    for column in columns {
        if let Some(expr) = column_checks.get(&column.name) {
            column.check_expr = Some(expr.clone());
        }
    }

    Ok((table_checks, table_check_names))
}

async fn load_enums(pool: &PgPool, schema_name: &str, live: &mut LiveSchema) -> Result<()> {
    let rows = pg_query(ENUMS_SQL)
        .bind(schema_name)
        .fetch_all(pool)
        .await
        .map_err(|e| {
            MigrationError::Database(format!(
                "failed to fetch enum types in PostgreSQL schema \"{schema_name}\": {e}"
            ))
        })?;

    for row in &rows {
        let enum_name: String = read_column(row, "enum_name", || {
            format!("enum type name in schema \"{schema_name}\"")
        })?;
        let variant: String = read_column(row, "variant", || {
            format!("enum variant for type \"{enum_name}\" in schema \"{schema_name}\"")
        })?;
        live.enums.entry(enum_name).or_default().push(variant);
    }
    Ok(())
}

async fn load_composite_types(
    pool: &PgPool,
    schema_name: &str,
    live: &mut LiveSchema,
) -> Result<()> {
    let rows = pg_query(COMPOSITE_TYPES_SQL)
        .bind(schema_name)
        .fetch_all(pool)
        .await
        .map_err(|e| {
            MigrationError::Database(format!(
                "failed to fetch composite types in PostgreSQL schema \"{schema_name}\": {e}"
            ))
        })?;

    for row in &rows {
        let composite_name: String = read_column(row, "composite_name", || {
            format!("composite type name in schema \"{schema_name}\"")
        })?;
        let field_name: String = read_column(row, "field_name", || {
            format!(
                "field name for composite type \"{composite_name}\" in schema \"{schema_name}\""
            )
        })?;
        let field_type: String = read_column(row, "field_type", || {
            format!("field type for \"{composite_name}.{field_name}\" in schema \"{schema_name}\"")
        })?;

        live.composite_types
            .entry(composite_name.clone())
            .or_insert_with(|| LiveCompositeType {
                name: composite_name,
                fields: Vec::new(),
            })
            .fields
            .push(LiveCompositeField {
                name: field_name,
                col_type: normalize_pg_composite_field_type(&field_type),
            });
    }
    Ok(())
}

async fn load_extensions(pool: &PgPool, live: &mut LiveSchema) -> Result<()> {
    let rows = pg_query(EXTENSIONS_SQL)
        .fetch_all(pool)
        .await
        .map_err(|e| {
            MigrationError::Database(format!("failed to fetch installed extensions: {e}"))
        })?;

    for row in &rows {
        let name: String = read_column(row, "extname", || "extension name".to_string())?;
        let version: String = read_column(row, "extversion", || {
            format!("version for extension \"{name}\"")
        })?;
        let schema: String = read_column(row, "extschema", || {
            format!("schema for extension \"{name}\"")
        })?;
        live.extensions.insert(
            name.to_lowercase(),
            crate::live::LiveExtension { version, schema },
        );
    }
    Ok(())
}

pub(super) fn read_column<'r, T>(
    row: &'r PgRow,
    column: &str,
    describe: impl FnOnce() -> String,
) -> Result<T>
where
    T: sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres>,
{
    use sqlx::Row as _;

    row.try_get::<T, _>(column)
        .map_err(|e| MigrationError::Database(format!("failed to read {}: {e}", describe())))
}

fn split_pg_rows_by_table(
    rows: Vec<sqlx::postgres::PgRow>,
    metadata_label: &str,
    schema_name: &str,
) -> Result<HashMap<String, Vec<sqlx::postgres::PgRow>>> {
    use sqlx::Row as _;

    let mut grouped: HashMap<String, Vec<sqlx::postgres::PgRow>> = HashMap::new();
    for row in rows {
        let table_name: String = row.try_get("table_name").map_err(|e| {
            MigrationError::Database(format!(
                "failed to read table_name while grouping PostgreSQL {metadata_label} in schema \"{schema_name}\": {e}"
            ))
        })?;
        grouped.entry(table_name).or_default().push(row);
    }
    Ok(grouped)
}

pub(super) fn pg_query(
    sql: &'static str,
) -> sqlx::query::Query<'static, sqlx::Postgres, sqlx::postgres::PgArguments> {
    // PgBouncer transaction pooling and similar proxies can reject named
    // prepared statements. `persistent(false)` keeps these metadata queries on
    // unnamed statements while still letting us bind parameters safely.
    sqlx::query::<sqlx::Postgres>(sql).persistent(false)
}

fn postgres_connect_options(url: &str) -> Result<sqlx::postgres::PgConnectOptions> {
    use std::str::FromStr;

    // `db pull`/`db push` introspection is often run through PgBouncer or other
    // transaction-pooling proxies where persistent named prepared statements are
    // not safe. Disabling the statement cache plus non-persistent queries keeps
    // introspection portable.
    sqlx::postgres::PgConnectOptions::from_str(url)
        .map(|options| options.statement_cache_capacity(0))
        .map_err(|e| MigrationError::Database(format!("Invalid PostgreSQL URL: {e}")))
}

#[cfg(test)]
mod tests {
    use super::pg_query;

    #[test]
    fn pg_introspection_queries_are_non_persistent() {
        assert!(!sqlx::Execute::persistent(&pg_query("SELECT 1")));
    }
}
