//! The privileges of the datasource's `roles` on the inspected tables, their
//! columns, the sequences of their autoincrement columns, and their schemas.

use std::collections::{BTreeMap, BTreeSet};

use sqlx::PgPool;
use sqlx::postgres::PgRow;

use super::postgres::{pg_query, read_column};
use crate::error::{MigrationError, Result};
use crate::live::LiveSchema;
use crate::privileges::{
    DefaultPrivileges, LivePrivileges, PgPrivilege, RolePrivileges, TablePrivileges,
};
use nautilus_core::TableName;

/// The roles of a list that do not exist; `public` always does.
const MISSING_ROLES_SQL: &str = "SELECT r AS role \
     FROM unnest($1::text[]) AS r \
     WHERE r <> 'public' AND NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = r)";

const MAINTAIN_SQL: &str =
    "SELECT current_setting('server_version_num')::int >= 170000 AS maintain";

/// The tables of one schema that one of the given roles owns.
const OWNED_TABLES_SQL: &str = "SELECT c.relname::text AS table_name, \
            pg_get_userbyid(c.relowner)::text AS owner \
     FROM pg_class c \
     JOIN pg_namespace n ON n.oid = c.relnamespace \
     WHERE n.nspname = $1 \
       AND c.relkind IN ('r', 'p') \
       AND c.relname !~ '^_nautilus_' \
       AND pg_get_userbyid(c.relowner) = ANY($2::text[]) \
     ORDER BY c.relname";

/// One row per role and table privilege, `public` for the `0` that stands for
/// every role.
const TABLE_PRIVILEGES_SQL: &str = "SELECT c.relname::text AS table_name, \
            CASE WHEN a.grantee = 0 THEN 'public' ELSE pg_get_userbyid(a.grantee)::text END AS role, \
            a.privilege_type AS privilege, \
            a.is_grantable AS grantable \
     FROM pg_class c \
     JOIN pg_namespace n ON n.oid = c.relnamespace \
     CROSS JOIN LATERAL aclexplode(c.relacl) AS a \
     WHERE n.nspname = $1 \
       AND c.relkind IN ('r', 'p') \
       AND c.relname !~ '^_nautilus_'";

const COLUMN_PRIVILEGES_SQL: &str = "SELECT c.relname::text AS table_name, \
            att.attname::text AS column_name, \
            CASE WHEN a.grantee = 0 THEN 'public' ELSE pg_get_userbyid(a.grantee)::text END AS role, \
            a.privilege_type AS privilege, \
            a.is_grantable AS grantable \
     FROM pg_attribute att \
     JOIN pg_class c ON c.oid = att.attrelid \
     JOIN pg_namespace n ON n.oid = c.relnamespace \
     CROSS JOIN LATERAL aclexplode(att.attacl) AS a \
     WHERE n.nspname = $1 \
       AND c.relkind IN ('r', 'p') \
       AND c.relname !~ '^_nautilus_' \
       AND att.attnum > 0 \
       AND NOT att.attisdropped";

/// The sequences owned by a column (`SERIAL` or identity), one row per role
/// and privilege, or one row with no role for a sequence nobody was granted.
const SEQUENCE_PRIVILEGES_SQL: &str = "SELECT c.relname::text AS table_name, \
            att.attname::text AS column_name, \
            s.relname::text AS sequence_name, \
            CASE WHEN a.grantee IS NULL THEN NULL \
                 WHEN a.grantee = 0 THEN 'public' \
                 ELSE pg_get_userbyid(a.grantee)::text END AS role, \
            a.privilege_type AS privilege, \
            COALESCE(a.is_grantable, false) AS grantable \
     FROM pg_depend d \
     JOIN pg_class s ON s.oid = d.objid AND s.relkind = 'S' \
     JOIN pg_class c ON c.oid = d.refobjid \
     JOIN pg_namespace n ON n.oid = c.relnamespace \
     JOIN pg_attribute att ON att.attrelid = c.oid AND att.attnum = d.refobjsubid \
     LEFT JOIN LATERAL aclexplode(s.relacl) AS a ON true \
     WHERE d.classid = 'pg_class'::regclass \
       AND d.refclassid = 'pg_class'::regclass \
       AND d.deptype IN ('a', 'i') \
       AND n.nspname = $1 \
       AND c.relkind IN ('r', 'p') \
       AND c.relname !~ '^_nautilus_'";

/// The roles that may use each schema: directly, through a role they belong
/// to, or through `PUBLIC`.
const SCHEMA_USAGE_SQL: &str = "SELECT n.nspname::text AS schema_name, r.role AS role \
     FROM pg_namespace n \
     CROSS JOIN unnest($2::text[]) AS r(role) \
     WHERE n.nspname = ANY($1::text[]) \
       AND CASE WHEN r.role = 'public' \
                THEN EXISTS (SELECT 1 \
                             FROM aclexplode(COALESCE(n.nspacl, acldefault('n', n.nspowner))) AS a \
                             WHERE a.grantee = 0 AND a.privilege_type = 'USAGE') \
                ELSE has_schema_privilege(r.role, n.oid, 'USAGE') END";

