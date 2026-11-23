//! `ColumnRef` — the column an expression, ordering, `DISTINCT` list or window
//! partition names.

use std::borrow::Cow;

use super::ColumnMarker;

/// A column as a statement refers to it: the table (or alias) qualifying it,
/// if any, and its name.
///
/// The two parts stay apart rather than being joined into a `table__column`
/// string, so a table or column whose own name contains `__` renders exactly
/// as written. The `table__column` form survives only as the *alias* a
/// projected column is returned under (see [`ColumnMarker::alias`]), which is
/// never split again.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ColumnRef {
    /// Table or alias qualifying the column; `None` for a bare name.
    pub table: Option<Cow<'static, str>>,
    /// Column name.
    pub name: Cow<'static, str>,
}

impl ColumnRef {
    /// A bare column name, rendered without a table qualifier.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            table: None,
            name: Cow::Owned(name.into()),
        }
    }

    /// A column qualified by `table`, rendered as `table.column`.
    ///
    /// `table` is the bare table name (or alias), never a schema-qualified one:
    /// every supported database gives `schema.table` the bare name as its
    /// implicit alias.
    pub fn qualified(table: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            table: Some(Cow::Owned(table.into())),
            name: Cow::Owned(name.into()),
        }
    }

    /// A qualified column backed by static metadata, without allocating.
    pub const fn from_static(table: &'static str, name: &'static str) -> Self {
        Self {
            table: Some(Cow::Borrowed(table)),
            name: Cow::Borrowed(name),
        }
    }

    /// The qualifying table or alias, if any.
    pub fn table(&self) -> Option<&str> {
        self.table.as_deref()
    }

    /// The column name.
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl From<ColumnMarker> for ColumnRef {
    fn from(marker: ColumnMarker) -> Self {
        Self {
            table: Some(marker.table),
            name: marker.name,
        }
    }
}

impl From<&ColumnMarker> for ColumnRef {
    fn from(marker: &ColumnMarker) -> Self {
        Self {
            table: Some(marker.table.clone()),
            name: marker.name.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_qualified_reference_keeps_dunders_on_both_sides() {
        let column = ColumnRef::qualified("app__accounts", "home__city");
        assert_eq!(column.table(), Some("app__accounts"));
        assert_eq!(column.name(), "home__city");
    }

    #[test]
    fn a_marker_becomes_a_qualified_reference() {
        let column = ColumnRef::from(ColumnMarker::from_static("users", "id"));
        assert_eq!(column, ColumnRef::from_static("users", "id"));
        assert_eq!(ColumnRef::new("id").table(), None);
    }
}
