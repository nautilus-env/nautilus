//! Functions and procedures: a declared name owns every overload of it in its
//! schema, and with `manage_functions` the managed schemas hold exactly the
//! declared routines.

use std::collections::BTreeSet;

use nautilus_schema::ir::{FunctionIr, SchemaIr};

use super::DiffAccumulator;
use crate::change::Change;
use crate::ddl::DatabaseProvider;
use crate::functions::{
    LiveFunction, ProbedSignature, RoutineRef, normalize_body, signature_key, static_signature,
};
use crate::live::LiveSchema;

impl DiffAccumulator {
    /// Create the declared routines the database lacks, update the ones that
    /// differ, drop the other overloads of a declared name and, with
    /// `manage_functions`, every undeclared routine, and align `EXECUTE` for
    /// the datasource's roles.
    pub(super) fn diff_functions(&mut self, live: &LiveSchema, target: &SchemaIr) {
        if self.provider != DatabaseProvider::Postgres {
            return;
        }
        let datasource = target.datasource.as_ref();
        let roles: &[String] = datasource.map_or(&[], |ds| ds.roles.as_slice());
        let manage = datasource.is_some_and(|ds| ds.manage_functions);

        let mut matched: BTreeSet<usize> = BTreeSet::new();
        for function in &target.functions {
            let signature = declared_signature(live, function);
            let declared_types: Vec<&str> =
                signature.args.iter().map(|arg| arg.ty.as_str()).collect();
            let found = live.functions.iter().enumerate().find(|(_, existing)| {
                existing.schema == function.schema
                    && existing.name == function.name
                    && existing.identity() == declared_types
            });
            let Some((index, existing)) = found else {
                self.changes.push(Change::FunctionCreated {
                    function: function.clone(),
                });
                continue;
            };
            matched.insert(index);

            let recreate = needs_recreate(existing, function, &signature);
            if recreate || needs_replace(existing, function, &signature) {
                self.changes.push(Change::FunctionReplaced {
                    from: existing.clone(),
                    to: function.clone(),
                    recreate,
                });
            }
            if recreate || roles.is_empty() {
                continue;
            }
            let from: Vec<String> = existing
                .executors
                .iter()
                .filter(|role| roles.contains(role))
                .cloned()
                .collect();
            if from != function.execute {
                self.changes.push(Change::FunctionPrivilegesChanged {
                    routine: RoutineRef::live(existing),
                    from,
                    to: function.execute.clone(),
                });
            }
        }

        for (index, existing) in live.functions.iter().enumerate() {
            if matched.contains(&index) {
                continue;
            }
            let replaced = target.functions.iter().any(|function| {
                function.schema == existing.schema && function.name == existing.name
            });
            if replaced || manage {
                self.changes.push(Change::FunctionDropped {
                    function: existing.clone(),
                    replaced,
                });
            }
        }
    }
}

/// The signature of `function` as PostgreSQL spells it, probed when it could
/// be.
fn declared_signature(live: &LiveSchema, function: &FunctionIr) -> ProbedSignature {
    live.function_signatures
        .get(&signature_key(function))
        .cloned()
        .unwrap_or_else(|| static_signature(function))
}

/// Whether `CREATE OR REPLACE` cannot take `existing` to `function`: the kind,
/// the return type or an argument name differs, or a default goes.
fn needs_recreate(
    existing: &LiveFunction,
    function: &FunctionIr,
    signature: &ProbedSignature,
) -> bool {
    existing.kind != function.kind
        || existing.result != signature.result
        || existing
            .args
            .iter()
            .zip(&signature.args)
            .any(|(live, declared)| {
                live.name != declared.name || (live.default.is_some() && declared.default.is_none())
            })
}

/// Whether `existing` differs from `function` in what `CREATE OR REPLACE`
/// changes: defaults, options or body.
fn needs_replace(
    existing: &LiveFunction,
    function: &FunctionIr,
    signature: &ProbedSignature,
) -> bool {
    existing
        .args
        .iter()
        .zip(&signature.args)
        .any(|(live, declared)| live.default != declared.default)
        || existing.language != function.language
        || existing.volatility != function.volatility
        || existing.security != function.security
        || existing.strict != function.strict
        || existing.search_path != function.search_path
        || normalize_body(&existing.body) != normalize_body(&function.body)
}
