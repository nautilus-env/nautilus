//! PostgreSQL privileges of the roles the datasource's `roles` lists: what the
//! database holds, what the schema declares, and how the two compare.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;

use nautilus_core::TableName;
use nautilus_schema::ir::{GrantIr, ModelIr, Privilege};

/// A PostgreSQL privilege on a table, a column or a sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PgPrivilege {
    /// `SELECT`.
    Select,
    /// `INSERT`.
    Insert,
    /// `UPDATE`.
    Update,
    /// `DELETE`.
    Delete,
    /// `TRUNCATE`.
    Truncate,
    /// `REFERENCES`.
    References,
    /// `TRIGGER`.
    Trigger,
    /// `MAINTAIN` (PostgreSQL 17 and later).
    Maintain,
    /// `USAGE`, on a sequence.
    Usage,
}

impl PgPrivilege {
    const EVERY: [PgPrivilege; 9] = [
        PgPrivilege::Select,
        PgPrivilege::Insert,
        PgPrivilege::Update,
        PgPrivilege::Delete,
        PgPrivilege::Truncate,
        PgPrivilege::References,
        PgPrivilege::Trigger,
        PgPrivilege::Maintain,
        PgPrivilege::Usage,
    ];

    /// The SQL keyword.
    pub fn sql_keyword(self) -> &'static str {
        match self {
            PgPrivilege::Select => "SELECT",
            PgPrivilege::Insert => "INSERT",
            PgPrivilege::Update => "UPDATE",
            PgPrivilege::Delete => "DELETE",
            PgPrivilege::Truncate => "TRUNCATE",
            PgPrivilege::References => "REFERENCES",
            PgPrivilege::Trigger => "TRIGGER",
            PgPrivilege::Maintain => "MAINTAIN",
            PgPrivilege::Usage => "USAGE",
        }
    }

    /// Parses the keyword `aclexplode` reports.
    pub fn from_sql_keyword(keyword: &str) -> Option<Self> {
        PgPrivilege::EVERY
            .into_iter()
            .find(|privilege| privilege.sql_keyword().eq_ignore_ascii_case(keyword))
    }

    /// The schema-language spelling, for every privilege but `USAGE`.
    pub fn declared(self) -> Option<Privilege> {
        Some(match self {
            PgPrivilege::Select => Privilege::Select,
            PgPrivilege::Insert => Privilege::Insert,
            PgPrivilege::Update => Privilege::Update,
            PgPrivilege::Delete => Privilege::Delete,
            PgPrivilege::Truncate => Privilege::Truncate,
            PgPrivilege::References => Privilege::References,
            PgPrivilege::Trigger => Privilege::Trigger,
            PgPrivilege::Maintain => Privilege::Maintain,
            PgPrivilege::Usage => return None,
        })
    }

    fn from_declared(privilege: Privilege) -> Option<Self> {
        PgPrivilege::EVERY
            .into_iter()
            .find(|candidate| candidate.declared() == Some(privilege))
    }

    /// The privileges `ALL` grants on a table; `MAINTAIN` only where the
    /// server knows it.
    pub fn table_privileges(maintain: bool) -> BTreeSet<PgPrivilege> {
        Privilege::TABLE
            .into_iter()
            .filter(|privilege| maintain || *privilege != Privilege::Maintain)
            .filter_map(PgPrivilege::from_declared)
            .collect()
    }

    /// The privileges `ALL` grants on a column.
    pub fn column_privileges() -> BTreeSet<PgPrivilege> {
        Privilege::COLUMN
            .into_iter()
            .filter_map(PgPrivilege::from_declared)
            .collect()
    }
}

impl fmt::Display for PgPrivilege {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.sql_keyword())
    }
}

/// The privileges one role holds on one object.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RolePrivileges {
    /// The privileges.
    pub granted: BTreeSet<PgPrivilege>,
    /// Those of them the role may grant on (`WITH GRANT OPTION`).
    pub grantable: BTreeSet<PgPrivilege>,
}

impl RolePrivileges {
    fn new(granted: impl IntoIterator<Item = PgPrivilege>) -> Self {
        Self {
            granted: granted.into_iter().collect(),
            grantable: BTreeSet::new(),
        }
    }

    /// Whether the role holds nothing.
    pub fn is_empty(&self) -> bool {
        self.granted.is_empty()
    }

