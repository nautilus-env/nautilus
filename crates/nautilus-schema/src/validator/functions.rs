//! `function` and `procedure` blocks: PostgreSQL routines.

use std::collections::{HashMap, HashSet};

use super::SchemaValidator;
use super::ir_builder::scalar_type_of;
use crate::ast::*;
use crate::error::SchemaError;
use crate::ir::{ClientProvider, DatabaseProvider, FunctionArgIr, FunctionIr, FunctionTypeIr};
use crate::span::Span;

impl SchemaValidator<'_> {
    /// Validate the `function` and `procedure` blocks: the rules PostgreSQL
    /// enforces in `CREATE FUNCTION`, plus the schema and the roles they name,
    /// which must be among the datasource's.
    pub(super) fn validate_functions(&mut self) {
        let functions: Vec<FunctionDecl> = self.schema.functions().cloned().collect();
        if functions.is_empty() {
            return;
        }
        let datasource = self.schema.datasource();
        let provider = datasource
            .and_then(|ds| ds.provider())
            .and_then(|p| p.parse::<DatabaseProvider>().ok());
        if let Some(provider) = provider
            && provider != DatabaseProvider::Postgres
        {
            for function in &functions {
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "{} '{}' is not supported by provider '{}' (supported by: PostgreSQL)",
                        capitalized(function.kind.keyword()),
                        function.name.value,
                        provider.as_str()
                    ),
                    function.name.span,
                ));
            }
            return;
        }

        let schemas: Vec<String> = datasource
            .map(Self::datasource_schemas_value)
            .unwrap_or_default();
        let roles: Option<Vec<String>> = datasource
            .filter(|ds| ds.find_field("roles").is_some())
            .map(Self::datasource_roles_value);

        let mut signatures: HashMap<(Option<String>, String, Vec<String>), Span> = HashMap::new();
        for function in &functions {
            self.validate_function(function, &schemas, roles.as_deref());
            let key = (
                function.schema_name().map(str::to_string),
                function.name.value.clone(),
                function
                    .params
                    .iter()
                    .map(|param| param.ty.to_string())
                    .collect(),
            );
            if let Some(first) = signatures.get(&key) {
                self.errors.push_back(SchemaError::DuplicateDeclaration(
                    format!(
                        "{} {} is declared twice: PostgreSQL tells routines apart by name and \
                         argument types",
                        capitalized(function.kind.keyword()),
                        function.signature()
                    ),
                    function.name.span,
                    *first,
                ));
            } else {
                signatures.insert(key, function.name.span);
            }
        }

        if let Some(client) = self
            .schema
            .generator()
            .and_then(|generator| Self::generator_provider_info(generator).ok())
            .map(|(_, client)| client)
        {
            self.validate_client_names(&functions, client);
        }
    }

    /// The rules of the generated clients: each routine needs a method name,
    /// and two routines that share one must be overloads the client's
    /// language can tell apart.
    fn validate_client_names(&mut self, functions: &[FunctionDecl], client: ClientProvider) {
        let language = match client {
            ClientProvider::Rust => "Rust",
            ClientProvider::Python => "Python",
            ClientProvider::JavaScript => "JavaScript",
            ClientProvider::Java => "Java",
        };
        let routines: Vec<(&FunctionDecl, FunctionIr)> = functions
            .iter()
            .map(|function| (function, self.build_function_ir(function)))
            .filter(|(_, ir)| ir.is_client_callable())
            .collect();

        for (index, (function, ir)) in routines.iter().enumerate() {
            let method = ir.client_method_name(client);
            if method.is_empty() {
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "{} '{}' has no name in the {language} client: give it one with \
                         #[client_name(...)]",
                        capitalized(function.kind.keyword()),
                        function.name.value
                    ),
                    function.name.span,
                ));
                continue;
            }
            let Some((other, _)) = routines[..index].iter().find(|(other, other_ir)| {
                other.kind == function.kind
                    && other_ir.client_method_name(client) == method
                    && overloads_clash(client, other_ir, ir)
            }) else {
                continue;
            };
            let what =
                |decl: &FunctionDecl| format!("{} '{}'", decl.kind.keyword(), decl.signature());
            let reason = match client {
                ClientProvider::Rust => "the Rust client has no overloads".to_string(),
                ClientProvider::Java => format!(
                    "their required arguments are the same Java types, so both would be the \
                     method `{method}({})`",
                    ir.required_args()
                        .map(|arg| java_parameter(&arg.ty))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                ClientProvider::Python | ClientProvider::JavaScript => {
                    let other_ir = routines
                        .iter()
                        .find(|(decl, _)| std::ptr::eq(*decl, *other))
                        .map(|(_, ir)| ir)
                        .expect("the other routine is in the list");
                    let mut names: Vec<&str> = ir
                        .required_args()
                        .chain(other_ir.required_args())
                        .map(|arg| arg.name.as_str())
                        .collect();
                    names.sort_unstable();
                    names.dedup();
                    format!(
                        "the {language} client picks an overload by the names of the arguments \
                         passed, and a call with {} could run either",
                        if names.is_empty() {
                            "no arguments".to_string()
                        } else {
                            names.join(", ")
                        }
                    )
                }
            };
            self.errors.push_back(SchemaError::Validation(
                format!(
                    "{} and {} are both `{method}` in the {language} client, and {reason}. Give \
                     one of them its own name with #[client_name(...)]",
                    capitalized(&what(function)),
                    what(other)
                ),
                function.name.span,
            ));
        }
    }

    fn validate_function(
        &mut self,
        function: &FunctionDecl,
        schemas: &[String],
        roles: Option<&[String]>,
    ) {
        let kind = function.kind.keyword();
        let what = format!("{kind} '{}'", function.name.value);
        if function.name.value.len() > 63 {
            self.errors.push_back(SchemaError::Validation(
                format!(
                    "PostgreSQL {kind} name {:?} exceeds the 63-byte identifier limit",
                    function.name.value
                ),
                function.name.span,
            ));
        }

        let mut seen: HashSet<&'static str> = HashSet::new();
        for attribute in &function.attributes {
            if !seen.insert(attribute.name()) {
                self.errors.push_back(SchemaError::Validation(
                    format!("#[{}] is written twice on {what}", attribute.name()),
                    attribute.span(),
                ));
            }
            self.validate_function_attribute(function, attribute, roles);
        }

        if function.language().is_none() {
            self.errors.push_back(SchemaError::Validation(
                format!(
                    "{} needs #[language(...)] above it, e.g. #[language(sql)] or \
                     #[language(plpgsql)]",
                    capitalized(&what)
                ),
                function.name.span,
            ));
        }

        match (function.schema_name(), schemas.is_empty()) {
            (None, false) => self.errors.push_back(SchemaError::Validation(
                format!(
                    "{} must declare #[schema(\"...\")] because the datasource lists multiple \
                     schemas ({})",
                    capitalized(&what),
                    schemas.join(", ")
                ),
                function.name.span,
            )),
            (Some(_), true) => {
                if let Some(attribute) = function
                    .attributes
                    .iter()
                    .find(|attribute| attribute.name() == "schema")
                {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "{} declares #[schema] but the datasource has no 'schemas' list. \
                             Add `schemas = [...]` to the datasource block.",
                            capitalized(&what)
                        ),
                        attribute.span(),
                    ));
                }
            }
            (Some(name), false) if !schemas.iter().any(|schema| schema == name) => {
                if let Some(attribute) = function
                    .attributes
                    .iter()
                    .find(|attribute| attribute.name() == "schema")
                {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "Schema '{name}' on {what} is not declared in the datasource \
                             'schemas' list ({})",
                            schemas.join(", ")
                        ),
                        attribute.span(),
                    ));
                }
            }
            _ => {}
        }

        let mut names = HashSet::new();
        let mut defaults_started = false;
        for param in &function.params {
            if !names.insert(param.name.value.as_str()) {
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "Argument '{}' of {what} is declared twice",
                        param.name.value
                    ),
                    param.name.span,
                ));
            }
            self.validate_signature_type(&param.ty, false);
            match &param.default {
                Some(default) => {
                    defaults_started = true;
                    if default_sql(default).is_none() {
                        self.errors.push_back(SchemaError::Validation(
                            "An argument default is a literal or dbgenerated(\"sql\")".to_string(),
                            default.span(),
                        ));
                    }
                }
                None if defaults_started => {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "Argument '{}' of {what} needs a default: PostgreSQL wants every \
                             argument after one with a default to have one",
                            param.name.value
                        ),
                        param.span,
                    ));
                }
                None => {}
            }
        }

        if let Some(returns) = &function.returns {
            self.validate_signature_type(returns, true);
            if matches!(returns, SignatureType::Trigger(_)) {
                if let Some(param) = function.params.first() {
                    self.errors.push_back(SchemaError::Validation(
                        "A trigger function takes no arguments: PostgreSQL passes the row in \
                         NEW and OLD, and the trigger's arguments in TG_ARGV"
                            .to_string(),
                        param.span,
                    ));
                }
                if function
                    .language()
                    .is_some_and(|language| language.value.eq_ignore_ascii_case("sql"))
                {
                    self.errors.push_back(SchemaError::Validation(
                        "A SQL function cannot return Trigger: write the trigger function in \
                         #[language(plpgsql)]"
                            .to_string(),
                        returns.span(),
                    ));
                }
            }
        }
    }

    fn validate_function_attribute(
        &mut self,
        function: &FunctionDecl,
        attribute: &FunctionAttribute,
        roles: Option<&[String]>,
    ) {
        match attribute {
            FunctionAttribute::Volatility { span, .. } | FunctionAttribute::Strict { span }
                if function.kind == RoutineKind::Procedure =>
            {
                self.errors.push_back(SchemaError::Validation(
                    format!(
                        "#[{}] applies to functions only: a procedure returns nothing",
                        attribute.name()
                    ),
                    *span,
                ));
            }
            FunctionAttribute::SearchPath { schemas, span } => {
                if schemas.is_empty() {
                    self.errors.push_back(SchemaError::Validation(
                        "#[search_path] needs a value: write #[search_path(\"\")] for an empty \
                         path"
                            .to_string(),
                        *span,
                    ));
                } else if schemas.len() > 1 && schemas.iter().any(|schema| schema.name.is_empty()) {
                    self.errors.push_back(SchemaError::Validation(
                        "#[search_path(\"\")] is the empty path, and cannot be listed with \
                         schemas"
                            .to_string(),
                        *span,
                    ));
                }
            }
            FunctionAttribute::ClientName { name, span } => {
                if !is_snake_case(&name.value) {
                    self.errors.push_back(SchemaError::Validation(
                        format!(
                            "#[client_name] is written in snake_case, e.g. \
                             #[client_name(search_by_tag)]: each client spells it in its own \
                             convention, '{}' is not",
                            name.value
                        ),
                        name.span,
                    ));
                } else if function.is_trigger()
                    || matches!(function.returns, Some(SignatureType::Trigger(_)))
                {
                    self.warnings.push_back(SchemaError::Warning(
                        "A trigger function has no method in the generated clients: \
                         #[client_name] has no effect"
                            .to_string(),
                        *span,
                    ));
                }
            }
            FunctionAttribute::Schema { name, span } if name.is_empty() => {
                self.errors.push_back(SchemaError::Validation(
                    "#[schema] needs a non-empty schema name".to_string(),
                    *span,
                ));
            }
            FunctionAttribute::Execute {
                roles: granted,
                span,
            } => match roles {
                None => self.errors.push_back(SchemaError::Validation(
                    "#[execute] needs the datasource to list the roles whose privileges \
                     Nautilus manages: add roles = [...] to the datasource block"
                        .to_string(),
                    *span,
                )),
                Some(roles) => {
                    let mut seen = HashSet::new();
                    for role in granted {
                        if role.name.is_empty() {
                            self.errors.push_back(SchemaError::Validation(
                                "A role name cannot be empty".to_string(),
                                role.span,
                            ));
                        } else if !roles.contains(&role.name) {
                            self.errors.push_back(SchemaError::Validation(
                                format!(
                                    "#[execute] on {} '{}' names role '{}', which the \
                                     datasource's `roles` does not list. Add it there: Nautilus \
                                     manages the privileges of the listed roles only",
                                    function.kind.keyword(),
                                    function.name.value,
                                    role.name
                                ),
                                role.span,
                            ));
                        } else if !seen.insert(role.name.as_str()) {
                            self.warnings.push_back(SchemaError::Warning(
                                format!("#[execute] lists role '{}' twice", role.name),
                                role.span,
                            ));
                        }
                    }
                }
            },
            _ => {}
        }
    }

    fn validate_signature_type(&mut self, ty: &SignatureType, is_return: bool) {
        match ty {
            SignatureType::Field {
                ty: field_type,
                span,
                ..
            } => {
                if let FieldType::UserType(name) = field_type {
                    if !is_return && matches!(name.as_str(), "Trigger" | "Void") {
                        self.errors.push_back(SchemaError::Validation(
                            format!("{name} is a return type, not an argument type"),
                            *span,
                        ));
                    } else if !self.models.contains_key(name)
                        && !self.enums.contains_key(name)
                        && !self.composite_types.contains_key(name)
                    {
                        self.errors.push_back(SchemaError::Validation(
                            format!(
                                "Unknown type '{name}': a signature names a scalar, an enum, a \
                                 composite type, a model or a view, or a SQL type as a string \
                                 such as \"tsvector\""
                            ),
                            *span,
                        ));
                    }
                }
                let modifier = match field_type {
                    FieldType::Decimal { precision, scale } => {
                        Some(format!("({precision}, {scale})"))
                    }
                    FieldType::VarChar { length } | FieldType::Char { length } => {
                        Some(format!("({length})"))
                    }
                    FieldType::Vector { dimension } => Some(format!("({dimension})")),
                    _ => None,
                };
                if let Some(modifier) = modifier {
                    self.warnings.push_back(SchemaError::Warning(
                        format!(
                            "PostgreSQL ignores the {modifier} of a type in a function \
                             signature: any length or precision is accepted"
                        ),
                        *span,
                    ));
                }
            }
            SignatureType::Sql { sql, span } if sql.trim().is_empty() => {
                self.errors.push_back(SchemaError::Validation(
                    "A SQL type cannot be empty".to_string(),
                    *span,
                ));
            }
            _ => {}
        }
    }

    pub(super) fn build_function_ir(&self, function: &FunctionDecl) -> FunctionIr {
        let mut ir = FunctionIr {
            kind: function.kind,
            name: function.name.value.clone(),
            schema: function.schema_name().map(str::to_string),
            args: function
                .params
                .iter()
                .map(|param| FunctionArgIr {
                    name: param.name.value.clone(),
                    ty: self.resolve_signature_type(&param.ty),
                    default: param.default.as_ref().and_then(default_sql),
                })
                .collect(),
            returns: match (function.kind, &function.returns) {
                (RoutineKind::Procedure, _) => None,
                (RoutineKind::Function, None) => Some(FunctionTypeIr::Void),
                (RoutineKind::Function, Some(returns)) => {
                    Some(self.resolve_signature_type(returns))
                }
            },
            language: String::new(),
            volatility: Volatility::default(),
            security: Security::default(),
            strict: false,
            search_path: None,
            body: function.body.clone(),
            execute: Vec::new(),
            client_name: None,
            span: function.span,
        };
        for attribute in &function.attributes {
            match attribute {
                FunctionAttribute::Language { name, .. } => {
                    ir.language = name.value.to_lowercase();
                }
                FunctionAttribute::Volatility { value, .. } => ir.volatility = *value,
                FunctionAttribute::Security { value, .. } => ir.security = *value,
                FunctionAttribute::Strict { .. } => ir.strict = true,
                FunctionAttribute::SearchPath { schemas, .. } => {
                    ir.search_path = Some(
                        schemas
                            .iter()
                            .filter(|schema| !schema.name.is_empty())
                            .map(|schema| schema.name.clone())
                            .collect(),
                    );
                }
                FunctionAttribute::Schema { .. } => {}
                FunctionAttribute::Execute { roles, .. } => {
                    ir.execute = roles.iter().map(|role| role.name.clone()).collect();
                    ir.execute.sort();
                    ir.execute.dedup();
                }
                FunctionAttribute::ClientName { name, .. } => {
                    ir.client_name = Some(name.value.clone());
                }
            }
        }
        ir
    }

    fn resolve_signature_type(&self, ty: &SignatureType) -> FunctionTypeIr {
        match ty {
            SignatureType::Sql { sql, .. } => FunctionTypeIr::Sql(sql.trim().to_string()),
            SignatureType::Trigger(_) => FunctionTypeIr::Trigger,
            SignatureType::Void(_) => FunctionTypeIr::Void,
            SignatureType::Field { ty, array, .. } => {
                if let Some(scalar) = scalar_type_of(ty) {
                    return FunctionTypeIr::Scalar {
                        scalar,
                        array: *array,
                    };
                }
                let FieldType::UserType(name) = ty else {
                    unreachable!("every other field type is a scalar");
                };
                if let Some(decl) = self.schema.enums().find(|e| e.name.value == *name) {
                    return FunctionTypeIr::Enum {
                        db_name: decl.db_type_name(),
                        array: *array,
                    };
                }
                if let Some(decl) = self.schema.types().find(|t| t.name.value == *name) {
                    return FunctionTypeIr::Composite {
                        db_name: decl.db_type_name(),
                        array: *array,
                    };
                }
                let model = self.schema.models().find(|m| m.name.value == *name);
                FunctionTypeIr::Rows {
                    model: name.clone(),
                    table: model.map_or_else(|| name.clone(), |m| m.table_name().to_string()),
                    schema: model.and_then(|m| m.schema_name()).map(str::to_string),
                    array: *array,
                }
            }
        }
    }
}

