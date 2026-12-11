//! The `source` argument of a read: a function the schema declares that
//! returns the model's rows, read in place of the model's table.

use nautilus_core::{Expr, FunctionSource, LiteralSql, SelectBuilder};
use nautilus_migrate::DatabaseProvider;
use nautilus_protocol::ProtocolError;
use nautilus_schema::ir::{FunctionTypeIr, ModelIr, RoutineKind};

use super::routine::{check_argument_names, find_routine, routine_arguments};
use crate::filter::SourceSpec;
use crate::state::EngineState;

/// A read's `source`, found in the schema with its arguments converted.
pub(in crate::handlers::crud) struct ResolvedSource {
    call: FunctionSource,
    /// For a function that returns one row, the predicate that leaves out the
    /// row with every column NULL that PostgreSQL returns when it returns NULL.
    row_present: Option<Expr>,
}

impl ResolvedSource {
    /// Reads the select's rows from the function, and leaves out a NULL row.
    pub(in crate::handlers::crud) fn apply(
        self,
        builder: SelectBuilder,
        filter: Option<Expr>,
    ) -> (SelectBuilder, Option<Expr>) {
        let filter = match (filter, self.row_present) {
            (Some(filter), Some(present)) => Some(present.and(filter)),
            (filter, present) => filter.or(present),
        };
        (builder.from_function(self.call), filter)
    }
}

/// Applies `source`, when the read has one, to the select of `model`'s rows
/// and to its filter.
pub(in crate::handlers::crud) fn apply_source(
    state: &EngineState,
    model: &ModelIr,
    source: Option<&SourceSpec>,
    builder: SelectBuilder,
    filter: Option<Expr>,
) -> Result<(SelectBuilder, Option<Expr>), ProtocolError> {
    Ok(match source {
        Some(source) => resolve_source(state, model, source)?.apply(builder, filter),
        None => (builder, filter),
    })
}

/// Finds the function `spec` names and checks that it returns rows of
/// `model`, then converts its arguments.
pub(in crate::handlers::crud) fn resolve_source(
    state: &EngineState,
    model: &ModelIr,
    spec: &SourceSpec,
) -> Result<ResolvedSource, ProtocolError> {
    if state.provider() != DatabaseProvider::Postgres {
        return Err(ProtocolError::InvalidParams(
            "A read takes its rows from a function on PostgreSQL only".to_string(),
        ));
    }
    let (schema, name, arg_types) = match spec {
        SourceSpec::Json(args) => (
            args.schema.as_deref(),
            args.name.as_str(),
            args.arg_types.clone(),
        ),
        SourceSpec::Typed(source) => (
            source.schema.as_deref(),
            source.name.as_str(),
            source.arg_types().map(str::to_string).collect(),
        ),
    };
    let routine = find_routine(state, RoutineKind::Function, schema, name, &arg_types)?;
    let single_row = match &routine.returns {
        Some(FunctionTypeIr::Rows {
            model: returned,
            array,
            ..
        }) if *returned == model.logical_name => !*array,
        _ => {
            return Err(ProtocolError::InvalidParams(format!(
                "Function '{}' does not return rows of '{}', so it cannot be the source of its reads",
                routine.name, model.logical_name
            )));
        }
    };

    let mut call = FunctionSource::new(&routine.name);
    if let Some(schema) = &routine.schema {
        call = call.in_schema(schema);
    }
    for arg in &routine.args {
        call = call.param(&arg.name, LiteralSql::trusted(arg.ty.postgres_type()));
    }
    match spec {
        SourceSpec::Json(args) => {
            for (arg, value) in routine_arguments(state, routine, &args.args)? {
                call = call.arg(&arg.name, value);
            }
        }
        SourceSpec::Typed(source) => {
            check_argument_names(routine, source.args.iter().map(|(name, _)| name.as_str()))?;
            call.args.clone_from(&source.args);
            call.validate()
                .map_err(|error| ProtocolError::InvalidParams(error.to_string()))?;
        }
    }

    let row_present = single_row.then(|| {
        state
            .model_metadata(model)
            .scalar_fields()
            .iter()
            .map(|field| Expr::qualified_column(&model.db_name, field.db_name()).is_not_null())
            .reduce(Expr::or)
    });
    Ok(ResolvedSource {
        call,
        row_present: row_present.flatten(),
    })
}