    fn without(&self, covered: &BTreeSet<PgPrivilege>) -> Self {
        Self {
            granted: self.granted.difference(covered).copied().collect(),
            grantable: self.grantable.difference(covered).copied().collect(),
        }
    }
}

/// The sequence of an autoincrement column and what the managed roles hold on
/// it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SequencePrivileges {
    /// The sequence name, in the table's schema.
    pub name: String,
    /// The privileges by role.
    pub roles: BTreeMap<String, RolePrivileges>,
}

/// What the managed roles hold on a table, on its columns and on the
/// sequences of its autoincrement columns.
///
/// In the form [`TablePrivileges::normalized`] gives, every managed role has a
/// table entry, and a column privilege the role also holds on the whole table
/// is left out: PostgreSQL keeps both, but only the table one counts.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TablePrivileges {
    /// Table privileges by role.
    pub table: BTreeMap<String, RolePrivileges>,
    /// Column privileges by column, then role.
    pub columns: BTreeMap<String, BTreeMap<String, RolePrivileges>>,
    /// Sequences by the column that owns them.
    pub sequences: BTreeMap<String, SequencePrivileges>,
}

impl TablePrivileges {
    /// The roles the comparison covers.
    pub fn roles(&self) -> impl Iterator<Item = &str> {
        self.table.keys().map(String::as_str)
    }

    /// The table privileges of `role`.
    pub fn table_privileges(&self, role: &str) -> Option<&RolePrivileges> {
        self.table.get(role)
    }

    /// Every role with an entry, empty column entries dropped, and column
    /// privileges a table privilege of the same role covers left out.
    pub fn normalized(mut self) -> Self {
        let table = self.table.clone();
        for roles in self.columns.values_mut() {
            for (role, privileges) in roles.iter_mut() {
                if let Some(covering) = table.get(role) {
                    *privileges = privileges.without(&covering.granted);
                }
            }
            roles.retain(|_, privileges| !privileges.is_empty());
        }
        self.columns.retain(|_, roles| !roles.is_empty());
        for sequence in self.sequences.values_mut() {
            sequence
                .roles
                .retain(|_, privileges| !privileges.is_empty());
        }
        self
    }

    /// This live state cut down to what a target compares against: the
    /// target's roles (each with an entry) and sequences, and the columns the
    /// table keeps.
    pub(crate) fn restricted_to(
        &self,
        target: &TablePrivileges,
        columns: &BTreeSet<&str>,
    ) -> TablePrivileges {
        let table = target
            .table
            .keys()
            .map(|role| {
                (
                    role.clone(),
                    self.table.get(role).cloned().unwrap_or_default(),
                )
            })
            .collect();
        let columns = self
            .columns
            .iter()
            .filter(|(column, _)| columns.contains(column.as_str()))
            .map(|(column, roles)| {
                let roles = roles
                    .iter()
                    .filter(|(role, _)| target.table.contains_key(*role))
                    .map(|(role, privileges)| (role.clone(), privileges.clone()))
                    .collect();
                (column.clone(), roles)
            })
            .collect();
        let sequences = self
            .sequences
            .iter()
            .filter(|(column, _)| target.sequences.contains_key(*column))
            .map(|(column, sequence)| {
                let roles = sequence
                    .roles
                    .iter()
                    .filter(|(role, _)| target.table.contains_key(*role))
                    .map(|(role, privileges)| (role.clone(), privileges.clone()))
                    .collect();
                (
                    column.clone(),
                    SequencePrivileges {
                        name: sequence.name.clone(),
                        roles,
                    },
                )
            })
            .collect();
        TablePrivileges {
            table,
            columns,
            sequences,
        }
        .normalized()
    }

    /// Whether the managed roles hold any privilege on the table or a column.
    pub(crate) fn any_privilege(&self, role: &str) -> bool {
        self.table.get(role).is_some_and(|p| !p.is_empty())
            || self
                .columns
                .values()
                .any(|roles| roles.get(role).is_some_and(|p| !p.is_empty()))
    }
}

/// What `ALTER DEFAULT PRIVILEGES` gives the managed roles on one kind of
/// object the connection's role creates in one schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefaultPrivileges {
    /// The schema.
    pub schema: String,
    /// The kind of object as the statement names it: `TABLES`, `SEQUENCES`
    /// or `FUNCTIONS`, which covers procedures too.
    pub objects: String,
    /// The privileges by role, as SQL keywords.
    pub roles: BTreeMap<String, BTreeSet<String>>,
}

