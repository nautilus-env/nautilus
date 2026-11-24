//! Contracts of the two row formats: which version writes which, and how a
//! version 2 row set maps back onto the objects of version 1.

use nautilus_protocol::*;
use serde_json::json;

#[test]
fn version_1_writes_keyed_rows_and_version_2_compact_ones() {
    assert_eq!(RowFormat::for_version(1), RowFormat::Keyed);
    assert_eq!(RowFormat::for_version(2), RowFormat::Compact);
    assert_eq!(RowFormat::for_version(PROTOCOL_VERSION), RowFormat::Compact);
    assert_eq!(
        RowFormat::for_version(MIN_PROTOCOL_VERSION),
        RowFormat::Keyed
    );
}

#[test]
fn a_row_set_names_plain_columns_by_string_and_includes_by_object() {
    let rows: RowSet = serde_json::from_value(json!({
        "columns": [
            "User__id",
            { "name": "posts_json", "many": true, "columns": ["id", "title"] }
        ],
        "rows": [[1, [[1, "First"]]]]
    }))
    .unwrap();

    assert_eq!(
        rows.columns,
        vec![
            RowColumn::Value("User__id".to_string()),
            RowColumn::Include(IncludeColumn {
                name: "posts_json".to_string(),
                many: true,
                columns: vec![
                    RowColumn::Value("id".to_string()),
                    RowColumn::Value("title".to_string()),
                ],
            }),
        ]
    );
    assert_eq!(
        serde_json::to_string(&rows).unwrap(),
        r#"{"columns":["User__id",{"name":"posts_json","many":true,"columns":["id","title"]}],"rows":[[1,[[1,"First"]]]]}"#
    );
}

#[test]
fn into_keyed_gives_back_the_objects_of_version_1() {
    let rows: RowSet = serde_json::from_value(json!({
        "columns": [
            "posts__id",
            "posts__title",
            {
                "name": "author_json",
                "many": false,
                "columns": [
                    "id",
                    "name",
                    { "name": "posts_json", "many": true, "columns": ["id", "title"] }
                ]
            }
        ],
        "rows": [
            [1, "First", [1, "Alice", [[1, "First"], [2, "Second"]]]],
            [3, "Orphan", null],
            [4, "Lonely", [2, null, []]]
        ]
    }))
    .unwrap();

    let keyed = rows.into_keyed().unwrap();

    assert_eq!(
        serde_json::to_string(&keyed).unwrap(),
        concat!(
            r#"[{"posts__id":1,"posts__title":"First","author_json":{"id":1,"name":"Alice","#,
            r#""posts_json":[{"id":1,"title":"First"},{"id":2,"title":"Second"}]}},"#,
            r#"{"posts__id":3,"posts__title":"Orphan","author_json":null},"#,
            r#"{"posts__id":4,"posts__title":"Lonely","author_json":{"id":2,"name":null,"posts_json":[]}}]"#,
        )
    );
}

#[test]
fn an_empty_row_set_has_no_rows_to_key() {
    let rows: RowSet = serde_json::from_value(json!({ "columns": [], "rows": [] })).unwrap();
    assert_eq!(rows.into_keyed().unwrap(), Vec::<serde_json::Value>::new());
}

#[test]
fn into_keyed_refuses_rows_that_do_not_match_their_columns() {
    let short: RowSet =
        serde_json::from_value(json!({ "columns": ["a", "b"], "rows": [[1]] })).unwrap();
    assert_eq!(
        short.into_keyed().unwrap_err().to_string(),
        "Serialization error: a row has 1 cells for 2 columns"
    );

    let scalar_child: RowSet = serde_json::from_value(json!({
        "columns": [{ "name": "posts_json", "many": true, "columns": ["id"] }],
        "rows": [[[7]]]
    }))
    .unwrap();
    assert_eq!(
        scalar_child.into_keyed().unwrap_err().to_string(),
        "Serialization error: include column 'posts_json' holds 7 instead of child rows"
    );

    let object_child: RowSet = serde_json::from_value(json!({
        "columns": [{ "name": "author_json", "many": false, "columns": ["id"] }],
        "rows": [[{ "id": 1 }]]
    }))
    .unwrap();
    assert!(object_child.into_keyed().is_err());
}
