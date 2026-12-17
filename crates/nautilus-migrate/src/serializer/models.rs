//! Rendering of the blocks that describe a relation: models, views, enums and
//! composite types, with their columns, indexes and relation fields.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::PullNamingOptions;
use super::escape_schema_string;
use super::expressions::{
    infer_default_attr, remap_bool_expr_identifiers, remap_sql_expr_identifiers,
};
use super::naming::{
    TableNamingContext, apply_scalar_field_case, choose_unique_field_name, enum_source_name,
    join_logical_fields, logical_field_name, to_pascal_case,
};
use super::relations::{BackRelation, ForwardRelation, ManyToManyEnd};
use super::types::{
    can_infer_autoincrement, enum_variant_names, infer_nautilus_type, is_representable_type,
    render_column_type,
};
use crate::live::{ComputedKind, LiveIndexKind, LiveSchema, LiveTable};
use crate::normalize::defaults::normalize_pg_default;
use crate::normalize::predicates::tidy_policy_expr;
use crate::privileges::PgPrivilege;
use crate::provider::DatabaseProvider;
use crate::utils::default_index_name;
use nautilus_core::TableName;
use nautilus_schema::Span;
use nautilus_schema::ast::{
    GrantAttribute, GrantPrivilege, Ident, IndexFieldOrder, PolicyAttribute, PolicyExpr, RoleName,
    TriggerAttribute, TriggerEventName, TriggerFunctionRef, TriggerText, format_rls,
};
use nautilus_schema::ir::{
    BasicIndexType, IndexColumnOrder, PgvectorIndexOptions, PolicyCommand, PolicyIr, PolicyKind,
    Privilege, SortOrder, TriggerIr, TriggerLevel,
};

pub(super) fn render_composite_type_block(
    live: &LiveSchema,
    db_name: &str,
    options: PullNamingOptions,
) -> String {
    let composite = &live.composite_types[db_name];
    let mut used_field_names = HashSet::new();
    let fields: Vec<(String, &crate::live::LiveCompositeField)> = composite
        .fields
        .iter()
        .map(|field| {
            let logical_name = choose_unique_field_name(
                vec![apply_scalar_field_case(&field.name, options.field_case)],
                &mut used_field_names,
            );
            (logical_name, field)
        })
        .collect();
    let max_name = fields
        .iter()
        .map(|(logical_name, _)| logical_name.len())
        .max()
        .unwrap_or(0);

    let mut lines = vec![format!("type {} {{", to_pascal_case(db_name))];
    for (logical_name, field) in &fields {
        let nautilus_type =
            infer_nautilus_type(&field.col_type, &live.enums, &live.composite_types);
        if logical_name == &field.name {
            lines.push(format!(
                "  {:<name_w$}  {}",
                logical_name,
                nautilus_type,
                name_w = max_name,
            ));
        } else {
            lines.push(format!(
                "  {:<name_w$}  {}  @map(\"{}\")",
                logical_name,
                nautilus_type,
                escape_schema_string(&field.name),
                name_w = max_name,
            ));
        }
    }
    // Keep @@map explicit so the type/SQL-type mapping survives round-trips.
    lines.push(format!("  @@map(\"{}\")", escape_schema_string(db_name)));
    lines.push("}".to_string());
    lines.join("\n")
}

pub(super) fn render_enum_block(
    live: &LiveSchema,
    provider: DatabaseProvider,
    db_name: &str,
) -> String {
    let logical_name = enum_source_name(db_name, &live.enums, &live.composite_types);
    let variants = &live.enums[db_name];
    let mut lines = vec![format!("enum {logical_name} {{")];
    for (label, name) in variants.iter().zip(enum_variant_names(variants)) {
        if name == *label {
            lines.push(format!("  {name}"));
        } else {
            lines.push(format!(
                "  {name} @map(\"{}\")",
                escape_schema_string(label)
            ));
        }
    }
    if provider == DatabaseProvider::Postgres && logical_name.to_lowercase() != db_name {
        lines.push(format!("  @@map(\"{}\")", escape_schema_string(db_name)));
    }
    lines.push("}".to_string());
    lines.join("\n")
}

