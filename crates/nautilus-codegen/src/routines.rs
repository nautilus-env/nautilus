//! The PostgreSQL functions and procedures a generated client calls: each
//! language's method name for them, their overloads grouped under it, and
//! their arguments and result as the client types them.

use nautilus_schema::ir::{
    ClientProvider, FieldIr, FunctionIr, FunctionTypeIr, ResolvedFieldType, RoutineKind,
    ScalarType, SchemaIr,
};

/// An argument of a routine the client passes.
pub(crate) struct RoutineArg<'a> {
    /// The argument name in the database, which the call passes it by.
    pub(crate) name: &'a str,
    /// Whether a call must pass it: it has no default.
    pub(crate) required: bool,
    /// The argument as a field of its type, nullable: the client types and
    /// serializes it as it does a model field.
    pub(crate) field: FieldIr,
}

/// What a function returns to the client.
pub(crate) enum RoutineReturn {
    /// Nothing: a procedure, or a function that returns `Void`.
    Nothing,
    /// A model's rows: a list of them, or a single one that may be absent.
    Rows {
        /// The model's logical name.
        model: String,
        /// `SETOF`: a list, never absent.
        many: bool,
    },
    /// A value, decoded as a nullable field of its type.
    Value(Box<FieldIr>),
}

/// One routine with its client method.
pub(crate) struct ClientRoutine<'a> {
    pub(crate) ir: &'a FunctionIr,
    /// The PostgreSQL types of all its arguments, which name the overload in
    /// a call.
    pub(crate) arg_types: Vec<String>,
    pub(crate) args: Vec<RoutineArg<'a>>,
    pub(crate) returns: RoutineReturn,
}

impl ClientRoutine<'_> {
    /// The arguments a call must pass.
    pub(crate) fn required_args(&self) -> impl Iterator<Item = &RoutineArg<'_>> {
        self.args.iter().filter(|arg| arg.required)
    }

    /// The arguments a call may leave out.
    pub(crate) fn optional_args(&self) -> impl Iterator<Item = &RoutineArg<'_>> {
        self.args.iter().filter(|arg| !arg.required)
    }

    /// The model whose reads can take their rows from this function: the one
    /// whose rows it returns.
    pub(crate) fn source_model(&self) -> Option<&str> {
        match &self.returns {
            RoutineReturn::Rows { model, .. } => Some(model),
            _ => None,
        }
    }
}

/// The routines a client method calls: one, or the overloads the language
/// tells apart.
pub(crate) struct RoutineMethod<'a> {
    /// The method name in the client's convention, before the language
    /// escapes a keyword.
    pub(crate) name: String,
    pub(crate) overloads: Vec<ClientRoutine<'a>>,
}

impl RoutineMethod<'_> {
    /// Whether an overload returns a model's rows, so the method also builds
    /// the `source` of that model's reads.
    pub(crate) fn has_sources(&self) -> bool {
        self.overloads
            .iter()
            .any(|routine| routine.source_model().is_some())
    }
}

/// The routines of a schema a client has methods for.
#[derive(Default)]
pub(crate) struct ClientRoutines<'a> {
    pub(crate) functions: Vec<RoutineMethod<'a>>,
    pub(crate) procedures: Vec<RoutineMethod<'a>>,
    /// Why a routine has no method, one line each.
    pub(crate) warnings: Vec<String>,
}

impl ClientRoutines<'_> {
    pub(crate) fn is_empty(&self) -> bool {
        self.functions.is_empty() && self.procedures.is_empty()
    }
}

