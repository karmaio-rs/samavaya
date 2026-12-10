//! The expression tree every query front end builds: model queries, typed tables, `db::table`
//! and raw fragments (decision 0007).
//!
//! The tree is generic over its bound-value type `V`, so it derives `Clone` without requiring
//! anything of the backend. Queries use `V = Value<DB>`; [`map`](Expr::map) converts the values,
//! which narrowing a query to a concrete backend uses.

use std::borrow::Cow;

/// An identifier, unquoted: a table, column or alias name.
pub type Name = Cow<'static, str>;

/// A table, optionally qualified by a schema and given an alias.
#[derive(Debug, Clone)]
pub struct Table {
    pub schema: Option<Name>,
    pub name: Name,
    pub alias: Option<Name>,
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
pub enum Source<V> {
    Table(Table),
    Subquery(Box<Query<V>>, Name),
}

/// A column, optionally qualified by its table (or the table's alias).
#[derive(Debug, Clone)]
pub struct ColumnRef {
    pub table: Option<Name>,
    pub name: Name,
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
pub enum Expr<V> {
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
    /// A conversion to a numeric type, so a result decodes the same way on every backend.
    Cast(Box<Expr<V>>, Cast),
    Raw(Raw<V>),
}

/// The types [`Expr::Cast`] converts to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cast {
    SmallInt,
    Integer,
    BigInt,
    Real,
    Double,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arithmetic {
    Add,
    Subtract,
    Multiply,
    Divide,
    Remainder,
}

/// Functions whose spelling differs between dialects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Function {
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
pub enum Aggregate {
    Count,
    CountDistinct,
    Sum,
    Avg,
    Min,
    Max,
}

/// A step of a JSON path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsonKey {
    Key(Name),
    Index(u32),
}

/// Raw SQL with bound values: `score * {multiplier} > {minimum}`.
#[derive(Debug, Clone)]
pub struct Raw<V> {
    pub parts: Vec<RawPart<V>>,
}

#[derive(Debug, Clone)]
pub enum RawPart<V> {
    Sql(Name),
    Value(V),
    /// Values bound one placeholder each, separated by commas: `{...ids}`.
    List(Vec<V>),
    /// An expression, such as `NULL` or a subquery.
    Expr(Box<Expr<V>>),
}

/// A boolean condition.
#[derive(Debug, Clone)]
pub enum Condition<V> {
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
pub enum Compare {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Debug, Clone)]
pub enum InList<V> {
    Values(Vec<Expr<V>>),
    Query(Box<Query<V>>),
}

/// A `LIKE` pattern. The compiler escapes literal text and translates patterns per dialect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LikePattern {
    pub text: String,
    pub kind: LikeKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LikeKind {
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
pub enum Query<V> {
    Select(Box<Select<V>>),
    Union(Box<Union<V>>),
}

#[derive(Debug, Clone)]
pub struct Select<V> {
    pub distinct: Distinct<V>,
    /// Empty selects `*`.
    pub columns: Vec<Selection<V>>,
    pub from: Option<Source<V>>,
    pub joins: Vec<Join<V>>,
    /// Conditions joined with `AND`.
    pub filter: Vec<Condition<V>>,
    pub group_by: Vec<Expr<V>>,
    pub having: Vec<Condition<V>>,
    pub order_by: Vec<Order<V>>,
    pub limit: Option<u64>,
    pub offset: Option<u64>,
    pub lock: Option<Lock>,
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
pub enum Distinct<V> {
    No,
    Rows,
    /// Postgres's `DISTINCT ON (..)`.
    On(Vec<Expr<V>>),
}

#[derive(Debug, Clone)]
pub struct Selection<V> {
    pub expr: Expr<V>,
    pub alias: Option<Name>,
}

#[derive(Debug, Clone)]
pub struct Join<V> {
    pub kind: JoinKind,
    pub source: Source<V>,
    pub on: Option<Condition<V>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinKind {
    Inner,
    Left,
    Right,
    Cross,
}

#[derive(Debug, Clone)]
pub struct Order<V> {
    pub expr: Expr<V>,
    pub descending: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lock {
    pub mode: LockMode,
    pub wait: LockWait,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockMode {
    Update,
    Share,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockWait {
    Wait,
    NoWait,
    SkipLocked,
}

/// Selects combined with `UNION`, with ordering and limits for the whole.
#[derive(Debug, Clone)]
pub struct Union<V> {
    pub first: Select<V>,
    /// Each further select, and whether it is `UNION ALL`.
    pub rest: Vec<(bool, Select<V>)>,
    pub order_by: Vec<Order<V>>,
    pub limit: Option<u64>,
    pub offset: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct Insert<V> {
    pub table: Table,
    pub columns: Vec<Name>,
    pub source: InsertSource<V>,
    pub conflict: Option<Conflict<V>>,
    pub returning: Vec<Selection<V>>,
}

#[derive(Debug, Clone)]
pub enum InsertSource<V> {
    /// Rows of values, one per column.
    Values(Vec<Vec<Expr<V>>>),
    Query(Box<Query<V>>),
    /// One row of the columns' defaults.
    Defaults,
}

/// What an insert does when it would violate a unique index.
#[derive(Debug, Clone)]
pub struct Conflict<V> {
    /// The unique columns. Required for an update on Postgres and SQLite; MySQL uses every
    /// unique index.
    pub target: Vec<Name>,
    pub action: ConflictAction<V>,
}

#[derive(Debug, Clone)]
pub enum ConflictAction<V> {
    Ignore,
    Update(Vec<Assignment<V>>),
}

/// `column = value`, or a value inside a JSON column.
#[derive(Debug, Clone)]
pub struct Assignment<V> {
    pub column: Name,
    pub path: Vec<JsonKey>,
    pub value: Expr<V>,
}

#[derive(Debug, Clone)]
pub struct Update<V> {
    pub table: Table,
    pub set: Vec<Assignment<V>>,
    pub filter: Vec<Condition<V>>,
    pub returning: Vec<Selection<V>>,
}

#[derive(Debug, Clone)]
pub struct Delete<V> {
    pub table: Table,
    pub filter: Vec<Condition<V>>,
    pub returning: Vec<Selection<V>>,
}

/// A statement to compile.
#[derive(Debug, Clone)]
pub enum Statement<V> {
    Query(Query<V>),
    Insert(Insert<V>),
    Update(Update<V>),
    Delete(Delete<V>),
    /// Removes every row of a table.
    Truncate(Table),
    /// Raw SQL with bound values (`query!`).
    Raw(Raw<V>),
}

// Converting bound values, for narrowing.

/// Applies `f` to each item of a vector.
fn map_all<T, U>(items: Vec<T>, mut f: impl FnMut(T) -> U) -> Vec<U> {
    items.into_iter().map(&mut f).collect()
}

impl<V> Expr<V> {
    /// Converts every bound value with `f`.
    pub(crate) fn map<W>(self, f: &mut impl FnMut(V) -> W) -> Expr<W> {
        match self {
            Expr::Column(column) => Expr::Column(column),
            Expr::All(table) => Expr::All(table),
            Expr::Value(value) => Expr::Value(f(value)),
            Expr::Null => Expr::Null,
            Expr::Arithmetic(left, op, right) => Expr::Arithmetic(Box::new(left.map(f)), op, Box::new(right.map(f))),
            Expr::Function(function, args) => Expr::Function(function, map_all(args, |e| e.map(f))),
            Expr::Aggregate(aggregate, arg) => Expr::Aggregate(aggregate, Box::new(arg.map(f))),
            Expr::Json { target, path, as_text } => Expr::Json {
                target: Box::new(target.map(f)),
                path,
                as_text,
            },
            Expr::Subquery(query) => Expr::Subquery(Box::new(query.map(f))),
            Expr::Condition(condition) => Expr::Condition(Box::new(condition.map(f))),
            Expr::Case(arms, otherwise) => Expr::Case(
                map_all(arms, |(when, then)| (when.map(f), then.map(f))),
                otherwise.map(|e| Box::new(e.map(f))),
            ),
            Expr::Excluded(column) => Expr::Excluded(column),
            Expr::Cast(expr, cast) => Expr::Cast(Box::new(expr.map(f)), cast),
            Expr::Raw(raw) => Expr::Raw(raw.map(f)),
        }
    }
}

impl<V> Raw<V> {
    pub(crate) fn map<W>(self, f: &mut impl FnMut(V) -> W) -> Raw<W> {
        Raw {
            parts: map_all(self.parts, |part| match part {
                RawPart::Sql(sql) => RawPart::Sql(sql),
                RawPart::Value(value) => RawPart::Value(f(value)),
                RawPart::List(values) => RawPart::List(map_all(values, &mut *f)),
                RawPart::Expr(expr) => RawPart::Expr(Box::new(expr.map(f))),
            }),
        }
    }
}

impl<V> Condition<V> {
    pub(crate) fn map<W>(self, f: &mut impl FnMut(V) -> W) -> Condition<W> {
        match self {
            Condition::Compare(left, op, right) => Condition::Compare(left.map(f), op, right.map(f)),
            Condition::In { expr, list, negated } => Condition::In {
                expr: expr.map(f),
                list: match list {
                    InList::Values(values) => InList::Values(map_all(values, |e| e.map(f))),
                    InList::Query(query) => InList::Query(Box::new(query.map(f))),
                },
                negated,
            },
            Condition::Null { expr, negated } => Condition::Null {
                expr: expr.map(f),
                negated,
            },
            Condition::Between {
                expr,
                low,
                high,
                negated,
            } => Condition::Between {
                expr: expr.map(f),
                low: low.map(f),
                high: high.map(f),
                negated,
            },
            Condition::Like {
                expr,
                pattern,
                case_sensitive,
                negated,
            } => Condition::Like {
                expr: expr.map(f),
                pattern,
                case_sensitive,
                negated,
            },
            Condition::DistinctFrom { left, right, negated } => Condition::DistinctFrom {
                left: left.map(f),
                right: right.map(f),
                negated,
            },
            Condition::Exists { query, negated } => Condition::Exists {
                query: Box::new(query.map(f)),
                negated,
            },
            Condition::All(conditions) => Condition::All(map_all(conditions, |c| c.map(f))),
            Condition::Any(conditions) => Condition::Any(map_all(conditions, |c| c.map(f))),
            Condition::Not(condition) => Condition::Not(Box::new(condition.map(f))),
            Condition::JsonContains { target, value } => Condition::JsonContains {
                target: target.map(f),
                value: value.map(f),
            },
            Condition::JsonHasKey { target, path } => Condition::JsonHasKey {
                target: target.map(f),
                path,
            },
            Condition::Expr(expr) => Condition::Expr(expr.map(f)),
        }
    }
}

impl<V> Query<V> {
    pub(crate) fn map<W>(self, f: &mut impl FnMut(V) -> W) -> Query<W> {
        match self {
            Query::Select(select) => Query::Select(Box::new(select.map(f))),
            Query::Union(union) => {
                let Union {
                    first,
                    rest,
                    order_by,
                    limit,
                    offset,
                } = *union;
                Query::Union(Box::new(Union {
                    first: first.map(f),
                    rest: map_all(rest, |(all, select)| (all, select.map(f))),
                    order_by: map_all(order_by, |o| o.map(f)),
                    limit,
                    offset,
                }))
            }
        }
    }
}

impl<V> Source<V> {
    pub(crate) fn map<W>(self, f: &mut impl FnMut(V) -> W) -> Source<W> {
        match self {
            Source::Table(table) => Source::Table(table),
            Source::Subquery(query, alias) => Source::Subquery(Box::new(query.map(f)), alias),
        }
    }
}

impl<V> Select<V> {
    pub(crate) fn map<W>(self, f: &mut impl FnMut(V) -> W) -> Select<W> {
        Select {
            distinct: match self.distinct {
                Distinct::No => Distinct::No,
                Distinct::Rows => Distinct::Rows,
                Distinct::On(exprs) => Distinct::On(map_all(exprs, |e| e.map(f))),
            },
            columns: map_all(self.columns, |s| s.map(f)),
            from: self.from.map(|source| source.map(f)),
            joins: map_all(self.joins, |join| Join {
                kind: join.kind,
                source: join.source.map(f),
                on: join.on.map(|c| c.map(f)),
            }),
            filter: map_all(self.filter, |c| c.map(f)),
            group_by: map_all(self.group_by, |e| e.map(f)),
            having: map_all(self.having, |c| c.map(f)),
            order_by: map_all(self.order_by, |o| o.map(f)),
            limit: self.limit,
            offset: self.offset,
            lock: self.lock,
        }
    }
}

impl<V> Selection<V> {
    pub(crate) fn map<W>(self, f: &mut impl FnMut(V) -> W) -> Selection<W> {
        Selection {
            expr: self.expr.map(f),
            alias: self.alias,
        }
    }
}

impl<V> Order<V> {
    pub(crate) fn map<W>(self, f: &mut impl FnMut(V) -> W) -> Order<W> {
        Order {
            expr: self.expr.map(f),
            descending: self.descending,
        }
    }
}