/// The privileges of the managed roles in the live database.
#[derive(Debug, Clone, Default)]
pub struct LivePrivileges {
    /// The managed roles the inspector was given.
    pub roles: Vec<String>,
    /// Whether the server knows `MAINTAIN` (PostgreSQL 17 and later), which
    /// `All` then includes.
    pub maintain: bool,
    /// By table, every table of the inspected schemas.
    pub tables: HashMap<TableName, TablePrivileges>,
    /// The managed roles that may use each inspected schema (`USAGE`, held
    /// directly, through `PUBLIC` or through a role they belong to).
    pub schema_usage: HashMap<String, BTreeSet<String>>,
    /// The schema unqualified tables live in (`current_schema()`).
    pub default_schema: String,
}

/// What `model` declares for `roles`: its table privileges, `All` expanded,
/// its column privileges, and `USAGE` on the sequence of each autoincrement
/// column for a role that may insert.
///
/// A sequence keeps the name it has in `live`; one that does not exist yet
/// gets the name PostgreSQL gives the sequence of a `SERIAL` column.
pub(crate) fn declared_privileges(
    model: &ModelIr,
    roles: &[String],
    maintain: bool,
    live: Option<&TablePrivileges>,
) -> TablePrivileges {
    let expand = |privileges: &[Privilege], all: BTreeSet<PgPrivilege>| -> BTreeSet<PgPrivilege> {
        if privileges.contains(&Privilege::All) {
            all
        } else {
            privileges
                .iter()
                .filter_map(|privilege| PgPrivilege::from_declared(*privilege))
                .collect()
        }
    };

    let mut declared = TablePrivileges::default();
    for role in roles {
        let privileges = GrantIr::table_privileges(&model.grants, role);
        declared.table.insert(
            role.clone(),
            RolePrivileges::new(expand(&privileges, PgPrivilege::table_privileges(maintain))),
        );
    }
    for grant in model
        .grants
        .iter()
        .filter(|grant| !grant.columns.is_empty())
    {
        let privileges = expand(&grant.privileges, PgPrivilege::column_privileges());
        for role in grant.roles.iter().filter(|role| roles.contains(role)) {
            for column in &grant.columns {
                declared
                    .columns
                    .entry(column.clone())
                    .or_default()
                    .entry(role.clone())
                    .or_default()
                    .granted
                    .extend(privileges.iter().copied());
            }
        }
    }

    let inserting: Vec<&String> = roles
        .iter()
        .filter(|role| {
            declared
                .table
                .get(*role)
                .is_some_and(|p| p.granted.contains(&PgPrivilege::Insert))
                || declared.columns.values().any(|by_role| {
                    by_role
                        .get(*role)
                        .is_some_and(|p| p.granted.contains(&PgPrivilege::Insert))
                })
        })
        .collect();
    for field in crate::ddl::managed_scalar_fields(model) {
        if !crate::ddl::field_is_autoincrement(field) {
            continue;
        }
        let name = live
            .and_then(|live| live.sequences.get(&field.db_name))
            .map(|sequence| sequence.name.clone())
            .unwrap_or_else(|| serial_sequence_name(&model.db_name, &field.db_name));
        let roles = inserting
            .iter()
            .map(|role| ((*role).clone(), RolePrivileges::new([PgPrivilege::Usage])))
            .collect();
        declared
            .sequences
            .insert(field.db_name.clone(), SequencePrivileges { name, roles });
    }
    declared.normalized()
}

/// The name PostgreSQL gives the sequence of a `SERIAL` column:
/// `<table>_<column>_seq`, the longer of the two names shortened first when
/// the whole would pass the 63-byte identifier limit.
pub(crate) fn serial_sequence_name(table: &str, column: &str) -> String {
    const LIMIT: usize = 63;
    const LABEL: &str = "seq";
    let available = LIMIT - (LABEL.len() + 2);
    let (mut table_len, mut column_len) = (table.len(), column.len());
    while table_len + column_len > available {
        if table_len > column_len {
            table_len -= 1;
        } else {
            column_len -= 1;
        }
    }
    format!(
        "{}_{}_{LABEL}",
        clip_to_char_boundary(table, table_len),
        clip_to_char_boundary(column, column_len)
    )
}

