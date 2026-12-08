use super::{ApplyPlan, TransactionRequirement};
use crate::apply::ApplyPhase;
use crate::ddl::DatabaseProvider;
use crate::normalize::sql_text::quoted_sql_prefix_len;

impl ApplyPlan {
    /// Adapt SQL-only migrations, including existing and hand-edited files.
    ///
    /// Preserves the historical textual classification and statement order.
    /// No schema origin or down-SQL completeness can be inferred from this input.
    pub fn from_sql(provider: DatabaseProvider, statements: &[String]) -> Self {
        let mut plan = Self::empty();
        for sql in statements {
            let transaction = if requires_own_transaction(sql) {
                TransactionRequirement::Standalone
            } else {
                TransactionRequirement::Shared
            };
            plan.extend(vec![sql.clone()], transaction, provider);
        }
        plan
    }
}

/// Compatibility adapter for SQL-only callers; generated changes use
/// [`crate::DiffApplier::plan_for`] and [`ApplyPlan::from_changes`].
pub fn plan_apply_phases(statements: &[String]) -> Vec<ApplyPhase> {
    let plan = ApplyPlan::from_sql(DatabaseProvider::Postgres, statements);
    plan.phases()
        .iter()
        .map(|phase| {
            let sql = &plan.statements()[phase.statement_range()];
            match phase.transaction() {
                TransactionRequirement::Standalone => ApplyPhase::Standalone(sql[0].clone()),
                TransactionRequirement::Shared => ApplyPhase::Transaction(sql.to_vec()),
            }
        })
        .collect()
}

/// Legacy SQL-file classification for PostgreSQL enum additions. A newly
/// added value must commit before a later statement can use it as a default.
/// This textual rule is retained for compatibility, not used for generated DDL.
pub fn requires_own_transaction(sql: &str) -> bool {
    let mut tokens = postgres_prefix_tokens(sql).peekable();
    let keyword = |token: Option<&str>, word: &str| {
        token.is_some_and(|token| token.eq_ignore_ascii_case(word))
    };
    let take_type_name = |tokens: &mut std::iter::Peekable<_>| {
        let Some(name) = tokens.next() else {
            return false;
        };
        // PostgreSQL folds U&"name" UESCAPE '!' into a single identifier.
        if unicode_identifier(name) && keyword(tokens.peek().copied(), "UESCAPE") {
            return tokens.nth(1).is_some_and(|escape| escape.starts_with('\''));
        }
        true
    };
    if !keyword(tokens.next(), "ALTER")
        || !keyword(tokens.next(), "TYPE")
        || !take_type_name(&mut tokens)
    {
        return false;
    }
    if tokens.next_if_eq(&".").is_some() && !take_type_name(&mut tokens) {
        return false;
    }
    keyword(tokens.next(), "ADD") && keyword(tokens.next(), "VALUE")
}

/// Read the statement prefix, where keywords can be separated by PostgreSQL
/// comments and type names can be quoted or schema-qualified.
fn postgres_prefix_tokens(mut sql: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        loop {
            sql = sql.trim_start();
            if sql.starts_with("--") {
                sql = sql.split_once('\n')?.1;
            } else if let Some(rest) = sql.strip_prefix("/*") {
                sql = after_block_comment(rest)?;
            } else {
                let first = sql.chars().next()?;
                let len = if matches!(first, '"' | '\'') {
                    quoted_sql_prefix_len(sql, false)
                } else if unicode_identifier(sql) {
                    2 + quoted_sql_prefix_len(&sql[2..], false)
                } else if first.is_alphanumeric() || first == '_' || !first.is_ascii() {
                    sql.find(|ch: char| {
                        !(ch.is_alphanumeric() || matches!(ch, '_' | '$') || !ch.is_ascii())
                    })
                    .unwrap_or(sql.len())
                } else {
                    first.len_utf8()
                };
                let (token, rest) = sql.split_at(len);
                sql = rest;
                return Some(token);
            }
        }
    })
}

fn unicode_identifier(sql: &str) -> bool {
    sql.get(..3)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("U&\""))
}

fn after_block_comment(mut sql: &str) -> Option<&str> {
    let mut depth = 1;
    while depth > 0 {
        let next = sql.find(['/', '*'])?;
        sql = &sql[next..];
        if sql.starts_with("/*") {
            depth += 1;
            sql = &sql[2..];
        } else if sql.starts_with("*/") {
            depth -= 1;
            sql = &sql[2..];
        } else {
            sql = &sql[1..];
        }
    }
    Some(sql)
}
