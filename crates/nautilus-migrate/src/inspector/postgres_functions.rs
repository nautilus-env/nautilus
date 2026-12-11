//! PostgreSQL functions and procedures: the routines of the inspected schemas,
//! and the declared signatures as PostgreSQL spells them.

use sqlx::PgPool;
use sqlx::postgres::PgRow;

use super::postgres::{pg_query, read_column};
use crate::error::{MigrationError, Result};
use crate::functions::{
    LiveFunction, LiveFunctionArg, ProbedSignature, RoutineDefault, RoutineRef, parse_config,
    probe_sql, signature_key,
};
use crate::live::LiveSchema;
use nautilus_core::TableName;
use nautilus_schema::ir::{FunctionIr, RoutineKind, Security, Volatility};

/// The columns both the inspection and the probe read from `pg_proc p`.
macro_rules! routine_columns {
    () => {
        "p.proname::text AS name, \
         p.prokind::text AS kind, \
         ARRAY(SELECT coalesce(p.proargnames[i + 1], '') \
               FROM generate_series(0, p.pronargs - 1) AS i ORDER BY i)::text[] AS arg_names, \
         ARRAY(SELECT format_type(p.proargtypes[i], NULL) \
               FROM generate_series(0, p.pronargs - 1) AS i ORDER BY i)::text[] AS arg_types, \
         ARRAY(SELECT pg_get_function_arg_default(p.oid, i) \
               FROM generate_series(1, p.pronargs) AS i ORDER BY i)::text[] AS arg_defaults, \
         CASE WHEN p.prokind = 'p' THEN NULL \
              ELSE (CASE WHEN p.proretset THEN 'SETOF ' ELSE '' END) \
                   || format_type(p.prorettype, NULL) END AS result"
    };
}

const FUNCTIONS_SQL: &str = concat!(
    "SELECT ",
    routine_columns!(),
    ", l.lanname::text AS language, \
     p.provolatile::text AS volatility, \
     p.prosecdef AS definer, \
     p.proisstrict AS strict, \
     coalesce(p.proconfig, '{}'::text[]) AS config, \
     p.prosrc AS body, \
     pg_get_function_identity_arguments(p.oid) AS identity, \
     EXISTS (SELECT 1 FROM unnest(p.proargmodes) AS m WHERE m IN ('o', 'b', 't')) AS has_out_args, \
     p.provariadic <> 0 AS variadic, \
     ARRAY(SELECT CASE WHEN a.grantee = 0 THEN 'public' \
                       ELSE pg_get_userbyid(a.grantee)::text END \
           FROM aclexplode(coalesce(p.proacl, acldefault('f', p.proowner))) AS a \
           WHERE a.privilege_type = 'EXECUTE' AND a.grantee <> p.proowner \
           ORDER BY 1)::text[] AS executors, \
     pg_get_functiondef(p.oid) AS definition \
     FROM pg_proc p \
     JOIN pg_namespace n ON n.oid = p.pronamespace \
     JOIN pg_language l ON l.oid = p.prolang \
     WHERE n.nspname = $1 \
       AND p.prokind IN ('f', 'p') \
       AND NOT EXISTS ( \
         SELECT 1 FROM pg_depend d \
         WHERE d.classid = 'pg_proc'::regclass AND d.objid = p.oid AND d.deptype = 'e') \
     ORDER BY p.proname, pg_get_function_identity_arguments(p.oid)"
);

const PROBED_SIGNATURE_SQL: &str = concat!(
    "SELECT ",
    routine_columns!(),
    " FROM pg_proc p \
     WHERE p.pronamespace = pg_my_temp_schema() AND p.proname = 'nautilus_probe'"
);

const ROUTINE_DEFAULTS_SQL: &str = "SELECT p.proname::text AS name, \
            ARRAY(SELECT format_type(p.proargtypes[i], NULL) \
                  FROM generate_series(0, p.pronargs - 1) AS i ORDER BY i)::text[] AS arg_types, \
            n.nspname::text AS table_schema, c.relname::text AS table_name, \
            a.attname::text AS column_name, pg_get_expr(ad.adbin, ad.adrelid) AS expression \
     FROM pg_depend d \
     JOIN pg_proc p ON p.oid = d.refobjid \
     JOIN pg_namespace pn ON pn.oid = p.pronamespace \
     JOIN pg_attrdef ad ON ad.oid = d.objid \
     JOIN pg_class c ON c.oid = ad.adrelid \
     JOIN pg_namespace n ON n.oid = c.relnamespace \
     JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum = ad.adnum \
     WHERE d.classid = 'pg_attrdef'::regclass AND d.refclassid = 'pg_proc'::regclass \
       AND d.deptype = 'n' AND p.prokind = 'f' AND pn.nspname = $1 \
       AND c.relkind IN ('r', 'p') AND a.attgenerated = ''";

