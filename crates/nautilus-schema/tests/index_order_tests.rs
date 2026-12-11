//! The key order of an `@@index` field: `createdAt(sort: Desc, nulls: Last)`.

use nautilus_schema::analysis::{references, rename};
use nautilus_schema::ast::{Declaration, ModelAttribute, NullsOrder, SortOrder};
use nautilus_schema::ir::IndexColumnOrder;
use nautilus_schema::{
    completion, format_schema, hover, parse_schema_source, validate_schema_source,
};

fn with_provider(provider: &str, body: &str) -> String {
    format!(
        "datasource db {{\n  provider = \"{provider}\"\n  url      = env(\"DATABASE_URL\")\n}}\n\n{body}"
    )
}

const POST: &str = r#"model Post {
  id          Int       @id
  authorId    Int
  createdAt   DateTime
  publishedAt DateTime?

  @@index([authorId, createdAt(sort: Desc)])
  @@index([publishedAt(sort: Desc, nulls: Last)])
}
"#;

fn error_of(source: &str) -> String {
    validate_schema_source(source).unwrap_err().to_string()
}

fn index_orders(source: &str) -> Vec<Vec<IndexColumnOrder>> {
    let ir = validate_schema_source(source).unwrap().ir;
    let model = ir.models.values().next().unwrap();
    model
        .indexes
        .iter()
        .map(|index| {
            (0..index.fields.len())
                .map(|i| IndexColumnOrder::at(&index.orders, i))
                .collect()
        })
        .collect()
}

#[test]
fn the_parser_keeps_the_order_as_written() {
    let schema = parse_schema_source(
        "model Post {\n  id Int @id\n  a Int\n  b Int\n  @@index([a(sort: Asc), b(nulls: First, sort: Desc)], map: \"x\")\n}",
    )
    .unwrap();
    let Declaration::Model(model) = &schema.declarations[0] else {
        panic!("expected a model");
    };
    let Some(ModelAttribute::Index { fields, orders, .. }) = model.attributes.first() else {
        panic!("expected @@index");
    };
    assert_eq!(fields.len(), 2);
    assert_eq!(orders.len(), 2);
    assert_eq!(orders[0].sort, Some(SortOrder::Asc));
    assert_eq!(orders[0].nulls, None);
    assert_eq!(orders[1].sort, Some(SortOrder::Desc));
    assert_eq!(orders[1].nulls, Some(NullsOrder::First));
    assert!(orders[1].span.is_some());
}

#[test]
fn the_parser_rejects_unknown_and_repeated_arguments() {
    for (written, expected) in [
        ("a(sort: Down)", "Unknown sort order 'Down'"),
        ("a(nulls: Never)", "Unknown nulls order 'Never'"),
        ("a(order: Desc)", "Unknown @@index field argument: 'order'"),
        (
            "a(sort: Desc, sort: Asc)",
            "Duplicate @@index field argument: 'sort'",
        ),
    ] {
        let source = format!("model T {{\n  id Int @id\n  a Int\n  @@index([{written}])\n}}");
        let error = parse_schema_source(&source).unwrap_err().to_string();
        assert!(error.contains(expected), "{written}: {error}");
    }
}

#[test]
fn the_ir_keeps_only_the_non_default_nulls_position() {
    let source = with_provider(
        "postgresql",
        r#"model T {
  id Int @id
  a  Int
  @@index([a], map: "plain")
  @@index([a(sort: Asc, nulls: Last)], map: "asc_last")
  @@index([a(sort: Desc, nulls: First)], map: "desc_first")
  @@index([a(sort: Desc, nulls: Last)], map: "desc_last")
  @@index([a(nulls: First)], map: "asc_first")
}
"#,
    );
    let asc = IndexColumnOrder::default();
    let desc = IndexColumnOrder {
        sort: SortOrder::Desc,
        nulls: None,
    };
    assert_eq!(
        index_orders(&source),
        vec![
            vec![asc],
            vec![asc],
            vec![desc],
            vec![IndexColumnOrder {
                sort: SortOrder::Desc,
                nulls: Some(NullsOrder::Last),
            }],
            vec![IndexColumnOrder {
                sort: SortOrder::Asc,
                nulls: Some(NullsOrder::First),
            }],
        ]
    );
}

