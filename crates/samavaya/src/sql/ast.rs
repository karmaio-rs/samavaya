//! The expression tree every query front end builds: model queries, typed tables, `db::table`
//! and raw fragments ([decision 0007]).
//!
//! The tree is generic over its bound-value type `V`, so it derives `Clone` without requiring
//! anything of the backend. Queries use `V = Value<DB>`.
//!
//! [decision 0007]: https://github.com/karmaio-rs/samavaya/blob/main/docs/decisions/0007-orm-typing-level.md

use std::borrow::Cow;

/// An identifier, unquoted: a table, column or alias name.
pub(crate) type Name = Cow<'static, str>;

/// A table, optionally qualified by a schema and given an alias.
#[derive(Debug, Clone)]
pub(crate) struct Table {
    pub(crate) schema: Option<Name>,
    pub(crate) name: Name,
    pub(crate) alias: Option<Name>,
}

impl Table {
    pub(crate) fn new(name: impl Into<Name>) -> Self {
        Self {
            schema: None,
            name: name.into(),
            alias: None,
        }
    }

    pub(crate) fn alias(mut self, alias: impl Into<Name>) -> Self {
        self.alias = Some(alias.into());
        self
    }
}

/// What a query reads from: a table, or a subquery with an alias.
#[derive(Debug, Clone)]
pub(crate) enum Source<V> {
    Table(Table),
    Subquery(Box<Query<V>>, Name),
}

/// A column, optionally qualified by its table (or the table's alias).
#[derive(Debug, Clone)]
pub(crate) struct ColumnRef {
    pub(crate) table: Option<Name>,
    pub(crate) name: Name,
}

impl ColumnRef {
    pub(crate) fn new(table: Option<Name>, name: impl Into<Name>) -> Self {
        Self {
            table,
            name: name.into(),
        }
    }
}

/// A value-producing SQL expression.
#[derive(Debug, Clone)]
pub(crate) enum Expr<V> {
    Column(ColumnRef),
    /// `*`, or `table.*`.
    All(Option<Name>),
    /// A bound value.
    Value(V),
    /// An untyped `NULL`, typed by where it goes.
    Null,
    Arithmetic(Box<Expr<V>>, Arithmetic, Box<Expr<V>>),
    Function(Function, Vec<Expr<V>>),
    Aggregate(Aggregate, Box<Expr<V>>),
    /// A value inside a JSON column, as text (`->>`) or as JSON (`->`).
    Json {
        target: Box<Expr<V>>,
        path: Vec<JsonKey>,
        as_text: bool,
    },
    /// A single-value subquery.
    Subquery(Box<Query<V>>),
    /// A condition used as a value.
    Condition(Box<Condition<V>>),
    /// `CASE WHEN .. THEN .. ELSE .. END`.
    Case(Vec<(Condition<V>, Expr<V>)>, Option<Box<Expr<V>>>),
    /// The value an upsert would have inserted into this column.
    Excluded(Name),
    Raw(Raw<V>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Arithmetic {
    Add,
    Subtract,
    Multiply,
    Divide,
    Remainder,
}

/// Functions whose spelling differs between dialects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Function {
    Lower,
    Upper,
    Length,
    Abs,
    Coalesce,
    /// The date part of a timestamp.
    Date,
    /// The time part of a timestamp.
    Time,
    Year,
    Month,
    Day,
    Now,
    Random,
    /// The number of elements of a JSON array.
    JsonLength,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Aggregate {
    Count,
    CountDistinct,
    Sum,
    Avg,
    Min,
    Max,
}

/// A step of a JSON path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum JsonKey {
    Key(Name),
    Index(u32),
}

/// Raw SQL with bound values: `score * {multiplier} > {minimum}`.
#[derive(Debug, Clone)]
pub(crate) struct Raw<V> {
    pub(crate) parts: Vec<RawPart<V>>,
}

#[derive(Debug, Clone)]
pub(crate) enum RawPart<V> {
    Sql(Name),
    Value(V),
    /// Values bound one placeholder each, separated by commas: `{...ids}`.
    List(Vec<V>),
}

/// A boolean condition.
#[derive(Debug, Clone)]
pub(crate) enum Condition<V> {
    Compare(Expr<V>, Compare, Expr<V>),
    In {
        expr: Expr<V>,
        list: InList<V>,
        negated: bool,
    },
    Null {
        expr: Expr<V>,
        negated: bool,
    },
    Between {
        expr: Expr<V>,
        low: Expr<V>,
        high: Expr<V>,
        negated: bool,
    },
    Like {
        expr: Expr<V>,
        pattern: LikePattern,
        case_sensitive: bool,
        negated: bool,
    },
    /// `IS DISTINCT FROM`: inequality that treats `NULL`s as equal.
    DistinctFrom {
        left: Expr<V>,
        right: Expr<V>,
        negated: bool,
    },
    Exists {
        query: Box<Query<V>>,
        negated: bool,
    },
    /// Every condition; true when empty.
    All(Vec<Condition<V>>),
    /// Any condition; false when empty.
    Any(Vec<Condition<V>>),
    Not(Box<Condition<V>>),
    /// The JSON `target` contains the JSON text `value`.
    JsonContains {
        target: Expr<V>,
        value: Expr<V>,
    },
    /// The JSON `target` has a value at `path`.
    JsonHasKey {
        target: Expr<V>,
        path: Vec<JsonKey>,
    },
    /// A boolean expression.
    Expr(Expr<V>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Compare {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Debug, Clone)]
pub(crate) enum InList<V> {
    Values(Vec<Expr<V>>),
    Query(Box<Query<V>>),
}

/// A `LIKE` pattern. The compiler escapes literal text and translates patterns per dialect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LikePattern {
    pub(crate) text: String,
    pub(crate) kind: LikeKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LikeKind {
    /// A pattern in `LIKE` syntax: `%` and `_` are wildcards, `\` escapes.
    Pattern,
    /// Literal text the value starts with.
    Prefix,
    /// Literal text the value ends with.
    Suffix,
    /// Literal text the value contains.
    Contains,
}

/// A `SELECT`, or several combined with `UNION`.
#[derive(Debug, Clone)]
pub(crate) enum Query<V> {
    Select(Box<Select<V>>),
    Union(Box<Union<V>>),
}

#[derive(Debug, Clone)]
pub(crate) struct Select<V> {
    pub(crate) distinct: Distinct<V>,
    /// Empty selects `*`.
    pub(crate) columns: Vec<Selection<V>>,
    pub(crate) from: Option<Source<V>>,
    pub(crate) joins: Vec<Join<V>>,
    /// Conditions joined with `AND`.
    pub(crate) filter: Vec<Condition<V>>,
    pub(crate) group_by: Vec<Expr<V>>,
    pub(crate) having: Vec<Condition<V>>,
    pub(crate) order_by: Vec<Order<V>>,
    pub(crate) limit: Option<u64>,
    pub(crate) offset: Option<u64>,
    pub(crate) lock: Option<Lock>,
}

impl<V> Select<V> {
    pub(crate) fn from(source: Source<V>) -> Self {
        Self {
            distinct: Distinct::No,
            columns: Vec::new(),
            from: Some(source),
            joins: Vec::new(),
            filter: Vec::new(),
            group_by: Vec::new(),
            having: Vec::new(),
            order_by: Vec::new(),
            limit: None,
            offset: None,
            lock: None,
        }
    }

