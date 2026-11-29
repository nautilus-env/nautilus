//! Rows with the children their relation includes loaded.
//!
//! A child row stays the [`Row`] its query decoded until the result is
//! written: the serializer writes it straight out in either row format, and
//! rows that share a key share its children instead of each holding a copy.
//! Only an embedded caller, which reads include columns as JSON, has the
//! children turned into JSON objects, once, by [`HydratedRows::into_rows`].

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use nautilus_connector::Row;
use nautilus_core::Value;
use nautilus_schema::ir::ModelIr;
use serde_json::{Map, Value as JsonValue};

/// Rows of one model and, for each relation include, the children it loaded
/// for them.
#[derive(Debug, Default)]
pub struct HydratedRows {
    rows: Vec<Row>,
    includes: Vec<IncludeChildren>,
}

impl HydratedRows {
    /// Rows without includes.
    pub fn flat(rows: Vec<Row>) -> Self {
        Self {
            rows,
            includes: Vec::new(),
        }
    }

    /// Rows with the children of `includes`, each of which holds the children
    /// of every one of `rows`.
    pub fn new(rows: Vec<Row>, includes: Vec<IncludeChildren>) -> Self {
        debug_assert!(
            includes
                .iter()
                .all(|include| include.ranges.len() == rows.len())
        );
        Self { rows, includes }
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub(crate) fn includes(&self) -> &[IncludeChildren] {
        &self.includes
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Drop the columns named `columns` from every row, once nothing needs
    /// them any more.
    pub(crate) fn drop_columns(&mut self, columns: &[String]) {
        if columns.is_empty() {
            return;
        }
        for row in &mut self.rows {
            row.retain_columns(|name| !columns.iter().any(|column| column == name));
        }
    }

    /// Add `other` after these rows. Both must come from the same query
    /// shape: the same includes, in the same order.
    pub(crate) fn append(&mut self, other: HydratedRows) {
        debug_assert_eq!(self.includes.len(), other.includes.len());
        self.rows.extend(other.rows);
        for (include, more) in self.includes.iter_mut().zip(other.includes) {
            include.append(more);
        }
    }

    /// The rows with each include's children in a `<field>_json` column after
    /// the others, as JSON: an array of child objects for a to-many include,
    /// one child object or `NULL` for a to-one include. A child object is keyed
    /// by field name and carries its own includes the same way.
    pub fn into_rows(self) -> Vec<Row> {
        let Self { mut rows, includes } = self;
        for include in includes {
            let column: Arc<str> = Arc::from(include.column.as_str());
            for (row, cell) in rows.iter_mut().zip(include.into_json_cells()) {
                let value = match cell {
                    JsonValue::Null => Value::Null,
                    children => Value::Json(children),
                };
                row.push_column(Arc::clone(&column), value);
            }
        }
        rows
    }

    /// Each row as the JSON object [`into_rows`](Self::into_rows) gives a
    /// child: `fields` under their names, then the includes.
    fn into_objects(self, fields: &[ChildField]) -> Vec<JsonValue> {
        let Self { rows, includes } = self;
        let mut objects: Vec<Map<String, JsonValue>> = rows
            .iter()
            .map(|row| {
                let mut object = Map::with_capacity(fields.len() + includes.len());
                for field in fields {
                    if let Some(value) = field.value_in(row) {
                        object.insert(field.name.clone(), value.to_json_plain());
                    }
                }
                object
            })
            .collect();
        for include in includes {
            let column = include.column.clone();
            for (object, cell) in objects.iter_mut().zip(include.into_json_cells()) {
                object.insert(column.clone(), cell);
            }
        }
        objects.into_iter().map(JsonValue::Object).collect()
    }
}

/// A scalar column of child rows and the field name it is written under.
#[derive(Debug, Clone)]
pub struct ChildField {
    /// The column's name in the child rows, `{table}__{column}`.
    alias: String,
    name: String,
    /// Where the column sits in the first child row; the other rows of the
    /// same query hold it in the same place.
    position: Option<usize>,
}

impl ChildField {
    pub fn new(alias: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            alias: alias.into(),
            name: name.into(),
            position: None,
        }
    }

    /// The scalar fields of `model`, in declaration order.
    pub fn for_model(model: &ModelIr) -> Vec<Self> {
        model
            .scalar_fields()
            .map(|field| {
                Self::new(
                    format!("{}__{}", model.db_name, field.db_name),
                    field.logical_name.clone(),
                )
            })
            .collect()
    }

    /// The field name the value is written under.
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// This column's value in `row`, if the row has it.
    pub(crate) fn value_in<'r>(&self, row: &'r Row) -> Option<&'r Value> {
        column_value(row, &self.alias, self.position)
    }
}