fn clip_to_char_boundary(name: &str, mut len: usize) -> &str {
    while !name.is_char_boundary(len) {
        len -= 1;
    }
    &name[..len]
}

/// One `GRANT` or `REVOKE` of a privilege plan, before it is rendered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Statement {
    pub(crate) kind: StatementKind,
    pub(crate) privileges: Vec<PgPrivilege>,
    pub(crate) object: Object,
    pub(crate) roles: Vec<String>,
}

/// What a [`Statement`] does, in the order a plan runs them within an object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum StatementKind {
    /// `REVOKE ALL` from a table or sequence whose privileges are unknown:
    /// one this plan creates.
    Reset,
    /// `REVOKE` of privileges a role holds.
    Revoke,
    /// `REVOKE GRANT OPTION FOR`.
    RevokeGrantOption,
    /// `GRANT`.
    Grant,
    /// `GRANT … WITH GRANT OPTION`.
    GrantWithOption,
}

/// The object of a [`Statement`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Object {
    Table,
    Columns(Vec<String>),
    Sequence(String),
}

/// What one role loses and gains on one object.
#[derive(Default)]
struct RoleDelta {
    lost: Vec<PgPrivilege>,
    lost_options: Vec<PgPrivilege>,
    gained: Vec<PgPrivilege>,
    gained_options: Vec<PgPrivilege>,
}

impl RoleDelta {
    /// The change from `had` to `wants`, leaving alone what `covered` (the
    /// role's table privileges, for a column) already gives.
    fn between(
        had: &RolePrivileges,
        wants: &RolePrivileges,
        covered: &BTreeSet<PgPrivilege>,
    ) -> Self {
        let keep = |p: &&PgPrivilege| !covered.contains(*p);
        Self {
            lost: had
                .granted
                .difference(&wants.granted)
                .filter(keep)
                .copied()
                .collect(),
            lost_options: had
                .grantable
                .intersection(&wants.granted)
                .filter(|p| !wants.grantable.contains(p))
                .filter(keep)
                .copied()
                .collect(),
            gained: wants
                .granted
                .difference(&had.granted)
                .filter(|p| !wants.grantable.contains(p))
                .copied()
                .collect(),
            gained_options: wants
                .grantable
                .difference(&had.grantable)
                .copied()
                .collect(),
        }
    }

    fn parts(self) -> [(StatementKind, Vec<PgPrivilege>); 4] {
        [
            (StatementKind::Revoke, self.lost),
            (StatementKind::RevokeGrantOption, self.lost_options),
            (StatementKind::Grant, self.gained),
            (StatementKind::GrantWithOption, self.gained_options),
        ]
    }
}