/// An argument default as SQL: a literal, or the text of `dbgenerated(...)`.
fn default_sql(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Literal(Literal::Number(number, _)) => Some(number.clone()),
        Expr::Literal(Literal::Boolean(value, _)) => Some(value.to_string()),
        Expr::Literal(Literal::String(value, _)) => {
            Some(format!("'{}'", value.replace('\'', "''")))
        }
        Expr::FunctionCall { name, args, .. } if name.value == "dbgenerated" => {
            match args.as_slice() {
                [Expr::Literal(Literal::String(sql, _))] if !sql.trim().is_empty() => {
                    Some(sql.trim().to_string())
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// Whether two routines of one client method name cannot both be overloads
/// of it in `client`'s language.
fn overloads_clash(client: ClientProvider, a: &FunctionIr, b: &FunctionIr) -> bool {
    match client {
        ClientProvider::Rust => true,
        ClientProvider::Java => {
            a.required_args().count() == b.required_args().count()
                && a.required_args()
                    .zip(b.required_args())
                    .all(|(x, y)| x.ty.java_erasure() == y.ty.java_erasure())
        }
        // A call passes a set of argument names; it fits a routine when it
        // holds the required ones and only names the routine has. Some call
        // fits both exactly when the required names of both are among the
        // names both have.
        ClientProvider::Python | ClientProvider::JavaScript => {
            let has =
                |routine: &FunctionIr, name: &str| routine.args.iter().any(|arg| arg.name == name);
            a.required_args()
                .chain(b.required_args())
                .all(|arg| has(a, &arg.name) && has(b, &arg.name))
        }
    }
}

/// A Java parameter type for messages.
fn java_parameter(ty: &FunctionTypeIr) -> String {
    let erased = ty.java_erasure();
    match erased.split_once(' ') {
        Some((_, name)) => name.to_string(),
        None => erased,
    }
}

fn is_snake_case(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|first| first.is_ascii_lowercase())
        && chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}