#[test]
fn every_provider_takes_sort() {
    for provider in ["postgresql", "mysql", "sqlite"] {
        let source = with_provider(
            provider,
            "model T {\n  id Int @id\n  a  Int\n  @@index([a(sort: Desc)])\n}\n",
        );
        let orders = index_orders(&source);
        assert_eq!(orders[0][0].sort, SortOrder::Desc, "{provider}");
    }
}

#[test]
fn nulls_is_postgresql_only() {
    validate_schema_source(&with_provider("postgresql", POST)).unwrap();
    for provider in ["mysql", "sqlite"] {
        let error = error_of(&with_provider(provider, POST));
        assert!(
            error.contains(&format!(
                "`nulls:` is not supported by provider '{provider}'"
            )),
            "{provider}: {error}"
        );
    }
}

#[test]
fn an_order_needs_a_btree_index() {
    for (provider, index) in [
        ("postgresql", "@@index([tags(sort: Desc)], type: Gin)"),
        ("postgresql", "@@index([a(sort: Asc)], type: Hash)"),
        ("postgresql", "@@index([a(nulls: First)], type: Brin)"),
        ("mysql", "@@index([body(sort: Desc)], type: FullText)"),
    ] {
        let source = with_provider(
            provider,
            &format!(
                "model T {{\n  id   Int    @id\n  a    Int\n  body String\n  tags String[]\n  {index}\n}}\n"
            ),
        );
        let error = error_of(&source);
        assert!(
            error.contains("`sort:` and `nulls:` need a BTree index"),
            "{index}: {error}"
        );
    }

    let source = with_provider(
        "postgresql",
        "model T {\n  id Int @id\n  a  Int\n  @@index([a(sort: Desc)], type: BTree)\n}\n",
    );
    validate_schema_source(&source).unwrap();
}

#[test]
fn indexes_differing_only_in_order_need_a_map() {
    let colliding = with_provider(
        "postgresql",
        "model T {\n  id Int @id\n  a  Int\n  b  Int\n  @@index([a, b])\n  @@index([b, a(sort: Desc)])\n}\n",
    );
    let error = error_of(&colliding);
    assert!(
        error.contains("Two @@index in model 'T' cover the same fields"),
        "{error}"
    );

    let named = with_provider(
        "postgresql",
        "model T {\n  id Int @id\n  a  Int\n  b  Int\n  @@index([a, b])\n  @@index([b, a(sort: Desc)], map: \"t_b_a_desc\")\n}\n",
    );
    validate_schema_source(&named).unwrap();

    let without_order = with_provider(
        "postgresql",
        "model T {\n  id Int @id\n  a  Int\n  @@index([a])\n  @@index([a])\n}\n",
    );
    validate_schema_source(&without_order).unwrap();

    let same_index = with_provider(
        "postgresql",
        "model T {\n  id Int @id\n  a  Int\n  @@index([a])\n  @@index([a(sort: Asc, nulls: Last)])\n}\n",
    );
    validate_schema_source(&same_index).unwrap();
}

#[test]
fn indexes_on_the_same_fields_that_differ_in_anything_need_a_map() {
    let model = |indexes: &str| {
        format!("model T {{\n  id Int @id\n  a  Int\n  b  Int\n  ok Boolean\n{indexes}}}\n")
    };
    for provider in ["postgresql", "mysql", "sqlite"] {
        let reordered = with_provider(provider, &model("  @@index([a, b])\n  @@index([b, a])\n"));
        let error = error_of(&reordered);
        assert!(
            error.contains("Two @@index in model 'T' cover the same fields"),
            "{provider}: {error}"
        );

        let named = with_provider(
            provider,
            &model("  @@index([a, b])\n  @@index([b, a], map: \"t_b_a\")\n"),
        );
        validate_schema_source(&named).unwrap();
    }

    for indexes in [
        "  @@index([a, b])\n  @@index([a, b], type: Hash)\n",
        "  @@index([a, b])\n  @@index([a, b], where: \"ok\")\n",
        "  @@index([a, b], where: ok = true)\n  @@index([a, b], where: ok = false)\n",
    ] {
        let error = error_of(&with_provider("postgresql", &model(indexes)));
        assert!(
            error.contains("Two @@index in model 'T' cover the same fields"),
            "{indexes}: {error}"
        );
    }

    for indexes in [
        "  @@index([a, b])\n  @@index([a, b], type: BTree)\n",
        "  @@index([a, b], where: ok = true)\n  @@index([a, b], where: ok = true)\n",
        "  @@index([a, b], type: Hash)\n  @@index([a, b], type: Hash)\n",
    ] {
        validate_schema_source(&with_provider("postgresql", &model(indexes)))
            .unwrap_or_else(|e| panic!("{indexes}: {e}"));
    }
}