/// The statements that take the managed roles' privileges on a table from
/// `from` to `to`, revokes before grants, the table before its columns.
///
/// `from` is `None` for a table this plan creates: its privileges are whatever
/// PostgreSQL's default privileges hand out, so every managed role loses them
/// first. The same goes for a sequence `from` does not know.
pub(crate) fn plan_privileges(
    from: Option<&TablePrivileges>,
    to: &TablePrivileges,
) -> Vec<Statement> {
    let roles: Vec<String> = to.table.keys().cloned().collect();
    let empty = RolePrivileges::default();
    let none = BTreeSet::new();
    let mut statements = Collected::default();

    if from.is_none() {
        for role in &roles {
            statements.push(StatementKind::Reset, Object::Table, Vec::new(), role);
        }
    }
    let mut revoked_on_table: BTreeMap<&str, BTreeSet<PgPrivilege>> = BTreeMap::new();
    for role in &roles {
        let had = from.and_then(|f| f.table.get(role)).unwrap_or(&empty);
        let delta = RoleDelta::between(had, &to.table[role], &none);
        revoked_on_table.insert(role, delta.lost.iter().copied().collect());
        for (kind, privileges) in delta.parts() {
            statements.push(kind, Object::Table, privileges, role);
        }
    }

    // A table REVOKE also takes the privilege off every column.
    let columns: BTreeSet<&String> = to
        .columns
        .keys()
        .chain(from.into_iter().flat_map(|f| f.columns.keys()))
        .collect();
    let mut by_column: BTreeMap<(StatementKind, Vec<PgPrivilege>, &str), Vec<String>> =
        BTreeMap::new();
    for column in columns {
        for role in &roles {
            let had = from
                .and_then(|f| f.columns.get(column))
                .and_then(|by_role| by_role.get(role))
                .map(|p| p.without(&revoked_on_table[role.as_str()]))
                .unwrap_or_default();
            let wants = to
                .columns
                .get(column)
                .and_then(|by_role| by_role.get(role))
                .unwrap_or(&empty);
            let delta = RoleDelta::between(&had, wants, &to.table[role].granted);
            for (kind, privileges) in delta.parts() {
                if !privileges.is_empty() {
                    by_column
                        .entry((kind, privileges, role))
                        .or_default()
                        .push(column.clone());
                }
            }
        }
    }
    for ((kind, privileges, role), columns) in by_column {
        statements.push(kind, Object::Columns(columns), privileges, role);
    }

    for (column, sequence) in &to.sequences {
        let known = from.and_then(|f| f.sequences.get(column));
        let object = || Object::Sequence(sequence.name.clone());
        for role in &roles {
            if known.is_none() {
                statements.push(StatementKind::Reset, object(), Vec::new(), role);
            }
            let had = known.and_then(|s| s.roles.get(role)).unwrap_or(&empty);
            let wants = sequence.roles.get(role).unwrap_or(&empty);
            for (kind, privileges) in RoleDelta::between(had, wants, &none).parts() {
                statements.push(kind, object(), privileges, role);
            }
        }
    }

    let mut planned: Vec<Statement> = statements
        .0
        .into_iter()
        .map(|((kind, object, privileges), roles)| Statement {
            kind,
            privileges,
            object,
            roles,
        })
        .collect();
    planned.sort_by_key(|statement| {
        let revoke = matches!(
            statement.kind,
            StatementKind::Reset | StatementKind::Revoke | StatementKind::RevokeGrantOption
        );
        (!revoke, statement.object.clone(), statement.kind)
    });
    planned
}

/// Roles grouped by the statement they share.
#[derive(Default)]
struct Collected(BTreeMap<(StatementKind, Object, Vec<PgPrivilege>), Vec<String>>);

impl Collected {
    fn push(
        &mut self,
        kind: StatementKind,
        object: Object,
        privileges: Vec<PgPrivilege>,
        role: &str,
    ) {
        if !privileges.is_empty() || kind == StatementKind::Reset {
            self.0
                .entry((kind, object, privileges))
                .or_default()
                .push(role.to_string());
        }
    }
}

/// Whether a plan takes away a privilege a role holds, as opposed to clearing
/// what a new table or sequence was handed.
pub(crate) fn takes_away(statements: &[Statement]) -> bool {
    statements.iter().any(|statement| {
        matches!(
            statement.kind,
            StatementKind::Revoke | StatementKind::RevokeGrantOption
        )
    })
}

/// The statements of a privilege plan in short form, without the clean slate
/// of a new sequence: `REVOKE DELETE FROM anon, GRANT UPDATE (title) TO
/// authenticated`.
pub(crate) fn describe_privileges(from: Option<&TablePrivileges>, to: &TablePrivileges) -> String {
    let statements: Vec<String> = plan_privileges(from, to)
        .iter()
        .filter(|statement| {
            !(statement.kind == StatementKind::Reset
                && matches!(statement.object, Object::Sequence(_)))
        })
        .map(|statement| {
            let privileges = if statement.kind == StatementKind::Reset {
                "ALL".to_string()
            } else {
                statement
                    .privileges
                    .iter()
                    .map(|privilege| privilege.sql_keyword())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let object = match &statement.object {
                Object::Table => String::new(),
                Object::Columns(columns) => format!(" ({})", columns.join(", ")),
                Object::Sequence(name) => format!(" ON SEQUENCE {name}"),
            };
            let roles = statement.roles.join(", ");
            match statement.kind {
                StatementKind::Reset | StatementKind::Revoke => {
                    format!("REVOKE {privileges}{object} FROM {roles}")
                }
                StatementKind::RevokeGrantOption => {
                    format!("REVOKE GRANT OPTION FOR {privileges}{object} FROM {roles}")
                }
                StatementKind::Grant => format!("GRANT {privileges}{object} TO {roles}"),
                StatementKind::GrantWithOption => {
                    format!("GRANT {privileges}{object} TO {roles} WITH GRANT OPTION")
                }
            }
        })
        .collect();
    if statements.is_empty() {
        "PRIVILEGES".to_string()
    } else {
        statements.join(", ")
    }
}
