//! Schema statements: creating, altering, renaming and dropping tables.
//!
//! They bind no values: defaults are written into the SQL as literals.

use super::{Name, Table};

/// A schema statement to compile.
#[derive(Debug, Clone)]
pub(crate) enum SchemaStatement {
    Create(CreateTable),
    Alter(AlterTable),
    Rename { from: Table, to: Name },
    Drop { table: Table, if_exists: bool },
}

#[derive(Debug, Clone)]
pub(crate) struct CreateTable {
    pub table: Table,
    pub columns: Vec<ColumnDef>,
    /// Keys and indexes, in the order they were declared.
    pub constraints: Vec<Constraint>,
    pub options: TableOptions,
}

/// Options of a table being created.
#[derive(Debug, Clone, Default)]
pub(crate) struct TableOptions {
    /// A `TEMPORARY` table, which only its session sees.
    pub temporary: bool,
    /// MySQL's storage engine.
    pub engine: Option<String>,
    /// MySQL's default character set for the table's text columns.
    pub charset: Option<String>,
    /// MySQL's default collation for the table's text columns.
    pub collation: Option<String>,
    /// The table's comment; SQLite has none.
    pub comment: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct AlterTable {
    pub table: Table,
    pub commands: Vec<AlterCommand>,
    /// MySQL's `ALGORITHM=..` for each `ALTER TABLE`; other dialects ignore it.
    pub algorithm: Option<Algorithm>,
    /// MySQL's `LOCK=..` for each `ALTER TABLE`; other dialects ignore it.
    pub lock: Option<AlterLock>,
    /// A new comment for the table; SQLite has none.
    pub comment: Option<String>,
}

/// How MySQL and MariaDB carry out an `ALTER TABLE`: `ALGORITHM=..`. The statement fails if the
/// change can't be made that way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Algorithm {
    /// The server's choice.
    Default,
    /// Changes only the table's metadata, without touching its rows.
    Instant,
    /// Changes the table in place, without copying it.
    Inplace,
    /// Copies the table.
    Copy,
}

/// What MySQL and MariaDB let other sessions do while an `ALTER TABLE` runs: `LOCK=..`. The
/// statement fails if the change needs a stronger lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AlterLock {
    /// The least locking the change allows.
    Default,
    /// Reads and writes.
    None,
    /// Reads only.
    Shared,
    /// Neither.
    Exclusive,
}

/// One change to an existing table, applied in order.
#[derive(Debug, Clone)]
pub(crate) enum AlterCommand {
    AddColumn(ColumnDef),
    /// Redefines a column: its type and every modifier, as if it were added anew.
    ChangeColumn(ColumnDef),
    DropColumn(Name),
    RenameColumn {
        from: Name,
        to: Name,
    },
    Add(Constraint),
    DropIndex(Name),
    DropFullText(Name),
    DropUnique(Name),
    /// Drops the primary key, by name where the dialect needs one.
    DropPrimary(Option<Name>),
    DropForeign(ForeignRef),
    DropCheck(Name),
    RenameIndex {
        from: Name,
        to: Name,
    },
}

/// A foreign key to drop: by name, or by its columns where the dialect can find it that way.
#[derive(Debug, Clone)]
pub(crate) struct ForeignRef {
    pub name: Name,
    /// The columns, when the key was given by them; its name is then the default one.
    pub columns: Option<Vec<Name>>,
}

#[derive(Debug, Clone)]
pub(crate) struct ColumnDef {
    pub name: Name,
    pub ty: ColumnType,
    pub nullable: bool,
    pub default: Option<DefaultValue>,
    /// MySQL's `ON UPDATE CURRENT_TIMESTAMP`.
    pub on_update_current: bool,
    /// An auto-incrementing primary key.
    pub auto_increment: bool,
    pub comment: Option<String>,
    /// A column computed from others.
    pub generated: Option<Generated>,
    /// MySQL's placement of a column being added or changed.
    pub position: Option<Position>,
    /// The first value of an auto-incrementing column.
    pub starting_value: Option<u64>,
    /// MySQL's character set of a text column.
    pub charset: Option<String>,
    /// The column's collation.
    pub collation: Option<String>,
    /// Postgres: the expression that converts a changed column's values to its new type.
    pub using: Option<String>,
    /// MySQL's `UNSIGNED` for an integer column.
    pub unsigned: bool,
}

