use super::*;

const POSTGRES_CATALOG_TYPES: &str = "aclitem any anyarray anycompatible anycompatiblearray
    anycompatiblemultirange anycompatiblenonarray anycompatiblerange anyelement anyenum anymultirange
    anynonarray anyrange bit bool box bpchar bytea char cid cidr circle cstring date datemultirange
    daterange event_trigger fdw_handler float4 float8 gtsvector index_am_handler inet int2 int2vector
    int4 int4multirange int4range int8 int8multirange int8range internal interval json jsonb jsonpath
    language_handler line lseg macaddr macaddr8 money name numeric nummultirange numrange oid oidvector
    path point polygon record refcursor regclass regcollation regconfig regdictionary regnamespace
    regoper regoperator regproc regprocedure regrole regtype table_am_handler text tid time timestamp
    timestamptz timetz trigger tsm_handler tsmultirange tsquery tsrange tstzmultirange tstzrange
    tsvector txid_snapshot unknown uuid varbit varchar void xid xid8 xml";

impl SchemaValidator<'_> {
    pub(super) fn check_postgres_identifier_lengths(&mut self) {
        if self.schema.datasource().and_then(|ds| ds.provider()) != Some("postgresql") {
            return;
        }

        let mut check = |kind: &str, name: &str, span: Span| {
            if name.len() > 63 {
                self.errors.push_back(SchemaError::Validation(
                    format!("PostgreSQL {kind} name {name:?} exceeds the 63-byte identifier limit"),
                    span,
                ));
            }
        };

        for declaration in &self.schema.declarations {
            match declaration {
                Declaration::Model(model) if !model.is_ignored() => {
                    let kind = if model.is_view { "view" } else { "table" };
                    check(kind, model.table_name(), model.span);
                    for field in &model.fields {
                        if !field.is_ignored()
                            && !matches!(&field.field_type, FieldType::UserType(name) if self.models.contains_key(name))
                        {
                            check("column", field.column_name(), field.span);
                        }
                    }
                }
                Declaration::Enum(decl) => {
                    check("enum", &decl.db_type_name(), decl.name.span);
                }
                Declaration::Type(decl) => {
                    check("composite type", &decl.db_type_name(), decl.span);
                    for field in &decl.fields {
                        check("composite field", field.column_name(), field.span);
                    }
                }
                _ => {}
            }
        }
    }

    pub(super) fn validate_enum_variants(&mut self) {
        for decl in self.schema.enums() {
            if let Some((name, span)) = &decl.mapped_name
                && (name.is_empty() || name.contains('\0'))
            {
                self.errors.push_back(SchemaError::Validation(
                    "Enum @@map requires a non-empty type name without NUL characters".to_string(),
                    *span,
                ));
            }
            if decl.variants.is_empty() {
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "Enum '{}' must declare at least one variant",
                        decl.name.value
                    ),
                    decl.name.span,
                ));
            }
            let mut logical_names = HashSet::new();
            let mut labels = HashSet::new();
            for variant in &decl.variants {
                let label = variant.db_name();
                let message = if !logical_names.insert(&variant.name.value) {
                    format!(
                        "Duplicate variant '{}' in enum '{}'",
                        variant.name.value, decl.name.value
                    )
                } else if !labels.insert(label) {
                    format!(
                        "Duplicate database label {label:?} in enum '{}'",
                        decl.name.value
                    )
                } else if label.contains('\0') {
                    format!(
                        "Database labels in enum '{}' cannot contain a NUL character",
                        decl.name.value
                    )
                } else {
                    continue;
                };
                self.errors
                    .push_back(SchemaError::Validation(message, variant.span));
            }
        }
    }

    pub(super) fn check_postgres_type_names(&mut self) {
        if self.schema.datasource().and_then(|ds| ds.provider()) != Some("postgresql") {
            return;
        }
        let mut names: HashMap<String, (Span, bool)> = HashMap::new();
        for declaration in &self.schema.declarations {
            let (name, span, is_declared_type) = match declaration {
                Declaration::Enum(item) => (item.db_type_name(), item.name.span, true),
                Declaration::Type(item) => (item.db_type_name(), item.name.span, true),
                Declaration::Model(item) if !item.is_ignored() && item.schema_name().is_none() => {
                    (item.table_name().to_owned(), item.name.span, false)
                }
                _ => continue,
            };
            let base = name.strip_prefix('_').unwrap_or(&name);
            if is_declared_type
                && (base.starts_with("pg_")
                    || POSTGRES_CATALOG_TYPES
                        .split_ascii_whitespace()
                        .any(|ty| ty == base))
            {
                self.errors.push_back(SchemaError::Validation(
                    format!("PostgreSQL type name {name:?} conflicts with pg_catalog; use @@map to choose another name"),
                    span,
                ));
            } else if let Some(&(first, first_is_declared_type)) = names.get(&name) {
                if !is_declared_type && !first_is_declared_type {
                    continue;
                }
                self.errors.push_back(SchemaError::DuplicateDeclaration(
                    format!("PostgreSQL type name {name:?} is already occupied by another type or a table's row type"),
                    span,
                    first,
                ));
            } else {
                names.insert(name, (span, is_declared_type));
            }
        }
    }

    pub(super) fn collect_names(&mut self) {
        for decl in &self.schema.declarations {
            let declared = match decl {
                Declaration::Model(model) => Some((&model.name, "model")),
                Declaration::Enum(enum_decl) => Some((&enum_decl.name, "enum")),
                Declaration::Type(type_decl) => Some((&type_decl.name, "type")),
                _ => None,
            };
            if let Some((name, kind)) = declared
                && FieldType::is_builtin_scalar_name(&name.value)
            {
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "'{}' is a built-in scalar type and cannot name a {}; rename the {}",
                        name.value, kind, kind
                    ),
                    name.span,
                ));
            }
            match decl {
                Declaration::Model(model) => {
                    let name = model.name.value.clone();
                    if let Some(existing_span) = self.models.get(&name) {
                        self.errors.push_back(SchemaError::DuplicateDeclaration(
                            format!("Duplicate model name '{}'", name),
                            model.name.span,
                            *existing_span,
                        ));
                    } else if self
                        .enums
                        .get(&name)
                        .or(self.composite_types.get(&name))
                        .is_some()
                    {
                        self.errors.push_back(SchemaError::Validation(
                            format!("Name '{}' is already used by an enum or type", name),
                            model.name.span,
                        ));
                    } else {
                        self.models.insert(name, model.name.span);
                    }
                }
                Declaration::Enum(enum_decl) => {
                    let name = enum_decl.name.value.clone();
                    if let Some(existing_span) = self.enums.get(&name) {
                        self.errors.push_back(SchemaError::DuplicateDeclaration(
                            format!("Duplicate enum name '{}'", name),
                            enum_decl.name.span,
                            *existing_span,
                        ));
                    } else if self
                        .models
                        .get(&name)
                        .or(self.composite_types.get(&name))
                        .is_some()
                    {
                        self.errors.push_back(SchemaError::Validation(
                            format!("Name '{}' is already used by a model or type", name),
                            enum_decl.name.span,
                        ));
                    } else {
                        self.enums.insert(name, enum_decl.name.span);
                    }
                }
                Declaration::Type(type_decl) => {
                    let name = type_decl.name.value.clone();
                    if let Some(existing_span) = self.composite_types.get(&name) {
                        self.errors.push_back(SchemaError::DuplicateDeclaration(
                            format!("Duplicate type name '{}'", name),
                            type_decl.name.span,
                            *existing_span,
                        ));
                    } else if self.models.get(&name).or(self.enums.get(&name)).is_some() {
                        self.errors.push_back(SchemaError::Validation(
                            format!("Name '{}' is already used by a model or enum", name),
                            type_decl.name.span,
                        ));
                    } else {
                        self.composite_types.insert(name, type_decl.name.span);
                    }
                }
                _ => {}
            }
        }
    }

    pub(super) fn check_physical_name_collisions(&mut self) {
        let provider = self.schema.datasource().and_then(|ds| ds.provider());
        let sqlite = provider == Some("sqlite");
        let lookup_key = |name: &str| {
            if sqlite {
                name.to_ascii_lowercase()
            } else {
                name.to_owned()
            }
        };
        // The key carries the owning schema, so `analytics.events` and
        // `public.events` are two tables rather than a collision.
        let mut table_names: HashMap<(Option<String>, String), (String, Span)> = HashMap::new();
        for decl in &self.schema.declarations {
            if let Declaration::Model(model) = decl {
                let table_name = model.table_name().to_string();
                if table_name.is_empty() {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "{} '{}' cannot have an empty @@map name",
                            model.keyword(),
                            model.name.value
                        ),
                        model.name.span,
                    ));
                }
                let key = (
                    model.schema_name().map(str::to_string),
                    lookup_key(&table_name),
                );
                if let Some((existing_model, existing_span)) = table_names.get(&key) {
                    self.errors.push_back(SchemaError::DuplicateDeclaration(
                        format!(
                            "Physical table name '{}' is used by both model '{}' and '{}'",
                            table_name, model.name.value, existing_model
                        ),
                        model.span,
                        *existing_span,
                    ));
                } else {
                    table_names.insert(key, (model.name.value.clone(), model.span));
                }

                let mut column_names: HashMap<String, (String, Span)> = HashMap::new();
                for field in &model.fields {
                    if matches!(&field.field_type, FieldType::UserType(name) if self.models.contains_key(name))
                    {
                        continue;
                    }
                    let column_name = field.column_name();
                    if column_name.is_empty() {
                        self.errors.push_back(SchemaError::Validation(
                            format!(
                                "Field '{}.{}' cannot have an empty @map name",
                                model.name.value, field.name.value
                            ),
                            field.name.span,
                        ));
                    }
                    let column_key = if matches!(provider, Some("sqlite" | "mysql")) {
                        column_name.to_ascii_lowercase()
                    } else {
                        column_name.to_owned()
                    };
                    if let Some((existing_field, existing_span)) = column_names.get(&column_key) {
                        self.errors.push_back(SchemaError::DuplicateDeclaration(
                            format!(
                                "Physical column name '{}' in model '{}' is used by both field '{}' and '{}'",
                                column_name, model.name.value, field.name.value, existing_field
                            ),
                            field.span,
                            *existing_span,
                        ));
                    } else {
                        column_names.insert(column_key, (field.name.value.clone(), field.span));
                    }
                }
            }
        }
    }
}