/// Where column `name` sits in `row`.
pub(crate) fn column_position(row: Option<&Row>, name: &str) -> Option<usize> {
    row?.iter().position(|(column, _)| column == name)
}

/// The value of column `name` in `row`, read at `position` when the row holds
/// it there and looked up by name otherwise.
pub(crate) fn column_value<'r>(
    row: &'r Row,
    name: &str,
    position: Option<usize>,
) -> Option<&'r Value> {
    if let Some((column, value)) = position.and_then(|index| row.columns().get(index))
        && column.as_ref() == name
    {
        return Some(value);
    }
    row.get(name)
}

/// Lightweight grouping key derived from a PK/FK `Value` without rendering it
/// to JSON. Integer widths are normalized so `I32(5)` and `I64(5)` group
/// together, matching the historic JSON-string key behavior.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum GroupKey {
    Int(i64),
    Uuid(uuid::Uuid),
    Str(String),
}

/// Stable key for grouping by a SQL value. PKs are I32/I64/Uuid/String in
/// real schemas; anything else falls back to its plain-JSON rendering.
pub fn group_key(value: &Value) -> GroupKey {
    match value {
        Value::I32(v) => GroupKey::Int(i64::from(*v)),
        Value::I64(v) => GroupKey::Int(*v),
        Value::Uuid(v) => GroupKey::Uuid(*v),
        Value::String(v) => GroupKey::Str(v.clone()),
        Value::Enum { value, .. } => GroupKey::Str(value.clone()),
        Value::MappedEnum(value) => GroupKey::Str(value.db_label.clone()),
        other => GroupKey::Str(other.to_json_plain().to_string()),
    }
}

/// The children one relation include loaded for the rows of a
/// [`HydratedRows`].
#[derive(Debug)]
pub struct IncludeChildren {
    /// `<field>_json`, the column the children are written under.
    column: String,
    /// To-many: each row has a list of children; to-one: at most one child.
    many: bool,
    fields: Vec<ChildField>,
    children: HydratedRows,
    /// Indices into `children.rows`, the children of each row next to each
    /// other.
    members: Vec<usize>,
    /// For each row, the range of `members` that holds its children.
    ranges: Vec<Range<usize>>,
}

impl IncludeChildren {
    /// The include `column` for no rows yet. `children` holds no rows, only
    /// the includes the child rows carry.
    pub fn new(
        column: impl Into<String>,
        many: bool,
        fields: Vec<ChildField>,
        children: HydratedRows,
    ) -> Self {
        let mut include = Self {
            column: column.into(),
            many,
            fields,
            children,
            members: Vec::new(),
            ranges: Vec::new(),
        };
        include.locate_fields();
        include
    }

    /// The include `column` for rows whose keys are `keys`, `None` for a row
    /// without one: each row gets the children whose `child_key` column holds
    /// its key, in the order of `children`, and a to-one include the first of
    /// them. Rows with the same key share their children.
    pub fn grouped(
        column: impl Into<String>,
        many: bool,
        fields: Vec<ChildField>,
        children: HydratedRows,
        child_key: &str,
        keys: &[Option<GroupKey>],
    ) -> Self {
        let mut slots: HashMap<&GroupKey, usize> = HashMap::with_capacity(keys.len());
        for key in keys.iter().flatten() {
            let next = slots.len();
            slots.entry(key).or_insert(next);
        }

        let key_position = column_position(children.rows.first(), child_key);
        let mut counts = vec![0usize; slots.len()];
        let child_slots: Vec<Option<usize>> = children
            .rows
            .iter()
            .map(|row| {
                let slot = column_value(row, child_key, key_position)
                    .filter(|value| !matches!(value, Value::Null))
                    .and_then(|value| slots.get(&group_key(value)).copied())
                    .filter(|&slot| many || counts[slot] == 0)?;
                counts[slot] += 1;
                Some(slot)
            })
            .collect();

        let mut starts = Vec::with_capacity(counts.len());
        let mut total = 0;
        for count in &counts {
            starts.push(total);
            total += count;
        }
        let mut members = vec![0; total];
        let mut next = starts.clone();
        for (child, slot) in child_slots.into_iter().enumerate() {
            if let Some(slot) = slot {
                members[next[slot]] = child;
                next[slot] += 1;
            }
        }

        let ranges = keys
            .iter()
            .map(|key| match key.as_ref().and_then(|key| slots.get(key)) {
                Some(&slot) => starts[slot]..starts[slot] + counts[slot],
                None => 0..0,
            })
            .collect();

        let mut include = Self {
            column: column.into(),
            many,
            fields,
            children,
            members,
            ranges,
        };
        include.locate_fields();
        include
    }

