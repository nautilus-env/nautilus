//! The order of enum values: the order their enum declares them in, on every
//! provider.
//!
//! PostgreSQL orders the values of an enum type that way itself. Where the
//! dialect does not ([`Dialect::orders_enums_by_declaration`]), sorting and
//! `MIN`/`MAX` go through the position of a value among the declared labels.
//! A range filter (`gt`, `lte`, …) becomes a list of the variants in range on
//! every provider, see [`variants_in_range`].

use nautilus_core::Expr;
use nautilus_dialect::Dialect;
use nautilus_schema::ir::ResolvedFieldType;

/// How a query orders the values of an enum column.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum EnumOrder {
    /// The database orders them by declaration.
    Native,
    /// The query orders them by their rank among the declared labels.
    Ranked,
}

impl EnumOrder {
    pub(crate) fn of(dialect: &dyn Dialect) -> Self {
        if dialect.orders_enums_by_declaration() {
            Self::Native
        } else {
            Self::Ranked
        }
    }

    /// Whether the query ranks the values of `field_type`.
    pub(crate) fn ranks(self, field_type: &ResolvedFieldType) -> bool {
        self == Self::Ranked && matches!(field_type, ResolvedFieldType::Enum { .. })
    }

    fn ranked_labels(self, field_type: &ResolvedFieldType) -> Option<Vec<&str>> {
        match self {
            Self::Native => None,
            Self::Ranked => declared_labels(field_type),
        }
    }

    /// `value`, an expression of type `field_type`, as the query sorts it.
    pub(crate) fn sort_key(self, field_type: &ResolvedFieldType, value: Expr) -> Expr {
        match self.ranked_labels(field_type) {
            Some(labels) => Expr::label_rank(value, &labels),
            None => value,
        }
    }

    /// [`Self::sort_key`] for a field of a composite value stored as JSON,
    /// which holds an enum by its variant name rather than its label.
    pub(crate) fn json_sort_key(self, field_type: &ResolvedFieldType, value: Expr) -> Expr {
        match (self, field_type) {
            (Self::Ranked, ResolvedFieldType::Enum { variants, .. }) => {
                let names: Vec<&str> = variants.iter().map(String::as_str).collect();
                Expr::label_rank(value, &names)
            }
            _ => value,
        }
    }

    /// `MIN` or `MAX` of `column`, an expression of type `field_type`, as a
    /// value of that type; `None` when the plain aggregate already is.
    pub(crate) fn extreme(
        self,
        agg_fn: &'static str,
        field_type: &ResolvedFieldType,
        column: &Expr,
    ) -> Option<Expr> {
        let labels = self.ranked_labels(field_type)?;
        let extreme = Expr::function_call(agg_fn, vec![Expr::label_rank(column.clone(), &labels)]);
        Some(Expr::label_at(extreme, &labels))
    }
}

/// The database labels of an enum type, in declaration order.
fn declared_labels(field_type: &ResolvedFieldType) -> Option<Vec<&str>> {
    let ResolvedFieldType::Enum { variants, .. } = field_type else {
        return None;
    };
    Some(
        variants
            .iter()
            .map(|variant| field_type.enum_db_label(variant))
            .collect(),
    )
}

/// The variants of an enum `field_type` that a range operator keeps against
/// `bound`, a variant name: those after it for `gt`, from it on for `gte`,
/// and so on. `None` when the type is not an enum or `bound` is none of its
/// variants.
pub(crate) fn variants_in_range<'a>(
    field_type: &'a ResolvedFieldType,
    op: &str,
    bound: &str,
) -> Option<&'a [String]> {
    let ResolvedFieldType::Enum { variants, .. } = field_type else {
        return None;
    };
    let position = variants.iter().position(|variant| variant == bound)?;
    Some(match op {
        "gt" => &variants[position + 1..],
        "gte" => &variants[position..],
        "lt" => &variants[..position],
        "lte" => &variants[..=position],
        _ => return None,
    })
}
