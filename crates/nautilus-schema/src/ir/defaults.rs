//! The default value a field carries, whether written as a literal or as a
//! function the database evaluates.

/// Default value for a field.
#[derive(Debug, Clone, PartialEq)]
pub enum DefaultValue {
    /// A literal string value.
    String(String),
    /// A literal number value (stored as string to preserve precision).
    Number(String),
    /// A literal boolean value.
    Boolean(bool),
    /// An array literal value.
    Array(Vec<DefaultValue>),
    /// An enum variant name.
    EnumVariant(String),
    /// A function call (autoincrement, uuid, cuid, now, dbgenerated, etc.).
    Function(FunctionCall),
}

/// Function call in a default value.
#[derive(Debug, Clone, PartialEq)]
pub struct FunctionCall {
    /// The function name (e.g., "autoincrement", "uuid", "cuid", "now").
    pub name: String,
    /// The string and number literals passed as arguments, as written: `2`
    /// for `cuid(2)`, the SQL text for `dbgenerated("…")`.
    pub args: Vec<String>,
}

/// A generated identifier no database evaluates, so the engine (or a Rust
/// client writing without it) fills it in for an insert that leaves the field
/// out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdGenerator {
    /// `cuid()`: a CUID, 25 characters starting with `c`.
    Cuid,
    /// `cuid(2)`: a CUID2, 24 lowercase letters and digits starting with a
    /// letter.
    Cuid2,
    /// `nanoid()` or `nanoid(length)`: a Nano ID of `length` URL-safe
    /// characters.
    Nanoid {
        /// The number of characters, [`IdGenerator::DEFAULT_NANOID_LENGTH`]
        /// when the schema names none.
        length: usize,
    },
    /// `ulid()`: a ULID, 26 Crockford base-32 characters.
    Ulid,
}

impl IdGenerator {
    /// The length of a `nanoid()` written without one.
    pub const DEFAULT_NANOID_LENGTH: usize = 21;
    /// The shortest length `nanoid(length)` accepts.
    pub const MIN_NANOID_LENGTH: usize = 2;
    /// The longest length `nanoid(length)` accepts.
    pub const MAX_NANOID_LENGTH: usize = 255;

    /// The number of characters every generated value has.
    pub fn length(self) -> usize {
        match self {
            IdGenerator::Cuid => 25,
            IdGenerator::Cuid2 => 24,
            IdGenerator::Nanoid { length } => length,
            IdGenerator::Ulid => 26,
        }
    }
}

impl FunctionCall {
    /// Returns `true` when this default value is supplied by the database on
    /// insert: an expression of its own, or with `dbgenerated()` one the
    /// schema does not spell out.
    pub fn is_database_generated_default(&self) -> bool {
        matches!(
            self.name.as_str(),
            "autoincrement" | "uuid" | "uuidv7" | "now" | "dbgenerated"
        )
    }

    /// The generator behind `cuid()`, `cuid(2)`, `nanoid()` and `ulid()`,
    /// whose values the engine supplies rather than the database.
    pub fn id_generator(&self) -> Option<IdGenerator> {
        match (self.name.as_str(), self.args.as_slice()) {
            ("cuid", []) => Some(IdGenerator::Cuid),
            ("cuid", [version]) if version == "2" => Some(IdGenerator::Cuid2),
            ("nanoid", []) => Some(IdGenerator::Nanoid {
                length: IdGenerator::DEFAULT_NANOID_LENGTH,
            }),
            ("nanoid", [length]) => length
                .parse()
                .ok()
                .map(|length| IdGenerator::Nanoid { length }),
            ("ulid", []) => Some(IdGenerator::Ulid),
            _ => None,
        }
    }

    /// Returns `true` when an insert that leaves the field out still writes a
    /// value, whether the database or the engine supplies it.
    pub fn is_generated_default(&self) -> bool {
        self.is_database_generated_default() || self.id_generator().is_some()
    }

    /// The SQL expression of `dbgenerated("…")`, which the column's `DEFAULT`
    /// is written as verbatim. `None` for any other function, and for a bare
    /// `dbgenerated()`, whose column has no `DEFAULT` the schema manages.
    pub fn db_generated_sql(&self) -> Option<&str> {
        match (self.name.as_str(), self.args.as_slice()) {
            ("dbgenerated", [sql]) => Some(sql),
            _ => None,
        }
    }

    /// Returns `true` for UUID-generating defaults.
    pub fn is_uuid_default(&self) -> bool {
        matches!(self.name.as_str(), "uuid" | "uuidv7")
    }
}