/// The routines of `schema_name`, outside any extension.
pub(super) async fn load_functions(
    pool: &PgPool,
    schema_name: &str,
    qualifier: &Option<String>,
    live: &mut LiveSchema,
) -> Result<()> {
    let rows = pg_query(FUNCTIONS_SQL)
        .bind(schema_name)
        .fetch_all(pool)
        .await
        .map_err(|e| {
            MigrationError::Database(format!(
                "failed to list functions in PostgreSQL schema \"{schema_name}\": {e}"
            ))
        })?;
    for row in &rows {
        live.functions
            .push(read_function(row, schema_name, qualifier.clone())?);
    }
    let rows = pg_query(ROUTINE_DEFAULTS_SQL)
        .bind(schema_name)
        .fetch_all(pool)
        .await
        .map_err(|e| {
            MigrationError::Database(format!(
                "failed to list routine defaults in PostgreSQL schema \"{schema_name}\": {e}"
            ))
        })?;
    for row in &rows {
        let context = || format!("routine defaults in PostgreSQL schema \"{schema_name}\"");
        let table_schema: String = read_column(row, "table_schema", context)?;
        if qualifier.is_none() && table_schema != schema_name {
            continue;
        }
        let types: Vec<String> = read_column(row, "arg_types", context)?;
        let table_name: String = read_column(row, "table_name", context)?;
        let routine = RoutineRef {
            kind: RoutineKind::Function,
            schema: qualifier.clone(),
            name: read_column(row, "name", context)?,
            arguments: types.join(", "),
        };
        live.routine_defaults
            .entry(routine)
            .or_default()
            .push(RoutineDefault {
                table: TableName::with_schema(qualifier.as_ref().map(|_| table_schema), table_name),
                column: read_column(row, "column_name", context)?,
                expression: read_column(row, "expression", context)?,
            });
    }
    Ok(())
}

fn read_function(row: &PgRow, schema_name: &str, schema: Option<String>) -> Result<LiveFunction> {
    let context = || format!("function metadata in PostgreSQL schema \"{schema_name}\"");
    let signature = read_signature(row, context)?;
    let name: String = read_column(row, "name", context)?;
    let kind: String = read_column(row, "kind", context)?;
    let language: String = read_column(row, "language", context)?;
    let volatility: String = read_column(row, "volatility", context)?;
    let definer: bool = read_column(row, "definer", context)?;
    let strict: bool = read_column(row, "strict", context)?;
    let config: Vec<String> = read_column(row, "config", context)?;
    let body: String = read_column(row, "body", context)?;
    let identity_arguments: String = read_column(row, "identity", context)?;
    let has_out_args: bool = read_column(row, "has_out_args", context)?;
    let variadic: bool = read_column(row, "variadic", context)?;
    let mut executors: Vec<String> = read_column(row, "executors", context)?;
    executors.sort();
    let definition: String = read_column(row, "definition", context)?;

    let (search_path, other_setting) = parse_config(&config);
    let unsupported = if has_out_args {
        Some("it has OUT, INOUT or TABLE arguments".to_string())
    } else if variadic {
        Some("it takes VARIADIC arguments".to_string())
    } else if language == "sql" && body.trim().is_empty() {
        Some("its body is written in standard SQL (BEGIN ATOMIC or RETURN)".to_string())
    } else if signature.args.iter().any(|arg| arg.name.is_empty()) {
        Some("it has unnamed arguments".to_string())
    } else {
        other_setting.map(|setting| format!("it sets {setting}"))
    };

    Ok(LiveFunction {
        kind: if kind == "p" {
            RoutineKind::Procedure
        } else {
            RoutineKind::Function
        },
        schema,
        name,
        identity_arguments,
        args: signature.args,
        result: signature.result,
        language,
        volatility: match volatility.as_str() {
            "i" => Volatility::Immutable,
            "s" => Volatility::Stable,
            _ => Volatility::Volatile,
        },
        security: if definer {
            Security::Definer
        } else {
            Security::Invoker
        },
        strict,
        search_path,
        body,
        definition,
        executors,
        unsupported,
    })
}

fn read_signature(row: &PgRow, context: impl Fn() -> String + Copy) -> Result<ProbedSignature> {
    let names: Vec<String> = read_column(row, "arg_names", context)?;
    let types: Vec<String> = read_column(row, "arg_types", context)?;
    let defaults: Vec<Option<String>> = read_column(row, "arg_defaults", context)?;
    let result: Option<String> = read_column(row, "result", context)?;
    Ok(ProbedSignature {
        args: types
            .into_iter()
            .enumerate()
            .map(|(i, ty)| LiveFunctionArg {
                name: names.get(i).cloned().unwrap_or_default(),
                ty,
                default: defaults.get(i).cloned().flatten(),
            })
            .collect(),
        result,
    })
}

/// The declared signatures of `targets` as PostgreSQL spells them, into
/// [`LiveSchema::function_signatures`].
///
/// Each becomes a temporary routine, without a body to check, whose catalog
/// entry is read back; the transaction is rolled back. A signature
/// PostgreSQL rejects there, for a type that does not exist yet, or every
/// signature when the connection may not create temporary objects, is left
/// out.
pub(super) async fn probe_signatures(pool: &PgPool, targets: &[FunctionIr], live: &mut LiveSchema) {
    let Ok(mut tx) = pool.begin().await else {
        return;
    };
    if pg_query("SET LOCAL check_function_bodies = off")
        .execute(&mut *tx)
        .await
        .is_err()
    {
        return;
    }
    for function in targets {
        let key = signature_key(function);
        if live.function_signatures.contains_key(&key) {
            continue;
        }
        if pg_query("SAVEPOINT nautilus_probe")
            .execute(&mut *tx)
            .await
            .is_err()
        {
            break;
        }
        // The probe runs only the signature the schema itself declares, with
        // its identifiers quoted, under a temporary name.
        let created = sqlx::query(sqlx::AssertSqlSafe(probe_sql(function)))
            .persistent(false)
            .execute(&mut *tx)
            .await
            .is_ok();
        if created
            && let Ok(Some(row)) = pg_query(PROBED_SIGNATURE_SQL)
                .fetch_optional(&mut *tx)
                .await
            && let Ok(signature) = read_signature(&row, || "a probed signature".to_string())
        {
            live.function_signatures.insert(key, signature);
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
}