/// The routines of `ir` the client of `provider` calls, grouped by method
/// name in declaration order. Trigger functions have no method; a routine
/// that takes a model's rows as an argument has none either, and says so.
pub(crate) fn client_routines(ir: &SchemaIr, provider: ClientProvider) -> ClientRoutines<'_> {
    let mut routines = ClientRoutines::default();
    for routine in ir.functions.iter().filter(|r| r.is_client_callable()) {
        if let Some(arg) = routine
            .args
            .iter()
            .find(|arg| matches!(arg.ty, FunctionTypeIr::Rows { .. }))
        {
            routines.warnings.push(format!(
                "{} {} has no method in the client: its argument '{}' is a row of a table; call \
                 it with raw SQL",
                routine.kind.keyword(),
                signature(routine),
                arg.name
            ));
            continue;
        }
        let client_routine = ClientRoutine {
            ir: routine,
            arg_types: routine
                .args
                .iter()
                .map(|arg| arg.ty.postgres_type())
                .collect(),
            args: routine
                .args
                .iter()
                .map(|arg| RoutineArg {
                    name: &arg.name,
                    required: arg.default.is_none(),
                    field: signature_field(ir, &arg.name, &arg.ty),
                })
                .collect(),
            returns: match &routine.returns {
                None | Some(FunctionTypeIr::Void | FunctionTypeIr::Trigger) => {
                    RoutineReturn::Nothing
                }
                Some(FunctionTypeIr::Rows { model, array, .. }) => RoutineReturn::Rows {
                    model: model.clone(),
                    many: *array,
                },
                Some(ty) => RoutineReturn::Value(Box::new(signature_field(ir, "value", ty))),
            },
        };
        let methods = match routine.kind {
            RoutineKind::Function => &mut routines.functions,
            RoutineKind::Procedure => &mut routines.procedures,
        };
        let name = routine.client_method_name(provider);
        match methods.iter_mut().find(|method| method.name == name) {
            Some(method) => method.overloads.push(client_routine),
            None => methods.push(RoutineMethod {
                name,
                overloads: vec![client_routine],
            }),
        }
    }
    routines.functions.sort_by(|a, b| a.name.cmp(&b.name));
    routines.procedures.sort_by(|a, b| a.name.cmp(&b.name));
    routines
}

/// The client members the routines of `ir` take: `functions` when it has a
/// function a client calls, `procedures` when it has such a procedure. A
/// model delegate does not take a name in use.
pub(crate) fn routine_namespaces(ir: &SchemaIr) -> Vec<&'static str> {
    let routines = client_routines(ir, ClientProvider::Python);
    let mut namespaces = Vec::new();
    if !routines.functions.is_empty() {
        namespaces.push("functions");
    }
    if !routines.procedures.is_empty() {
        namespaces.push("procedures");
    }
    namespaces
}

/// The models whose reads can take their rows from a function the client
/// calls.
pub(crate) fn source_models(ir: &SchemaIr) -> std::collections::BTreeSet<String> {
    client_routines(ir, ClientProvider::Python)
        .functions
        .iter()
        .flat_map(|method| &method.overloads)
        .filter_map(|routine| routine.source_model().map(str::to_string))
        .collect()
}

/// `name(Type, Type)` as the schema spells the routine.
pub(crate) fn signature(routine: &FunctionIr) -> String {
    format!(
        "{}({})",
        routine.name,
        routine
            .args
            .iter()
            .map(|arg| arg.ty.postgres_type())
            .collect::<Vec<_>>()
            .join(", ")
    )
}

/// A type of a signature as a nullable field: a scalar, an enum or a
/// composite as such, a SQL type as its text.
fn signature_field(ir: &SchemaIr, name: &str, ty: &FunctionTypeIr) -> FieldIr {
    let (field_type, is_array) = match ty {
        FunctionTypeIr::Scalar { scalar, array } => (ResolvedFieldType::Scalar(*scalar), *array),
        FunctionTypeIr::Enum { db_name, array } => {
            match ir.enums.values().find(|decl| decl.db_name == *db_name) {
                Some(decl) => (
                    ResolvedFieldType::Enum {
                        enum_name: decl.logical_name.clone(),
                        db_name: decl.db_name.clone(),
                        variants: decl.variants.clone(),
                        variant_mappings: decl.variant_mappings.clone(),
                    },
                    *array,
                ),
                None => (ResolvedFieldType::Scalar(ScalarType::String), *array),
            }
        }
        FunctionTypeIr::Composite { db_name, array } => {
            match ir
                .composite_types
                .values()
                .find(|decl| decl.db_name == *db_name)
            {
                Some(decl) => (
                    ResolvedFieldType::CompositeType {
                        type_name: decl.logical_name.clone(),
                        db_name: decl.db_name.clone(),
                    },
                    *array,
                ),
                None => (ResolvedFieldType::Scalar(ScalarType::Json), *array),
            }
        }
        FunctionTypeIr::Sql(_)
        | FunctionTypeIr::Rows { .. }
        | FunctionTypeIr::Trigger
        | FunctionTypeIr::Void => (ResolvedFieldType::Scalar(ScalarType::String), false),
    };
    FieldIr {
        logical_name: name.to_string(),
        db_name: name.to_string(),
        field_type,
        is_required: false,
        is_array,
        storage_strategy: None,
        default_value: None,
        is_unique: false,
        is_updated_at: false,
        computed: None,
        check: None,
        is_ignored: false,
        is_omitted: false,
        span: nautilus_schema::Span::new(0, 0),
    }
}