/// The `@@policy` that declares a live policy, with only the arguments that
/// differ from PostgreSQL's defaults.
fn policy_attribute(policy: &PolicyIr) -> PolicyAttribute {
    let span = Span::new(0, 0);
    let expr = |sql: &Option<String>| {
        sql.as_deref().map(|sql| PolicyExpr {
            sql: tidy_policy_expr(sql),
            span,
        })
    };
    PolicyAttribute {
        name: policy.name.clone(),
        name_span: span,
        kind: (policy.kind != PolicyKind::Permissive).then_some(policy.kind),
        command: (policy.command != PolicyCommand::All).then_some(policy.command),
        roles: (!policy.is_public()).then(|| policy.roles.iter().map(|r| role_name(r)).collect()),
        using: expr(&policy.using),
        check: expr(&policy.check),
        span,
    }
}

fn role_name(name: &str) -> RoleName {
    RoleName {
        name: name.to_string(),
        quoted: !is_schema_identifier(name),
        span: Span::new(0, 0),
    }
}

/// The `@@grant`s that give the datasource's `roles` what they hold on a live
/// table: one per set of privileges, `All` for every privilege the server
/// knows.
fn grant_attributes(
    live: &LiveSchema,
    table_name: &TableName,
    naming: &TableNamingContext,
) -> Vec<GrantAttribute> {
    let Some(privileges) = &live.privileges else {
        return Vec::new();
    };
    let Some(table) = privileges.tables.get(table_name) else {
        return Vec::new();
    };
    let declared = |held: &std::collections::BTreeSet<PgPrivilege>,
                    all: std::collections::BTreeSet<PgPrivilege>|
     -> Vec<Privilege> {
        if *held == all {
            vec![Privilege::All]
        } else {
            held.iter().filter_map(|p| p.declared()).collect()
        }
    };
    let grant = |privileges: Vec<Privilege>, roles: &[String], fields: Option<&[String]>| {
        let span = Span::new(0, 0);
        GrantAttribute {
            privileges: privileges
                .into_iter()
                .map(|privilege| GrantPrivilege { privilege, span })
                .collect(),
            roles: roles.iter().map(|role| role_name(role)).collect(),
            fields: fields.map(|columns| {
                columns
                    .iter()
                    .map(|column| Ident::new(logical_field_name(naming, column), span))
                    .collect()
            }),
            span,
        }
    };

    let mut on_table: BTreeMap<Vec<Privilege>, Vec<String>> = BTreeMap::new();
    for role in &privileges.roles {
        if let Some(held) = table.table.get(role).filter(|held| !held.is_empty()) {
            on_table
                .entry(declared(
                    &held.granted,
                    PgPrivilege::table_privileges(privileges.maintain),
                ))
                .or_default()
                .push(role.clone());
        }
    }
    let mut by_role: BTreeMap<(Vec<Privilege>, &String), Vec<String>> = BTreeMap::new();
    for (column, roles) in &table.columns {
        for role in &privileges.roles {
            if let Some(held) = roles.get(role).filter(|held| !held.is_empty()) {
                by_role
                    .entry((
                        declared(&held.granted, PgPrivilege::column_privileges()),
                        role,
                    ))
                    .or_default()
                    .push(column.clone());
            }
        }
    }
    let mut on_columns: BTreeMap<(Vec<Privilege>, Vec<String>), Vec<String>> = BTreeMap::new();
    for ((privileges, role), columns) in by_role {
        on_columns
            .entry((privileges, columns))
            .or_default()
            .push(role.clone());
    }

    on_table
        .into_iter()
        .map(|(privileges, roles)| grant(privileges, &roles, None))
        .chain(
            on_columns
                .into_iter()
                .map(|((privileges, columns), roles)| grant(privileges, &roles, Some(&columns))),
        )
        .collect()
}

/// The `@@trigger` lines of a live table: an attribute for each trigger a
/// schema can declare, with only the arguments that differ from the defaults,
/// and a comment naming each one it cannot, with the reason.
pub(super) fn trigger_lines(
    live: &LiveSchema,
    table_name: &TableName,
    naming: &TableNamingContext,
    table_naming: &HashMap<TableName, TableNamingContext>,
) -> Vec<String> {
    live.table_triggers(table_name)
        .iter()
        .map(|current| match current.undeclarable_reason() {
            Some(reason) => format!(
                "  // @@trigger(\"{}\") is not written: {reason}",
                escape_schema_string(&current.trigger.name)
            ),
            None => format!(
                "  {}",
                trigger_attribute(live, &current.trigger, naming, table_naming)
            ),
        })
        .collect()
}