    /// Add a row whose children are `children`, rows of the child query (a
    /// to-one include keeps the first); `None` for a row without children.
    pub(crate) fn push_row(&mut self, children: Option<HydratedRows>) {
        let start = self.members.len();
        if let Some(children) = children {
            let first = self.children.len();
            let count = if self.many {
                children.len()
            } else {
                children.len().min(1)
            };
            self.children.append(children);
            self.members.extend(first..first + count);
            if first == 0 {
                self.locate_fields();
            }
        }
        self.ranges.push(start..self.members.len());
    }

    fn append(&mut self, other: IncludeChildren) {
        debug_assert_eq!(self.column, other.column);
        let child_offset = self.children.len();
        let member_offset = self.members.len();
        self.children.append(other.children);
        self.members
            .extend(other.members.into_iter().map(|child| child + child_offset));
        self.ranges.extend(
            other
                .ranges
                .into_iter()
                .map(|range| range.start + member_offset..range.end + member_offset),
        );
        if child_offset == 0 {
            self.locate_fields();
        }
    }

    fn locate_fields(&mut self) {
        let first = self.children.rows.first();
        for field in &mut self.fields {
            field.position = column_position(first, &field.alias);
        }
    }

    pub(crate) fn column(&self) -> &str {
        &self.column
    }

    pub(crate) fn many(&self) -> bool {
        self.many
    }

    pub(crate) fn fields(&self) -> &[ChildField] {
        &self.fields
    }

    pub(crate) fn children(&self) -> &HydratedRows {
        &self.children
    }

    /// The indices in [`children`](Self::children) of the children of row
    /// `row`.
    pub(crate) fn children_of(&self, row: usize) -> &[usize] {
        &self.members[self.ranges[row].clone()]
    }