    /// Whether the select has clauses that apply to its rows as a whole, which SQLite does not
    /// allow on a `UNION` member.
    pub(crate) fn has_row_clauses(&self) -> bool {
        !self.order_by.is_empty() || self.limit.is_some() || self.offset.is_some()
    }
}

#[derive(Debug, Clone)]
pub(crate) enum Distinct<V> {
    No,
    Rows,
    /// Postgres's `DISTINCT ON (..)`.
    On(Vec<Expr<V>>),
}

#[derive(Debug, Clone)]
pub(crate) struct Selection<V> {
    pub(crate) expr: Expr<V>,
    pub(crate) alias: Option<Name>,
}

#[derive(Debug, Clone)]
pub(crate) struct Join<V> {
    pub(crate) kind: JoinKind,
    pub(crate) source: Source<V>,
    pub(crate) on: Option<Condition<V>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JoinKind {
    Inner,
    Left,
    Right,
    Cross,
}

#[derive(Debug, Clone)]
pub(crate) struct Order<V> {
    pub(crate) expr: Expr<V>,
    pub(crate) descending: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Lock {
    pub(crate) mode: LockMode,
    pub(crate) wait: LockWait,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LockMode {
    Update,
    Share,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LockWait {
    Wait,
    NoWait,
    SkipLocked,
}

/// Selects combined with `UNION`, with ordering and limits for the whole.
#[derive(Debug, Clone)]
pub(crate) struct Union<V> {
    pub(crate) first: Select<V>,
    /// Each further select, and whether it is `UNION ALL`.
    pub(crate) rest: Vec<(bool, Select<V>)>,
    pub(crate) order_by: Vec<Order<V>>,
    pub(crate) limit: Option<u64>,
    pub(crate) offset: Option<u64>,
}

#[derive(Debug, Clone)]
pub(crate) struct Insert<V> {
    pub(crate) table: Table,
    pub(crate) columns: Vec<Name>,
    pub(crate) source: InsertSource<V>,
    pub(crate) conflict: Option<Conflict<V>>,
    pub(crate) returning: Vec<Selection<V>>,
}

#[derive(Debug, Clone)]
pub(crate) enum InsertSource<V> {
    /// Rows of values, one per column.
    Values(Vec<Vec<Expr<V>>>),
    Query(Box<Query<V>>),
    /// One row of the columns' defaults.
    Defaults,
}

/// What an insert does when it would violate a unique index.
#[derive(Debug, Clone)]
pub(crate) struct Conflict<V> {
    /// The unique columns. Required for an update on Postgres and SQLite; MySQL uses every
    /// unique index.
    pub(crate) target: Vec<Name>,
    pub(crate) action: ConflictAction<V>,
}

#[derive(Debug, Clone)]
pub(crate) enum ConflictAction<V> {
    Ignore,
    Update(Vec<Assignment<V>>),
}

/// `column = value`, or a value inside a JSON column.
#[derive(Debug, Clone)]
pub(crate) struct Assignment<V> {
    pub(crate) column: Name,
    pub(crate) path: Vec<JsonKey>,
    pub(crate) value: Expr<V>,
}

#[derive(Debug, Clone)]
pub(crate) struct Update<V> {
    pub(crate) table: Table,
    pub(crate) set: Vec<Assignment<V>>,
    pub(crate) filter: Vec<Condition<V>>,
    pub(crate) returning: Vec<Selection<V>>,
}

#[derive(Debug, Clone)]
pub(crate) struct Delete<V> {
    pub(crate) table: Table,
    pub(crate) filter: Vec<Condition<V>>,
    pub(crate) returning: Vec<Selection<V>>,
}

/// A statement to compile.
#[derive(Debug, Clone)]
pub(crate) enum Statement<V> {
    Query(Query<V>),
    Insert(Insert<V>),
    Update(Update<V>),
    Delete(Delete<V>),
}