fn trigger_attribute(
    live: &LiveSchema,
    trigger: &TriggerIr,
    naming: &TableNamingContext,
    table_naming: &HashMap<TableName, TableNamingContext>,
) -> TriggerAttribute {
    let span = Span::new(0, 0);
    let target = &trigger.function;
    let declared = live.functions.iter().any(|function| {
        function.schema == target.schema
            && function.name == target.name
            && function.args.is_empty()
            && function.result.as_deref() == Some("trigger")
            && super::functions::writes_function_block(live, table_naming, function)
    });
    let function = if declared {
        TriggerFunctionRef::Declared(Ident::new(target.name.clone(), span))
    } else {
        TriggerFunctionRef::External {
            name: target.to_string(),
            span,
        }
    };
    TriggerAttribute {
        name: trigger.name.clone(),
        name_span: span,
        timing: trigger.timing,
        events: trigger
            .events
            .iter()
            .map(|event| TriggerEventName {
                event: *event,
                span,
            })
            .collect(),
        columns: (!trigger.columns.is_empty()).then(|| {
            trigger
                .columns
                .iter()
                .map(|column| Ident::new(logical_field_name(naming, column), span))
                .collect()
        }),
        level: (trigger.level == TriggerLevel::Statement).then_some(TriggerLevel::Statement),
        condition: trigger.condition.as_deref().map(|condition| TriggerText {
            value: tidy_policy_expr(condition),
            span,
        }),
        function,
        args: (!trigger.args.is_empty()).then(|| {
            trigger
                .args
                .iter()
                .map(|arg| TriggerText {
                    value: arg.clone(),
                    span,
                })
                .collect()
        }),
        enabled: (!trigger.enabled).then_some(false),
        span,
    }
}

/// Whether `name` can be written unquoted where the schema expects an
/// identifier.
pub(super) fn is_schema_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        && !matches!(
            name,
            "datasource" | "generator" | "model" | "view" | "enum" | "true" | "false"
        )
}

pub(super) fn render_model_block(
    live: &LiveSchema,
    provider: DatabaseProvider,
    table_name: &TableName,
    table_naming: &HashMap<TableName, TableNamingContext>,
    forward_relations: &[ForwardRelation],
    back_relations: &[BackRelation],
    many_to_many: &[ManyToManyEnd],
) -> String {
    let table = &live.tables[table_name];
    let naming = &table_naming[table_name];

    let mut lines = vec![format!("model {} {{", naming.model_name)];
    lines.extend(render_column_lines(live, provider, table, naming));
    lines.extend(render_forward_relation_lines(
        live,
        provider,
        table,
        naming,
        table_naming,
        forward_relations,
    ));
    lines.extend(render_back_relation_lines(
        live,
        provider,
        table_naming,
        back_relations,
    ));
    lines.extend(render_many_to_many_lines(table_naming, many_to_many));

    if table.primary_key.len() > 1 {
        lines.push(format!(
            "  @@id([{}])",
            join_logical_fields(naming, &table.primary_key)
        ));
    }

    // Keep @@map explicit so the model/table mapping survives round-trips.
    lines.push(format!(
        "  @@map(\"{}\")",
        escape_schema_string(&table_name.name)
    ));
    if let Some(schema) = table_name.schema() {
        lines.push(format!("  @@schema(\"{}\")", escape_schema_string(schema)));
    }
    if table_is_unmodellable(live, provider, table) {
        lines.push("  @@ignore".to_string());
    } else {
        let rls = live.table_row_level_security(table_name);
        let policies = live.table_policies(table_name);
        if rls.enabled {
            lines.push(format!("  {}", format_rls(true, rls.force)));
        } else if !policies.is_empty() {
            lines.push(format!("  {}", format_rls(false, false)));
        }
        lines.extend(
            policies
                .iter()
                .map(|policy| format!("  {}", policy_attribute(policy))),
        );
        lines.extend(
            grant_attributes(live, table_name, naming)
                .iter()
                .map(|grant| format!("  {grant}")),
        );
        lines.extend(trigger_lines(live, table_name, naming, table_naming));
    }
    let unmodellable = unmodellable_columns(live, provider, table);
    lines.extend(render_index_lines(
        table_name,
        table,
        naming,
        &unmodellable,
        provider,
    ));

    for check in &table.check_constraints {
        if mentions_unmodellable_column(check, &unmodellable) {
            continue;
        }
        lines.push(format!(
            "  @@check({})",
            remap_bool_expr_identifiers(check, &naming.db_to_logical_field, provider)
        ));
    }

    lines.push("}".to_string());
    lines.join("\n")
}