#[test]
fn the_formatter_writes_the_order_back() {
    let source = with_provider(
        "postgresql",
        r#"model Post {
  id        Int      @id
  createdAt DateTime
  title     String
  @@index([title(sort:Asc),createdAt( nulls : Last , sort : Desc )])
}
"#,
    );
    let outcome = validate_schema_source(&source).unwrap();
    let formatted = format_schema(&outcome.ast, &source);
    assert!(
        formatted.contains("@@index([title(sort: Asc), createdAt(sort: Desc, nulls: Last)])"),
        "{formatted}"
    );
    let again = validate_schema_source(&formatted).unwrap();
    assert_eq!(format_schema(&again.ast, &formatted), formatted);
}

#[test]
fn completion_inside_a_field_offers_the_order_arguments() {
    let labels = |source: &str| -> Vec<String> {
        let offset = source.find("createdAt(").unwrap() + "createdAt(".len();
        completion(source, offset)
            .into_iter()
            .map(|item| item.label)
            .collect()
    };
    let body =
        "model Post {\n  id Int @id\n  createdAt DateTime\n  @@index([id, createdAt()])\n}\n";

    let postgres = labels(&with_provider("postgresql", body));
    for expected in ["sort: Asc", "sort: Desc", "nulls: First", "nulls: Last"] {
        assert!(postgres.iter().any(|l| l == expected), "{postgres:?}");
    }
    assert!(
        !postgres.iter().any(|l| l.starts_with("type:")),
        "{postgres:?}"
    );

    let mysql = labels(&with_provider("mysql", body));
    assert!(mysql.iter().any(|l| l == "sort: Desc"), "{mysql:?}");
    assert!(!mysql.iter().any(|l| l.starts_with("nulls:")), "{mysql:?}");

    let source = with_provider(
        "postgresql",
        "model Post {\n  id Int @id\n  createdAt DateTime\n  @@index([id, createdAt(sort: Desc)], )\n}\n",
    );
    let offset = source.find("], ").unwrap() + "], ".len();
    let after_list: Vec<String> = completion(&source, offset)
        .into_iter()
        .map(|item| item.label)
        .collect();
    assert!(
        after_list.iter().any(|l| l.starts_with("type:")),
        "{after_list:?}"
    );
    assert!(
        !after_list.iter().any(|l| l.starts_with("sort:")),
        "{after_list:?}"
    );
}

#[test]
fn hover_shows_the_order() {
    let source = with_provider("postgresql", POST);
    let offset = source.find("model Post").unwrap() + "model ".len();
    let info = hover(&source, offset).expect("hover on the model");
    assert!(
        info.content
            .contains("@@index([authorId, createdAt(sort: Desc)])"),
        "{}",
        info.content
    );
    assert!(
        info.content
            .contains("@@index([publishedAt(sort: Desc, nulls: Last)])"),
        "{}",
        info.content
    );
}

#[test]
fn rename_and_references_see_a_field_with_an_order() {
    let source = with_provider("postgresql", POST);
    let declaration = source.find("createdAt   DateTime").unwrap();
    let found = references(&source, declaration).expect("references of createdAt");
    let mention = source.find("createdAt(sort").unwrap();
    assert!(
        found.references.iter().any(|span| span.start == mention),
        "{:?}",
        found.references
    );

    let edits = rename(&source, declaration, "postedAt").unwrap();
    let mut renamed = source.clone();
    let mut edits = edits;
    edits.sort_by_key(|edit| std::cmp::Reverse(edit.span.start));
    for edit in edits {
        renamed.replace_range(edit.span.start..edit.span.end, &edit.new_text);
    }
    assert!(
        renamed.contains("@@index([authorId, postedAt(sort: Desc)])"),
        "{renamed}"
    );
    validate_schema_source(&renamed).unwrap();
}