/// Where MySQL places a column being added or changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Position {
    First,
    After(Name),
}

/// A generated column's expression, used as written.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Generated {
    /// The expression, in the database's own spelling when read back by inspection.
    pub expression: String,
    /// Stored in the row, rather than computed when read.
    pub stored: bool,
}

/// The portable column types. Each decodes into the same Rust type on every backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ColumnType {
    TinyInteger,
    SmallInteger,
    MediumInteger,
    Integer,
    BigInteger,
    Float,
    Double,
    Decimal {
        precision: u8,
        scale: u8,
    },
    Boolean,
    String(u32),
    Char(u32),
    TinyText,
    Text,
    MediumText,
    LongText,
    /// Bytes; a length makes it `VARBINARY(n)` on MySQL.
    Binary(Option<u32>),
    Date,
    /// A time of day, with its fractional digits of seconds; the connection's when `None`.
    Time(Option<u8>),
    /// A date and time without a time zone.
    DateTime(Option<u8>),
    /// A point in time, read as UTC.
    Timestamp(Option<u8>),
    Json,
    Uuid,
    /// Text limited to the given values.
    Enum(Vec<String>),
    /// A type spelled out, used as written on every dialect.
    Raw(String),
}

impl ColumnType {
    /// For a type that holds a time of day: its fractional digits of seconds, if set.
    pub(crate) fn fraction(&self) -> Option<Option<u8>> {
        match self {
            Self::Time(digits) | Self::DateTime(digits) | Self::Timestamp(digits) => Some(*digits),
            _ => None,
        }
    }
}

/// A column default, written into the SQL.
#[derive(Debug, Clone, PartialEq)]
pub enum DefaultValue {
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    CurrentTimestamp,
    /// An SQL expression, used as written.
    Raw(String),
}

/// A key or index on a table.
#[derive(Debug, Clone)]
pub(crate) enum Constraint {
    Primary(Key),
    Unique(Key),
    Index(Key),
    /// A full-text index; SQLite has none, and leaves it out.
    FullText(Key),
    Foreign(ForeignKey),
    /// A check constraint, with its condition used as written.
    Check {
        name: Name,
        expression: String,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct Key {
    pub name: Name,
    pub columns: Vec<Name>,
    /// For a primary key: whether the name was given, since Postgres and SQLite otherwise name
    /// it themselves and MySQL always calls it `PRIMARY`.
    pub named: bool,
    /// For an index on an existing table: built without blocking writes, with Postgres's
    /// `CONCURRENTLY`. Other dialects ignore it.
    pub concurrently: bool,
    /// For a plain index: its index method, such as Postgres's `gin`. SQLite ignores it.
    pub using: Option<String>,
    /// For a full-text index: Postgres's text search configuration, `english` by default.
    pub language: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct ForeignKey {
    pub name: Name,
    pub columns: Vec<Name>,
    pub table: Table,
    pub references: Vec<Name>,
    pub on_delete: Option<ForeignAction>,
    pub on_update: Option<ForeignAction>,
}

/// What a foreign key does when the row it references is deleted or its key changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ForeignAction {
    /// Deletes or updates the referencing rows too.
    Cascade,
    /// Refuses the change, immediately.
    Restrict,
    /// Sets the referencing columns to `NULL`.
    SetNull,
    /// Sets the referencing columns to their defaults.
    SetDefault,
    /// Refuses the change, at the end of the statement (or transaction, if deferred).
    NoAction,
}