/// Render a `view` block for one introspected view.
///
/// A view has no key, index, constraint or foreign key of its own, so the block
/// carries its columns and the `@@map` that ties it back to the database name.
pub(super) fn render_view_block(
    live: &LiveSchema,
    provider: DatabaseProvider,
    view_name: &TableName,
    table_naming: &HashMap<TableName, TableNamingContext>,
) -> String {
    let view = &live.views[view_name];
    let naming = &table_naming[view_name];

    let mut lines = vec![format!("view {} {{", naming.model_name)];
    lines.extend(render_column_lines(live, provider, view, naming));
    lines.push(format!(
        "  @@map(\"{}\")",
        escape_schema_string(&view_name.name)
    ));
    if let Some(schema) = view_name.schema() {
        lines.push(format!("  @@schema(\"{}\")", escape_schema_string(schema)));
    }
    if !unmodellable_columns(live, provider, view).is_empty() {
        lines.push("  @@ignore".to_string());
    }
    lines.push("}".to_string());
    lines.join(
        "
",
    )
}

fn render_column_lines(
    live: &LiveSchema,
    provider: DatabaseProvider,
    table: &LiveTable,
    naming: &TableNamingContext,
) -> Vec<String> {
    let is_composite_pk = table.primary_key.len() > 1;
    let max_name = naming
        .logical_field_order
        .iter()
        .map(|name| name.len())
        .max()
        .unwrap_or(0);
    let max_type = table
        .columns
        .iter()
        .map(|column| {
            let rendered = render_column_type(live, provider, column);
            rendered.len()
        })
        .max()
        .unwrap_or(0);

    let mut lines = Vec::with_capacity(table.columns.len());
    for (index, col) in table.columns.iter().enumerate() {
        let logical_field_name = &naming.logical_field_order[index];
        let type_with_mod = render_column_type(live, provider, col);

        let mut attrs: Vec<String> = Vec::new();
        if table.primary_key.contains(&col.name) && !is_composite_pk {
            attrs.push("@id".to_string());
        }
        if let (Some(expr), Some(kind)) = (&col.generated_expr, &col.computed_kind) {
            let expr = if provider == DatabaseProvider::Postgres {
                std::borrow::Cow::Owned(normalize_pg_default(expr))
            } else {
                std::borrow::Cow::Borrowed(expr.as_str())
            };
            let kind_str = match kind {
                ComputedKind::Stored => "Stored",
                ComputedKind::Virtual => "Virtual",
            };
            attrs.push(format!(
                "@computed({}, {})",
                remap_sql_expr_identifiers(&expr, &naming.db_to_logical_field, provider),
                kind_str
            ));
        } else if col.auto_increment && can_infer_autoincrement(&col.col_type) {
            // MySQL keeps AUTO_INCREMENT on the column and leaves COLUMN_DEFAULT
            // empty, so there is no default expression to infer it from the way
            // PostgreSQL's `nextval(...)` allows.
            attrs.push("@default(autoincrement())".to_string());
        } else if col.self_updating {
            attrs.push("@updatedAt".to_string());
        } else if let Some(def) = &col.default_value
            && let Some(attr) = infer_default_attr(def, &col.col_type, &live.enums)
        {
            attrs.push(attr);
        }
        let is_unmodellable =
            !is_representable_type(provider, &col.col_type, &live.enums, &live.composite_types);
        if let Some(check) = &col.check_expr {
            // A constraint on an `@ignore`d column is not Nautilus's to model:
            // the schema would name a column the client does not have, and the
            // diff already leaves such live constraints alone.
            if !is_unmodellable {
                attrs.push(format!(
                    "@check({})",
                    remap_bool_expr_identifiers(check, &naming.db_to_logical_field, provider)
                ));
            }
        }
        if logical_field_name != &col.name {
            attrs.push(format!("@map(\"{}\")", escape_schema_string(&col.name)));
        }
        if is_unmodellable {
            attrs.push("@ignore".to_string());
        }

        let line = if attrs.is_empty() {
            format!("  {}  {}", logical_field_name, type_with_mod)
        } else {
            format!(
                "  {:<name_w$}  {:<type_w$}  {}",
                logical_field_name,
                type_with_mod,
                attrs.join("  "),
                name_w = max_name,
                type_w = max_type,
            )
        };
        lines.push(line.trim_end().to_string());
    }
    lines
}