#[cfg(test)]
mod tests {
    use nautilus_schema::ir::{ClientProvider, SchemaIr};
    use nautilus_schema::validate_schema_source;

    use super::{client_routines, routine_namespaces};
    use crate::extension_types::ExtensionRegistry;

    const SCHEMA: &str = include_str!("../tests/fixtures/schemas/routines.nautilus");

    fn validate(source: &str) -> SchemaIr {
        validate_schema_source(source)
            .expect("validation failed")
            .ir
    }

    /// The fixture with every client name distinct, as the Rust client needs.
    fn rust_schema() -> SchemaIr {
        validate(
            &SCHEMA
                .replace(
                    "function find(x Int, y Int)",
                    "#[client_name(find_two)]\nfunction find(x Int, y Int)",
                )
                .replace(
                    "function titled(prefix String, wanted Mood)",
                    "#[client_name(titled_with_mood)]\nfunction titled(prefix String, wanted Mood)",
                )
                .replace(
                    "function titled(n Int)",
                    "#[client_name(titled_int)]\nfunction titled(n Int)",
                ),
        )
    }

    /// `source` with a Java generator block, which Java generation needs.
    fn java_schema(source: &str) -> SchemaIr {
        validate(&format!(
            r#"{source}
generator client {{
  provider    = "nautilus-client-java"
  output      = "./generated-java"
  package     = "com.acme.db"
  group_id    = "com.acme"
  artifact_id = "db-client"
}}
"#
        ))
    }

    fn snapshot(name: &str, code: &str) {
        insta::with_settings!({snapshot_path => "../tests/snapshots"}, {
            insta::assert_snapshot!(name, code.replace("\r\n", "\n"));
        });
    }