    /// Each row's children as [`HydratedRows::into_rows`] writes them. A
    /// child shared by several rows is copied for all but the last.
    fn into_json_cells(self) -> Vec<JsonValue> {
        let Self {
            many,
            fields,
            children,
            members,
            ranges,
            ..
        } = self;
        let mut uses = vec![0usize; children.len()];
        for range in &ranges {
            for &child in &members[range.clone()] {
                uses[child] += 1;
            }
        }
        let mut objects: Vec<Option<JsonValue>> = children
            .into_objects(&fields)
            .into_iter()
            .map(Some)
            .collect();
        let mut take = |child: usize| {
            uses[child] -= 1;
            let object = if uses[child] == 0 {
                objects[child].take()
            } else {
                objects[child].clone()
            };
            object.unwrap_or_default()
        };

        ranges
            .into_iter()
            .map(|range| {
                let group = &members[range];
                if many {
                    JsonValue::Array(group.iter().map(|&child| take(child)).collect())
                } else {
                    group
                        .first()
                        .map(|&child| take(child))
                        .unwrap_or(JsonValue::Null)
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn post(id: i64, author: Value, title: &str) -> Row {
        Row::new(vec![
            ("posts__id".to_string(), Value::I64(id)),
            ("posts__title".to_string(), Value::String(title.to_string())),
            ("posts__author_id".to_string(), author),
        ])
    }

    fn post_fields() -> Vec<ChildField> {
        vec![
            ChildField::new("posts__id", "id"),
            ChildField::new("posts__title", "title"),
            ChildField::new("posts__author_id", "authorId"),
        ]
    }

    fn author(id: i64) -> Row {
        Row::new(vec![("authors__id".to_string(), Value::I64(id))])
    }

    fn ids(include: &IncludeChildren, row: usize) -> Vec<i64> {
        include
            .children_of(row)
            .iter()
            .map(
                |&child| match include.children().rows()[child].get("posts__id") {
                    Some(Value::I64(id)) => *id,
                    other => panic!("no id: {other:?}"),
                },
            )
            .collect()
    }

    fn json_cells(rows: HydratedRows, column: &str) -> Vec<JsonValue> {
        rows.into_rows()
            .iter()
            .map(|row| row.get(column).map(Value::to_json_plain).unwrap())
            .collect()
    }

    #[test]
    fn group_key_normalizes_integer_widths() {
        assert_eq!(group_key(&Value::I32(5)), group_key(&Value::I64(5)));
        assert_ne!(group_key(&Value::I64(5)), group_key(&Value::I64(6)));
        assert_ne!(
            group_key(&Value::I64(5)),
            group_key(&Value::String("5".to_string()))
        );
    }

    #[test]
    fn group_key_matches_enum_and_string_variants() {
        assert_eq!(
            group_key(&Value::Enum {
                value: "ADMIN".to_string(),
                type_name: "role".to_string(),
            }),
            group_key(&Value::String("ADMIN".to_string()))
        );
    }

    #[test]
    fn children_are_grouped_by_key_in_their_query_order() {
        let children = HydratedRows::flat(vec![
            post(1, Value::I64(3), "c1"),
            post(2, Value::I64(1), "a1"),
            post(3, Value::I32(1), "a2"),
            post(4, Value::I64(9), "unclaimed"),
            post(5, Value::Null, "orphan"),
            post(6, Value::I64(3), "c2"),
        ]);
        let keys = [
            Some(GroupKey::Int(1)),
            None,
            Some(GroupKey::Int(2)),
            Some(GroupKey::Int(3)),
        ];

        let include = IncludeChildren::grouped(
            "posts_json",
            true,
            post_fields(),
            children,
            "posts__author_id",
            &keys,
        );

        assert_eq!(ids(&include, 0), [2, 3]);
        assert!(ids(&include, 1).is_empty());
        assert!(ids(&include, 2).is_empty());
        assert_eq!(ids(&include, 3), [1, 6]);
    }

    #[test]
    fn rows_with_the_same_key_share_their_children() {
        let children = HydratedRows::flat(vec![
            post(1, Value::I64(1), "a1"),
            post(2, Value::I64(1), "a2"),
        ]);
        let keys = [Some(GroupKey::Int(1)), Some(GroupKey::Int(1))];

        let include = IncludeChildren::grouped(
            "posts_json",
            true,
            post_fields(),
            children,
            "posts__author_id",
            &keys,
        );

        assert_eq!(include.children_of(0), include.children_of(1));
        assert_eq!(include.members.len(), 2);
        let rows = HydratedRows::new(vec![author(1), author(1)], vec![include]);
        let cells = json_cells(rows, "posts_json");
        let expected = json!([
            {"id": 1, "title": "a1", "authorId": 1},
            {"id": 2, "title": "a2", "authorId": 1}
        ]);
        assert_eq!(cells, [expected.clone(), expected]);
    }

    #[test]
    fn a_to_one_include_keeps_the_first_child_of_each_key() {
        let children = HydratedRows::flat(vec![
            post(1, Value::I64(1), "first"),
            post(2, Value::I64(1), "second"),
        ]);
        let keys = [Some(GroupKey::Int(1)), Some(GroupKey::Int(2)), None];

        let include = IncludeChildren::grouped(
            "post_json",
            false,
            post_fields(),
            children,
            "posts__author_id",
            &keys,
        );

        assert_eq!(ids(&include, 0), [1]);
        let rows = HydratedRows::new(vec![author(1), author(2), author(3)], vec![include]);
        assert_eq!(
            rows.into_rows()
                .iter()
                .map(|row| row.get("post_json").cloned())
                .collect::<Vec<_>>(),
            [
                Some(Value::Json(
                    json!({"id": 1, "title": "first", "authorId": 1})
                )),
                Some(Value::Null),
                Some(Value::Null),
            ]
        );
    }

    #[test]
    fn rows_pushed_one_at_a_time_keep_their_own_children() {
        let mut include =
            IncludeChildren::new("posts_json", true, post_fields(), HydratedRows::default());
        include.push_row(None);
        include.push_row(Some(HydratedRows::flat(vec![
            post(1, Value::I64(2), "b1"),
            post(2, Value::I64(2), "b2"),
        ])));
        include.push_row(Some(HydratedRows::default()));
        include.push_row(Some(HydratedRows::flat(vec![post(3, Value::I64(4), "d1")])));

        assert!(ids(&include, 0).is_empty());
        assert_eq!(ids(&include, 1), [1, 2]);
        assert!(ids(&include, 2).is_empty());
        assert_eq!(ids(&include, 3), [3]);

        let mut to_one =
            IncludeChildren::new("post_json", false, post_fields(), HydratedRows::default());
        to_one.push_row(Some(HydratedRows::flat(vec![
            post(1, Value::I64(2), "b1"),
            post(2, Value::I64(2), "b2"),
        ])));
        to_one.push_row(Some(HydratedRows::flat(vec![post(3, Value::I64(4), "d1")])));
        assert_eq!(ids(&to_one, 0), [1]);
        assert_eq!(ids(&to_one, 1), [3]);
    }

    #[test]
    fn appended_rows_keep_their_nested_children() {
        let comment = |id: i64, post: i64| {
            Row::new(vec![
                ("comments__id".to_string(), Value::I64(id)),
                ("comments__post_id".to_string(), Value::I64(post)),
            ])
        };
        let posts_with_comments = |posts: Vec<Row>, comments: Vec<Row>, keys: &[i64]| {
            let keys: Vec<Option<GroupKey>> =
                keys.iter().map(|&k| Some(GroupKey::Int(k))).collect();
            HydratedRows::new(
                posts,
                vec![IncludeChildren::grouped(
                    "comments_json",
                    true,
                    vec![ChildField::new("comments__id", "id")],
                    HydratedRows::flat(comments),
                    "comments__post_id",
                    &keys,
                )],
            )
        };
        let mut include = IncludeChildren::new(
            "posts_json",
            true,
            vec![ChildField::new("posts__id", "id")],
            HydratedRows::new(
                Vec::new(),
                vec![IncludeChildren::new(
                    "comments_json",
                    true,
                    vec![ChildField::new("comments__id", "id")],
                    HydratedRows::default(),
                )],
            ),
        );
        include.push_row(Some(posts_with_comments(
            vec![post(1, Value::I64(1), "a"), post(2, Value::I64(1), "b")],
            vec![comment(10, 2), comment(11, 1), comment(12, 2)],
            &[1, 2],
        )));
        include.push_row(Some(posts_with_comments(
            vec![post(3, Value::I64(2), "c")],
            vec![comment(13, 3)],
            &[3],
        )));

        let rows = HydratedRows::new(vec![author(1), author(2)], vec![include]);
        assert_eq!(
            json_cells(rows, "posts_json"),
            [
                json!([
                    {"id": 1, "comments_json": [{"id": 11}]},
                    {"id": 2, "comments_json": [{"id": 10}, {"id": 12}]}
                ]),
                json!([{"id": 3, "comments_json": [{"id": 13}]}]),
            ]
        );
    }

    #[test]
    fn a_child_row_with_its_columns_elsewhere_is_read_by_name() {
        let reordered = Row::new(vec![
            ("posts__author_id".to_string(), Value::I64(1)),
            ("posts__extra_json".to_string(), Value::Bool(true)),
            (
                "posts__title".to_string(),
                Value::String("moved".to_string()),
            ),
            ("posts__id".to_string(), Value::I64(2)),
        ]);
        let children = HydratedRows::flat(vec![post(1, Value::I64(1), "first"), reordered]);
        let include = IncludeChildren::grouped(
            "posts_json",
            true,
            post_fields(),
            children,
            "posts__author_id",
            &[Some(GroupKey::Int(1))],
        );

        let rows = HydratedRows::new(vec![author(1)], vec![include]);
        assert_eq!(
            json_cells(rows, "posts_json"),
            [json!([
                {"id": 1, "title": "first", "authorId": 1},
                {"id": 2, "title": "moved", "authorId": 1}
            ])]
        );
    }
}