/// What `ALTER DEFAULT PRIVILEGES` gives on the tables, sequences and
/// functions the connection's role creates in each of the given schemas, one
/// row per role and privilege, grouped by schema and kind of object.
const DEFAULT_PRIVILEGES_SQL: &str = "SELECT n.nspname::text AS schema_name, \
            CASE d.defaclobjtype WHEN 'r' THEN 'TABLES' WHEN 'S' THEN 'SEQUENCES' \
                 ELSE 'FUNCTIONS' END AS objects, \
            CASE WHEN a.grantee = 0 THEN 'public' ELSE pg_get_userbyid(a.grantee)::text END AS role, \
            a.privilege_type AS privilege \
     FROM pg_default_acl d \
     JOIN pg_namespace n ON n.oid = d.defaclnamespace \
     CROSS JOIN LATERAL aclexplode(d.defaclacl) AS a \
     WHERE d.defaclrole = (SELECT oid FROM pg_roles WHERE rolname = current_user) \
       AND d.defaclobjtype IN ('r', 'S', 'f') \
       AND n.nspname = ANY($1::text[]) \
     ORDER BY 1, 2, 3, 4";

/// Read what `roles` hold on the tables of the inspected schemas into
/// [`LiveSchema::privileges`].
///
/// Fails when a role does not exist, or owns one of the tables: an owner's
/// privileges are implicit, and revoking them would lock it out of its table.
pub(super) async fn load_privileges(
    pool: &PgPool,
    scanned: &[(String, Option<String>)],
    default_schema: &str,
    roles: &[String],
    live: &mut LiveSchema,
) -> Result<()> {
    let missing: Vec<String> = fetch(pool, MISSING_ROLES_SQL, None, Some(roles), "roles")
        .await?
        .iter()
        .map(|row| read_column(row, "role", || "role name".to_string()))
        .collect::<Result<_>>()?;
    if !missing.is_empty() {
        return Err(MigrationError::ValidationError(format!(
            "The datasource's roles list {} that the database does not have; create {} first",
            quoted_list(&missing),
            if missing.len() == 1 { "it" } else { "them" }
        )));
    }

    let row = pg_query(MAINTAIN_SQL).fetch_one(pool).await.map_err(|e| {
        MigrationError::Database(format!("failed to read the PostgreSQL version: {e}"))
    })?;
    let mut privileges = LivePrivileges {
        roles: roles.to_vec(),
        maintain: read_column(&row, "maintain", || "the PostgreSQL version".to_string())?,
        default_schema: default_schema.to_string(),
        ..LivePrivileges::default()
    };

    for (schema_name, qualifier) in scanned {
        let table = |name: String| TableName::with_schema(qualifier.clone(), name);
        for name in live
            .tables
            .keys()
            .filter(|name| name.schema() == qualifier.as_deref())
        {
            privileges
                .tables
                .insert(name.clone(), TablePrivileges::default());
        }

        let owned = fetch(
            pool,
            OWNED_TABLES_SQL,
            Some(schema_name),
            Some(roles),
            "table owners",
        )
        .await?;
        if let Some(row) = owned.first() {
            let context = || format!("table owners in PostgreSQL schema \"{schema_name}\"");
            let name: String = read_column(row, "table_name", context)?;
            let owner: String = read_column(row, "owner", context)?;
            return Err(MigrationError::ValidationError(format!(
                "Role \"{owner}\" owns table {}, so the datasource's roles cannot list it: an \
                 owner's privileges are implicit, and revoking them would lock it out of its \
                 own table",
                table(name)
            )));
        }

        for row in &fetch(
            pool,
            TABLE_PRIVILEGES_SQL,
            Some(schema_name),
            None,
            "table privileges",
        )
        .await?
        {
            let Some((role, privilege, grantable)) = acl_entry(row, roles, schema_name)? else {
                continue;
            };
            let name: String = read_column(row, "table_name", || "table privileges".to_string())?;
            let entry = privileges.tables.entry(table(name)).or_default();
            add(entry.table.entry(role).or_default(), privilege, grantable);
        }

        for row in &fetch(
            pool,
            COLUMN_PRIVILEGES_SQL,
            Some(schema_name),
            None,
            "column privileges",
        )
        .await?
        {
            let Some((role, privilege, grantable)) = acl_entry(row, roles, schema_name)? else {
                continue;
            };
            let context = || "column privileges".to_string();
            let name: String = read_column(row, "table_name", context)?;
            let column: String = read_column(row, "column_name", context)?;
            let entry = privileges.tables.entry(table(name)).or_default();
            add(
                entry
                    .columns
                    .entry(column)
                    .or_default()
                    .entry(role)
                    .or_default(),
                privilege,
                grantable,
            );
        }

        let sequences = fetch(
            pool,
            SEQUENCE_PRIVILEGES_SQL,
            Some(schema_name),
            None,
            "sequence privileges",
        )
        .await?;
        for row in &sequences {
            let context = || "sequence privileges".to_string();
            let name: String = read_column(row, "table_name", context)?;
            let column: String = read_column(row, "column_name", context)?;
            let sequence_name: String = read_column(row, "sequence_name", context)?;
            let entry = privileges.tables.entry(table(name)).or_default();
            let sequence = entry.sequences.entry(column).or_default();
            sequence.name = sequence_name;
            if let Some((role, privilege, grantable)) = acl_entry(row, roles, schema_name)? {
                add(
                    sequence.roles.entry(role).or_default(),
                    privilege,
                    grantable,
                );
            }
        }
    }

    let schemas: Vec<String> = scanned.iter().map(|(name, _)| name.clone()).collect();
    let rows = pg_query(SCHEMA_USAGE_SQL)
        .bind(&schemas)
        .bind(roles)
        .fetch_all(pool)
        .await
        .map_err(|e| MigrationError::Database(format!("failed to read schema privileges: {e}")))?;
    for row in &rows {
        let context = || "schema privileges".to_string();
        let schema: String = read_column(row, "schema_name", context)?;
        let role: String = read_column(row, "role", context)?;
        privileges
            .schema_usage
            .entry(schema)
            .or_default()
            .insert(role);
    }

    let rows = pg_query(DEFAULT_PRIVILEGES_SQL)
        .bind(&schemas)
        .fetch_all(pool)
        .await
        .map_err(|e| MigrationError::Database(format!("failed to read default privileges: {e}")))?;
    for row in &rows {
        let context = || "default privileges".to_string();
        let role: String = read_column(row, "role", context)?;
        if !roles.contains(&role) {
            continue;
        }
        let schema: String = read_column(row, "schema_name", context)?;
        let objects: String = read_column(row, "objects", context)?;
        let privilege: String = read_column(row, "privilege", context)?;
        if !live
            .default_privileges
            .last()
            .is_some_and(|last| last.schema == schema && last.objects == objects)
        {
            live.default_privileges.push(DefaultPrivileges {
                schema,
                objects,
                roles: BTreeMap::new(),
            });
        }
        if let Some(last) = live.default_privileges.last_mut() {
            last.roles.entry(role).or_default().insert(privilege);
        }
    }

    for table in privileges.tables.values_mut() {
        *table = std::mem::take(table).normalized();
    }
    live.privileges = Some(privileges);
    Ok(())
}