fn render_forward_relation_lines(
    live: &LiveSchema,
    provider: DatabaseProvider,
    table: &LiveTable,
    naming: &TableNamingContext,
    table_naming: &HashMap<TableName, TableNamingContext>,
    forward_relations: &[ForwardRelation],
) -> Vec<String> {
    let mut lines = Vec::with_capacity(forward_relations.len());
    for relation in forward_relations {
        let fk = &table.foreign_keys[relation.fk_index];
        let ref_model = &table_naming[&fk.referenced_table].model_name;

        let is_nullable = fk.columns.iter().any(|col_name| {
            table
                .columns
                .iter()
                .find(|c| &c.name == col_name)
                .map(|c| c.nullable)
                .unwrap_or(true)
        });
        let type_str = if is_nullable {
            format!("{}?", ref_model)
        } else {
            ref_model.clone()
        };

        let mut rel_args: Vec<String> = Vec::new();
        if let Some(relation_name) = &relation.relation_name {
            rel_args.push(format!("name: \"{}\"", escape_schema_string(relation_name)));
        }
        rel_args.push(format!(
            "fields: [{}], references: [{}]",
            join_logical_fields(naming, &fk.columns),
            join_logical_fields(&table_naming[&fk.referenced_table], &fk.referenced_columns)
        ));
        if let Some(action) = &fk.on_delete {
            rel_args.push(format!("onDelete: {}", render_referential_action(action)));
        }
        if let Some(action) = &fk.on_update {
            rel_args.push(format!("onUpdate: {}", render_referential_action(action)));
        }
        let ignore = if !table_naming[&fk.referenced_table].is_external
            && table_is_unmodellable(live, provider, &live.tables[&fk.referenced_table])
        {
            "  @ignore"
        } else {
            ""
        };
        lines.push(format!(
            "  {}  {}  @relation({}){ignore}",
            relation.field_name,
            type_str,
            rel_args.join(", ")
        ));
    }
    lines
}

fn render_back_relation_lines(
    live: &LiveSchema,
    provider: DatabaseProvider,
    table_naming: &HashMap<TableName, TableNamingContext>,
    back_relations: &[BackRelation],
) -> Vec<String> {
    back_relations
        .iter()
        .map(|relation| {
            let owning_model = &table_naming[&relation.owning_table].model_name;
            let relation_type = if relation.is_one_to_one {
                format!("{}?", owning_model)
            } else {
                format!("{}[]", owning_model)
            };
            let ignore =
                if table_is_unmodellable(live, provider, &live.tables[&relation.owning_table]) {
                    "  @ignore"
                } else {
                    ""
                };
            match &relation.relation_name {
                Some(relation_name) => format!(
                    "  {}  {}  @relation(name: \"{}\"){ignore}",
                    relation.field_name,
                    relation_type,
                    escape_schema_string(relation_name)
                ),
                None => format!("  {}  {}{ignore}", relation.field_name, relation_type),
            }
        })
        .collect()
}

fn render_many_to_many_lines(
    table_naming: &HashMap<TableName, TableNamingContext>,
    ends: &[ManyToManyEnd],
) -> Vec<String> {
    ends.iter()
        .map(|end| {
            let target_model = &table_naming[&end.target_table].model_name;
            match &end.relation_name {
                Some(relation_name) => format!(
                    "  {}  {}[]  @relation(name: \"{}\")",
                    end.field_name,
                    target_model,
                    escape_schema_string(relation_name)
                ),
                None => format!("  {}  {}[]", end.field_name, target_model),
            }
        })
        .collect()
}