    fn method_names(methods: &[super::RoutineMethod<'_>]) -> Vec<(String, usize)> {
        methods
            .iter()
            .map(|method| (method.name.clone(), method.overloads.len()))
            .collect()
    }

    #[test]
    fn routines_are_grouped_by_client_method_name() {
        let ir = validate(SCHEMA);
        let routines = client_routines(&ir, ClientProvider::Python);
        let functions = method_names(&routines.functions);
        assert_eq!(
            functions,
            [
                ("address", 1),
                ("find", 2),
                ("find_text", 1),
                ("keywords", 1),
                ("later", 1),
                ("moods", 1),
                ("nothing", 1),
                ("post", 1),
                ("posts_by_mood", 1),
                ("street", 1),
                ("titled", 3),
                ("total", 1),
                ("words", 1),
            ]
            .map(|(name, count)| (name.to_string(), count))
        );
        assert_eq!(
            method_names(&routines.procedures),
            [
                ("add_and_commit".to_string(), 1),
                ("add_post".to_string(), 1)
            ]
        );
        let find = &routines.functions[1];
        assert_eq!(find.overloads[0].arg_types, ["integer"]);
        assert_eq!(find.overloads[1].arg_types, ["integer", "integer"]);

        let posts_by_mood = &routines.functions[8].overloads[0];
        assert_eq!(
            posts_by_mood
                .required_args()
                .map(|arg| arg.name)
                .collect::<Vec<_>>(),
            ["wanted"]
        );
        assert_eq!(
            posts_by_mood
                .optional_args()
                .map(|arg| arg.name)
                .collect::<Vec<_>>(),
            ["max_rows"]
        );
    }

    #[test]
    fn a_routine_taking_table_rows_has_no_method_and_a_warning() {
        let ir = validate(SCHEMA);
        for provider in [
            ClientProvider::Rust,
            ClientProvider::Python,
            ClientProvider::JavaScript,
            ClientProvider::Java,
        ] {
            let routines = client_routines(&ir, provider);
            assert!(
                routines
                    .functions
                    .iter()
                    .all(|method| method.name != "title_of" && method.name != "titleOf")
            );
            assert_eq!(routines.warnings.len(), 1, "{:?}", routines.warnings);
            assert!(
                routines.warnings[0].starts_with("function title_of(")
                    && routines.warnings[0].contains("its argument 'p' is a row of a table"),
                "{}",
                routines.warnings[0]
            );
        }
    }

    #[test]
    fn namespaces_follow_the_routines_a_client_calls() {
        assert_eq!(
            routine_namespaces(&validate(SCHEMA)),
            ["functions", "procedures"]
        );
        let triggers_only = r#"
datasource db {
  provider = "postgresql"
  url      = env("DATABASE_URL")
}

model Post {
  id Int @id
}

#[language(plpgsql)]
function touch() Trigger {
  "BEGIN RETURN NEW; END;"
}
"#;
        let java = crate::java::generate_java_client(
            &java_schema(triggers_only),
            "schema.nautilus",
            false,
        )
        .unwrap();
        assert!(java.iter().all(
            |(path, _)| !path.ends_with("Functions.java") && !path.ends_with("Procedures.java")
        ));
        let triggers_only = validate(triggers_only);
        assert!(routine_namespaces(&triggers_only).is_empty());
        let extensions = ExtensionRegistry::from_schema(&triggers_only);
        let python = crate::python::generator::python_routines(&triggers_only);
        assert!(
            crate::python::generator::generate_python_routines(
                &triggers_only,
                &python,
                true,
                &extensions
            )
            .unwrap()
            .is_none()
        );
        let js = crate::js::generator::js_routines(&triggers_only);
        assert!(
            crate::js::generator::generate_js_routines(&triggers_only, &js, &extensions)
                .unwrap()
                .is_none()
        );
        let rust = crate::generator::rust_routines(&triggers_only);
        assert!(
            crate::generator::generate_rust_routines(&triggers_only, &rust, true, &extensions)
                .unwrap()
                .is_none()
        );
    }

    fn pairs(files: &[(String, String)]) -> Vec<(&String, &String)> {
        files.iter().map(|(path, code)| (path, code)).collect()
    }

    /// The code of the generated files whose path names `stem`.
    fn files_of<'a>(
        files: impl IntoIterator<Item = (&'a String, &'a String)>,
        stem: &str,
    ) -> String {
        files
            .into_iter()
            .filter(|(path, _)| path.to_lowercase().contains(stem))
            .map(|(_, code)| code.as_str())
            .collect()
    }

    #[test]
    fn reads_of_a_model_a_function_returns_take_a_source() {
        let ir = java_schema(&format!("{SCHEMA}\nmodel Tag {{\n  id Int @id\n}}\n"));
        let extensions = ExtensionRegistry::from_schema(&ir);

        let python =
            crate::python::generator::generate_python_model_files(&ir, true, 2, &extensions)
                .unwrap();
        let python = [pairs(&python.parts), pairs(&python.facades)].concat();
        let post = files_of(python.clone(), "post");
        assert!(
            post.contains("source: Optional[FunctionSource[Post]] = None,"),
            "{post}"
        );
        assert!(post.contains("args[\"source\"] = source.wire"), "{post}");
        assert!(!files_of(python, "tag").contains("FunctionSource"));

        let (js, dts) =
            crate::js::generator::generate_all_js_models_with_registry(&ir, &extensions).unwrap();
        let post = files_of(pairs(&dts), "post");
        assert!(
            post.contains("source?:   FunctionSource<PostModel>;"),
            "{post}"
        );
        assert!(
            post.contains("source?: FunctionSource<PostModel>;"),
            "{post}"
        );
        assert!(
            files_of(pairs(&js), "post").contains("rpcArgs['source']  = _sourceWire(args.source);")
        );
        assert!(!files_of(pairs(&dts), "tag").contains("FunctionSource"));
        assert!(!files_of(pairs(&js), "tag").contains("_sourceWire"));

        let java = crate::java::generate_java_client(&ir, "schema.nautilus", false).unwrap();
        let post = files_of(pairs(&java), "dsl/postdsl.java");
        for args in [
            "FindManyArgs",
            "CountArgs",
            "AggregateArgs",
            "ExplainArgs",
            "GroupByArgs",
        ] {
            assert!(
                post.contains(&format!(
                    "public {args} source(FunctionSource<Post> source)"
                )),
                "{args}"
            );
        }
        assert!(!files_of(pairs(&java), "dsl/tagdsl.java").contains("FunctionSource"));

        let rust = crate::generator::generate_model_files(&ir, true, &extensions).unwrap();
        let post = files_of(pairs(&rust.parts), "post");
        assert_eq!(
            post.matches("pub source: Option<nautilus_core::FunctionSource>,")
                .count(),
            3,
            "{post}"
        );
        assert!(post.contains("nautilus_core::function_source_to_protocol_json(source)"));
        assert!(!files_of(pairs(&rust.parts), "tag").contains("FunctionSource"));
    }