/// Run `sql` with the schema name, then the roles, as its parameters.
async fn fetch(
    pool: &PgPool,
    sql: &'static str,
    schema_name: Option<&str>,
    roles: Option<&[String]>,
    label: &str,
) -> Result<Vec<PgRow>> {
    let mut query = pg_query(sql);
    if let Some(schema_name) = schema_name {
        query = query.bind(schema_name);
    }
    if let Some(roles) = roles {
        query = query.bind(roles);
    }
    query.fetch_all(pool).await.map_err(|e| {
        MigrationError::Database(match schema_name {
            Some(schema_name) => {
                format!("failed to read {label} in PostgreSQL schema \"{schema_name}\": {e}")
            }
            None => format!("failed to read {label}: {e}"),
        })
    })
}

/// The role, privilege and grant option of an ACL row, when the role is one
/// of `roles`.
fn acl_entry(
    row: &PgRow,
    roles: &[String],
    schema_name: &str,
) -> Result<Option<(String, PgPrivilege, bool)>> {
    let context = || format!("privileges in PostgreSQL schema \"{schema_name}\"");
    let role: Option<String> = read_column(row, "role", context)?;
    let Some(role) = role.filter(|role| roles.contains(role)) else {
        return Ok(None);
    };
    let privilege: String = read_column(row, "privilege", context)?;
    let grantable: bool = read_column(row, "grantable", context)?;
    Ok(PgPrivilege::from_sql_keyword(&privilege).map(|privilege| (role, privilege, grantable)))
}

fn add(entry: &mut RolePrivileges, privilege: PgPrivilege, grantable: bool) {
    entry.granted.insert(privilege);
    if grantable {
        entry.grantable.insert(privilege);
    }
}

fn quoted_list(names: &[String]) -> String {
    let quoted: BTreeSet<String> = names.iter().map(|name| format!("\"{name}\"")).collect();
    quoted.into_iter().collect::<Vec<_>>().join(", ")
}
