//! The declarations the IR names: enums, composite types and models, with the
//! primary key, unique constraints and indexes a model brings with it.

use crate::validator::*;

impl SchemaValidator<'_> {
    pub(in crate::validator) fn build_enum_ir(&self, enum_decl: &EnumDecl) -> EnumIr {
        EnumIr {
            logical_name: enum_decl.name.value.clone(),
            db_name: enum_decl.db_type_name(),
            variants: enum_decl
                .variants
                .iter()
                .map(|v| v.name.value.clone())
                .collect(),
            variant_mappings: enum_decl
                .variants
                .iter()
                .filter(|variant| variant.db_name() != variant.name.value)
                .map(|variant| (variant.name.value.clone(), variant.db_name().to_string()))
                .collect(),
            span: enum_decl.span,
        }
    }

    pub(super) fn render_predicate(
        &self,
        expr: &crate::bool_expr::BoolExpr,
        model: &ModelDecl,
    ) -> String {
        let provider = self.schema.datasource().and_then(|ds| ds.provider());
        expr.to_sql_with_enum_labels(
            &|name| self.sql_column_reference(model, name),
            &|name, variant| {
                let FieldType::UserType(enum_name) = &model.find_field(name)?.field_type else {
                    return None;
                };
                let decl = self
                    .schema
                    .enums()
                    .find(|decl| &decl.name.value == enum_name)?;
                let label = decl
                    .variants
                    .iter()
                    .find(|item| item.name.value == variant)?
                    .mapped_name
                    .as_deref()?;
                Some(crate::sql_expr::quote_sql_string(label, provider))
            },
            provider,
        )
    }

    pub(super) fn sql_column_reference(&self, model: &ModelDecl, name: &str) -> String {
        let Some(field) = model.find_field(name) else {
            return name.to_owned();
        };
        let column = field.column_name();
        let provider = self.schema.datasource().and_then(|ds| ds.provider());
        // A model parsed without a datasource may be reused across providers.
        if provider.is_none() && column == name {
            return column.to_owned();
        }
        if provider == Some("mysql") {
            format!("`{}`", column.replace('`', "``"))
        } else {
            format!("\"{}\"", column.replace('"', "\"\""))
        }
    }

    pub(in crate::validator) fn build_composite_type_ir(
        &self,
        type_decl: &TypeDecl,
    ) -> Result<CompositeTypeIr> {
        let fields = type_decl
            .fields
            .iter()
            .map(|f| {
                let logical_name = f.name.value.clone();
                let db_name = f.column_name().to_string();
                let field_type = self.resolve_field_type(f)?;
                let is_required = f.is_required();
                let is_array = f.is_array();
                let storage_strategy = f.attributes.iter().find_map(|attr| {
                    if let FieldAttribute::Store { strategy, .. } = attr {
                        Some(*strategy)
                    } else {
                        None
                    }
                });
                Ok(CompositeFieldIr {
                    logical_name,
                    db_name,
                    field_type,
                    is_required,
                    is_array,
                    storage_strategy,
                    span: f.span,
                })
            })
            .collect::<Result<Vec<_>>>()?;

        Ok(CompositeTypeIr {
            logical_name: type_decl.name.value.clone(),
            db_name: type_decl.db_type_name(),
            fields,
            span: type_decl.span,
        })
    }

    pub(in crate::validator) fn build_model_ir(&self, model: &ModelDecl) -> Result<ModelIr> {
        let logical_name = model.name.value.clone();
        let db_name = model.table_name().to_string();

        let fields = model
            .fields
            .iter()
            .map(|f| self.build_field_ir(f, model))
            .collect::<Result<Vec<_>>>()?;

        let primary_key = self.build_primary_key_ir(model);
        let unique_constraints = self.build_unique_constraints(model);
        let indexes = self.build_indexes(model);

        let check_constraints: Vec<String> = model
            .attributes
            .iter()
            .filter_map(|attr| match attr {
                ModelAttribute::Check { expr, .. } => Some(self.render_predicate(expr, model)),
                _ => None,
            })
            .collect();

        Ok(ModelIr {
            logical_name,
            db_name,
            schema: model.schema_name().map(str::to_string),
            fields,
            primary_key,
            unique_constraints,
            indexes,
            check_constraints,
            is_ignored: model.is_ignored(),
            is_external: model.is_external(),
            rls: model
                .row_level_security()
                .map(|(enabled, force)| RowLevelSecurity { enabled, force }),
            policies: model.policies().map(PolicyIr::from_attribute).collect(),
            grants: model
                .grants()
                .map(|grant| self.build_grant_ir(model, grant))
                .collect(),
            triggers: model
                .triggers()
                .map(|trigger| self.build_trigger_ir(model, trigger))
                .collect(),
            is_view: model.is_view,
            is_join_table: false,
            span: model.span,
        })
    }

    fn build_trigger_ir(&self, model: &ModelDecl, trigger: &TriggerAttribute) -> TriggerIr {
        let mut columns: Vec<String> = Vec::new();
        for field in trigger.columns.iter().flatten() {
            let column = model
                .find_field(&field.value)
                .map_or_else(|| field.value.clone(), |f| f.column_name().to_string());
            if !columns.contains(&column) {
                columns.push(column);
            }
        }
        let function = match &trigger.function {
            TriggerFunctionRef::Declared(ident) => TriggerFunctionIr {
                schema: self
                    .schema
                    .functions()
                    .find(|function| function.name.value == ident.value && function.is_trigger())
                    .and_then(|function| function.schema_name().map(str::to_string)),
                name: ident.value.clone(),
            },
            TriggerFunctionRef::External { name, .. } => TriggerFunctionIr::parse(name),
        };
        TriggerIr {
            name: trigger.name.clone(),
            timing: trigger.timing,
            events: TriggerIr::canonical_events(trigger.events.iter().map(|name| name.event)),
            columns,
            level: trigger.level.unwrap_or_default(),
            condition: trigger.condition.as_ref().map(|text| text.value.clone()),
            function,
            args: trigger
                .args
                .iter()
                .flatten()
                .map(|arg| arg.value.clone())
                .collect(),
            enabled: trigger.enabled.unwrap_or(true),
        }
    }

    fn build_grant_ir(&self, model: &ModelDecl, grant: &GrantAttribute) -> GrantIr {
        let mut roles: Vec<String> = grant.roles.iter().map(|role| role.name.clone()).collect();
        roles.sort();
        roles.dedup();
        let mut columns: Vec<String> = grant
            .fields
            .iter()
            .flatten()
            .map(|field| {
                model
                    .find_field(&field.value)
                    .map_or_else(|| field.value.clone(), |f| f.column_name().to_string())
            })
            .collect();
        columns.sort();
        columns.dedup();
        GrantIr {
            privileges: GrantIr::canonical_privileges(
                grant.privileges.iter().map(|privilege| privilege.privilege),
            ),
            roles,
            columns,
        }
    }

    pub(in crate::validator) fn build_primary_key_ir(&self, model: &ModelDecl) -> PrimaryKeyIr {
        for attr in &model.attributes {
            if let ModelAttribute::Id(fields) = attr {
                let field_names = fields.iter().map(|f| f.value.clone()).collect();
                return PrimaryKeyIr::Composite(field_names);
            }
        }

        for field in &model.fields {
            for attr in &field.attributes {
                if matches!(attr, FieldAttribute::Id) {
                    return PrimaryKeyIr::Single(field.name.value.clone());
                }
            }
        }

        if let Some(first_field) = model.fields.first() {
            PrimaryKeyIr::Single(first_field.name.value.clone())
        } else {
            PrimaryKeyIr::Composite(vec![])
        }
    }

    pub(in crate::validator) fn build_unique_constraints(
        &self,
        model: &ModelDecl,
    ) -> Vec<UniqueConstraintIr> {
        let mut constraints = Vec::new();

        for field in &model.fields {
            for attr in &field.attributes {
                if matches!(attr, FieldAttribute::Unique) {
                    constraints.push(UniqueConstraintIr {
                        fields: vec![field.name.value.clone()],
                    });
                }
            }
        }

        for attr in &model.attributes {
            if let ModelAttribute::Unique(fields) = attr {
                constraints.push(UniqueConstraintIr {
                    fields: fields.iter().map(|f| f.value.clone()).collect(),
                });
            }
        }

        constraints
    }

    pub(in crate::validator) fn build_indexes(&self, model: &ModelDecl) -> Vec<IndexIr> {
        let mut indexes = Vec::new();

        let provider = self
            .schema
            .datasource()
            .and_then(|ds| ds.provider())
            .and_then(|p| p.parse::<DatabaseProvider>().ok());

        for attr in &model.attributes {
            if let ModelAttribute::Index {
                fields,
                orders,
                index_type,
                opclass,
                m,
                ef_construction,
                lists,
                name,
                map,
                predicate,
                ..
            } = attr
            {
                let indexed_field_type = fields
                    .first()
                    .and_then(|f| model.find_field(&f.value))
                    .map(|f| &f.field_type);

                let args = super::index::RawIndexArgs {
                    fields,
                    index_type: index_type.as_ref(),
                    opclass: opclass.as_ref(),
                    m: *m,
                    ef_construction: *ef_construction,
                    lists: *lists,
                    model_span: model.span,
                };

                let (kind, _diagnostics) = super::index::build_index_kind(
                    &args,
                    provider,
                    indexed_field_type,
                    &model.name.value,
                );

                indexes.push(IndexIr {
                    fields: fields.iter().map(|f| f.value.clone()).collect(),
                    orders: (0..fields.len())
                        .map(|i| {
                            let order = orders.get(i).copied().unwrap_or_default();
                            IndexColumnOrder::new(order.sort.unwrap_or_default(), order.nulls)
                        })
                        .collect(),
                    kind,
                    name: name.clone(),
                    map: map.clone(),
                    predicate: predicate
                        .as_ref()
                        .map(|expr| self.render_predicate(expr, model)),
                });
            }
        }

        indexes
    }
}