fn render_index_lines(
    table_name: &TableName,
    table: &LiveTable,
    naming: &TableNamingContext,
    unmodellable_columns: &HashSet<&str>,
    provider: DatabaseProvider,
) -> Vec<String> {
    table
        .indexes
        .iter()
        .filter(|idx| {
            // An index over a column the schema marks `@ignore` cannot be
            // declared: `@@index` would name a field the model does not have.
            !idx.columns
                .iter()
                .any(|column| unmodellable_columns.contains(column.as_str()))
        })
        .map(|idx| {
            if idx.unique {
                return format!(
                    "  @@unique([{}])",
                    join_logical_fields(naming, &idx.columns)
                );
            }
            let columns = idx
                .columns
                .iter()
                .enumerate()
                .map(|(i, column)| {
                    let order = IndexColumnOrder::at(&idx.orders, i);
                    let written = IndexFieldOrder {
                        sort: (order.sort == SortOrder::Desc).then_some(SortOrder::Desc),
                        nulls: order.nulls,
                        span: None,
                    };
                    format!("{}{written}", logical_field_name(naming, column))
                })
                .collect::<Vec<_>>()
                .join(", ");

            let mut args = Vec::new();
            match &idx.kind {
                LiveIndexKind::Unknown(_) => {}
                LiveIndexKind::Basic(b) => {
                    if !matches!(b, BasicIndexType::BTree) {
                        args.push(format!("type: {}", b.as_str()));
                    }
                }
                LiveIndexKind::Pgvector(p) => {
                    args.push(format!("type: {}", p.method.as_str()));
                    if let Some(opclass) = p.opclass {
                        args.push(format!("opclass: {}", opclass.as_str()));
                    }
                    push_pgvector_option_args(&mut args, &p.options);
                }
            }
            if idx.name != default_index_name(provider, &table_name.name, &idx.columns) {
                args.push(format!("map: \"{}\"", escape_schema_string(&idx.name)));
            }
            if let Some(predicate) = &idx.predicate {
                args.push(format!(
                    "where: {}",
                    remap_bool_expr_identifiers(predicate, &naming.db_to_logical_field, provider)
                ));
            }

            if args.is_empty() {
                format!("  @@index([{}])", columns)
            } else {
                format!("  @@index([{}], {})", columns, args.join(", "))
            }
        })
        .collect()
}

/// The DB names of the columns of `table` that Nautilus cannot model, and so
/// marks `@ignore`.
fn unmodellable_columns<'a>(
    live: &LiveSchema,
    provider: DatabaseProvider,
    table: &'a LiveTable,
) -> HashSet<&'a str> {
    table
        .columns
        .iter()
        .filter(|column| {
            !is_representable_type(
                provider,
                &column.col_type,
                &live.enums,
                &live.composite_types,
            )
        })
        .map(|column| column.name.as_str())
        .collect()
}

/// Whether a pulled table is unusable rather than merely incomplete, and so has
/// to carry `@@ignore`.
///
/// A table without a primary key, or with a key Nautilus cannot model, has no
/// way to address a row. A `NOT NULL` column with no default that Nautilus
/// cannot model makes every generated `create` fail at the database. Both are
/// what the validator demands: an `@ignore`d required field without a default,
/// or an `@ignore`d key field, is an error unless the model itself is ignored.
pub(super) fn table_is_unmodellable(
    live: &LiveSchema,
    provider: DatabaseProvider,
    table: &LiveTable,
) -> bool {
    if table.primary_key.is_empty() {
        return true;
    }
    let unmodellable = unmodellable_columns(live, provider, table);
    if unmodellable.is_empty() {
        return false;
    }

    if table
        .primary_key
        .iter()
        .any(|column| unmodellable.contains(column.as_str()))
    {
        return true;
    }

    table.columns.iter().any(|column| {
        unmodellable.contains(column.name.as_str())
            && !column.nullable
            && column.default_value.is_none()
            && column.generated_expr.is_none()
            && !column.auto_increment
    })
}

/// Whether a raw SQL expression names any of `columns` as a whole identifier.
fn mentions_unmodellable_column(expr: &str, columns: &HashSet<&str>) -> bool {
    if columns.is_empty() {
        return false;
    }
    expr.split(|c: char| !c.is_alphanumeric() && c != '_')
        .any(|word| columns.contains(word))
}

fn render_referential_action(action: &str) -> String {
    let normalized: String = action
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .flat_map(|ch| ch.to_lowercase())
        .collect();
    match normalized.as_str() {
        "cascade" => "Cascade".to_string(),
        "restrict" => "Restrict".to_string(),
        "noaction" => "NoAction".to_string(),
        "setnull" => "SetNull".to_string(),
        "setdefault" => "SetDefault".to_string(),
        _ => action.to_string(),
    }
}

fn push_pgvector_option_args(args: &mut Vec<String>, options: &PgvectorIndexOptions) {
    if let Some(value) = options.m {
        args.push(format!("m: {}", value));
    }
    if let Some(value) = options.ef_construction {
        args.push(format!("ef_construction: {}", value));
    }
    if let Some(value) = options.lists {
        args.push(format!("lists: {}", value));
    }
}