    #[test]
    fn python_routines() {
        let ir = validate(SCHEMA);
        let extensions = ExtensionRegistry::from_schema(&ir);
        let routines = crate::python::generator::python_routines(&ir);
        let generate = |is_async| {
            crate::python::generator::generate_python_routines(
                &ir,
                &routines,
                is_async,
                &extensions,
            )
            .unwrap()
            .unwrap()
        };
        let sync = generate(false);
        assert!(!sync.contains("async def"));
        assert!(sync.contains("def keywords(self, *, class_: Optional[str], type: Optional[str], call: Optional[str]) -> Optional[str]:"), "{sync}");
        snapshot("routines_python_async", &generate(true));
    }

    #[test]
    fn js_routines() {
        let ir = validate(SCHEMA);
        let extensions = ExtensionRegistry::from_schema(&ir);
        let routines = crate::js::generator::js_routines(&ir);
        let (js, dts) = crate::js::generator::generate_js_routines(&ir, &routines, &extensions)
            .unwrap()
            .unwrap();
        snapshot("routines_js", &js);
        snapshot("routines_dts", &dts);
    }

    #[test]
    fn java_routines() {
        let ir = java_schema(SCHEMA);
        let file = |files: &[(String, String)], name: &str| {
            files
                .iter()
                .find(|(path, _)| path.ends_with(name))
                .map(|(_, code)| code.clone())
                .unwrap_or_else(|| panic!("no {name}"))
        };
        let sync = crate::java::generate_java_client(&ir, "schema.nautilus", false).unwrap();
        snapshot(
            "routines_java_functions",
            &file(&sync, "client/Functions.java"),
        );
        snapshot(
            "routines_java_procedures",
            &file(&sync, "client/Procedures.java"),
        );
        let nautilus = file(&sync, "client/Nautilus.java");
        assert!(
            nautilus.contains("public Functions functions()"),
            "{nautilus}"
        );
        assert!(
            nautilus.contains("public Procedures procedures()"),
            "{nautilus}"
        );
        let transaction = file(&sync, "client/TransactionClient.java");
        assert!(transaction.contains("public Functions functions()"));

        let asynchronous = crate::java::generate_java_client(&ir, "schema.nautilus", true).unwrap();
        let functions = file(&asynchronous, "client/Functions.java");
        assert!(
            functions.contains("public CompletableFuture<List<Post>> postsByMood(Mood wanted)"),
            "{functions}"
        );
    }

    #[test]
    fn rust_routines() {
        let ir = rust_schema();
        let extensions = ExtensionRegistry::from_schema(&ir);
        let routines = crate::generator::rust_routines(&ir);
        let generate = |is_async| {
            crate::generator::generate_rust_routines(&ir, &routines, is_async, &extensions)
                .unwrap()
                .unwrap()
        };
        let sync = generate(false);
        assert!(!sync.contains("async fn exec"));
        assert!(!sync.contains("IntoFuture"));
        assert!(sync.contains("tokio::task::block_in_place"));
        snapshot("routines_rust_async", &generate(true));
    }
}
