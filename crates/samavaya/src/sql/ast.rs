//! The expression tree every query front end builds: model queries, typed tables, `db::table`
//! and raw fragments (decision 0007).
//!
//! The tree is generic over its bound-value type `V`, so it derives `Clone` without requiring
//! anything of the backend. Queries use `V = Value<DB>`; [`map`](Expr::map) converts the values,
//! which narrowing a query to a concrete backend uses.

use std::borrow::Cow;

/// An identifier, unquoted: a table, column or alias name.
pub(crate) type Name = Cow<'static, str>;

#[cfg(feature = "schema")]
pub(crate) mod ddl;

/// A table, optionally qualified by a schema and given an alias.
#[derive(Debug, Clone, PartialEq, Eq)]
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
    /// `ROW_NUMBER() OVER (PARTITION BY .. ORDER BY ..)`, which numbers each partition's rows
    /// from 1.
    RowNumber {
        partition: Vec<Expr<V>>,
        order: Vec<Order<V>>,
    },
    /// A full-text search's relevance score.
    SearchRank(Box<TextSearch<V>>),
    /// A row of values, `(a, b)`: an embedded value's columns, which writes spread over them.
    Row(Vec<Expr<V>>),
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
    /// Text, as the database prints the value.
    Text,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arithmetic {
    Add,
    Subtract,
    Multiply,
    Divide,
    /// Integer division: `DIV` on MySQL and MariaDB, whose `/` returns a decimal.
    IntegerDivide,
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
    /// A full-text search match.
    Search(Box<TextSearch<V>>),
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
    /// Keys a batched load matches. On Postgres, `array` (the keys bound as one array, when
    /// their type has one) compiles to `= ANY($1)`, a statement the same for any number of keys;
    /// elsewhere the keys are an `IN` list.
    Keys {
        array: Option<V>,
        values: Vec<Expr<V>>,
    },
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lock {
    pub mode: LockMode,
    pub wait: LockWait,
    /// The tables whose rows to lock (`FOR UPDATE OF ..`); empty locks every table's.
    pub of: Vec<Name>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockMode {
    Update,
    Share,
    /// Postgres's `FOR NO KEY UPDATE`.
    NoKeyUpdate,
    /// Postgres's `FOR KEY SHARE`.
    KeyShare,
}

/// A full-text search of columns for terms.
#[derive(Debug, Clone)]
pub struct TextSearch<V> {
    pub columns: Vec<Expr<V>>,
    pub terms: Expr<V>,
    pub mode: SearchMode,
    /// Postgres's text search configuration; `english` when unset.
    pub language: Option<Name>,
}

/// How a full-text search reads its terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchMode {
    /// Natural language: the words, in any order.
    Natural,
    /// Postgres's web search syntax.
    Websearch,
    /// Postgres: the words next to each other, in order.
    Phrase,
    /// MySQL's boolean mode.
    Boolean,
    /// MySQL's query expansion.
    Expanded,
}

impl<V> TextSearch<V> {
    pub(crate) fn map<W>(self, f: &mut impl FnMut(V) -> W) -> TextSearch<W> {
        TextSearch {
            columns: map_all(self.columns, |e| e.map(f)),
            terms: self.terms.map(f),
            mode: self.mode,
            language: self.language,
        }
    }

    fn rename_table(&mut self, from: &str, to: &str) {
        self.columns.iter_mut().for_each(|e| e.rename_table(from, to));
        self.terms.rename_table(from, to);
    }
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
pub(crate) struct Insert<V> {
    pub table: Table,
    pub columns: Vec<Name>,
    pub source: InsertSource<V>,
    pub conflict: Option<Conflict<V>>,
    pub returning: Vec<Selection<V>>,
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
    pub target: Vec<Name>,
    pub action: ConflictAction<V>,
}

#[derive(Debug, Clone)]
pub(crate) enum ConflictAction<V> {
    Ignore,
    Update(Vec<Assignment<V>>),
}

/// `column = value`, or a value inside a JSON column.
#[derive(Debug, Clone)]
pub(crate) struct Assignment<V> {
    pub column: Name,
    pub path: Vec<JsonKey>,
    pub value: Expr<V>,
}

#[derive(Debug, Clone)]
pub(crate) struct Update<V> {
    pub table: Table,
    pub set: Vec<Assignment<V>>,
    pub filter: Vec<Condition<V>>,
    pub returning: Vec<Selection<V>>,
}

#[derive(Debug, Clone)]
pub(crate) struct Delete<V> {
    pub table: Table,
    pub filter: Vec<Condition<V>>,
    pub returning: Vec<Selection<V>>,
}

/// A statement to compile.
#[derive(Debug, Clone)]
pub(crate) enum Statement<V> {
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
            Expr::RowNumber { partition, order } => Expr::RowNumber {
                partition: map_all(partition, |e| e.map(f)),
                order: map_all(order, |o| o.map(f)),
            },
            Expr::SearchRank(search) => Expr::SearchRank(Box::new(search.map(f))),
            Expr::Row(values) => Expr::Row(map_all(values, |e| e.map(f))),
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
                    InList::Keys { array, values } => InList::Keys {
                        array: array.map(&mut *f),
                        values: map_all(values, |e| e.map(f)),
                    },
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
            Condition::Search(search) => Condition::Search(Box::new(search.map(f))),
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

// Requalifying columns, for relation subqueries that alias their table.

impl<V> Expr<V> {
    /// Makes columns qualified by `from` qualified by `to` instead, except inside subqueries
    /// where `from` names a table of their own.
    pub(crate) fn rename_table(&mut self, from: &str, to: &str) {
        match self {
            Expr::Column(column) => {
                if column.table.as_deref() == Some(from) {
                    column.table = Some(to.to_owned().into());
                }
            }
            Expr::All(table) => {
                if table.as_deref() == Some(from) {
                    *table = Some(to.to_owned().into());
                }
            }
            Expr::Value(_) | Expr::Null | Expr::Excluded(_) => {}
            Expr::Arithmetic(left, _, right) => {
                left.rename_table(from, to);
                right.rename_table(from, to);
            }
            Expr::Function(_, args) => args.iter_mut().for_each(|e| e.rename_table(from, to)),
            Expr::Aggregate(_, arg) | Expr::Cast(arg, _) => arg.rename_table(from, to),
            Expr::Json { target, .. } => target.rename_table(from, to),
            Expr::Subquery(query) => query.rename_table(from, to),
            Expr::Condition(condition) => condition.rename_table(from, to),
            Expr::Case(arms, otherwise) => {
                for (when, then) in arms {
                    when.rename_table(from, to);
                    then.rename_table(from, to);
                }
                if let Some(otherwise) = otherwise {
                    otherwise.rename_table(from, to);
                }
            }
            Expr::RowNumber { partition, order } => {
                partition.iter_mut().for_each(|e| e.rename_table(from, to));
                order.iter_mut().for_each(|o| o.expr.rename_table(from, to));
            }
            Expr::SearchRank(search) => search.rename_table(from, to),
            Expr::Row(values) => values.iter_mut().for_each(|e| e.rename_table(from, to)),
            Expr::Raw(raw) => {
                for part in &mut raw.parts {
                    if let RawPart::Expr(expr) = part {
                        expr.rename_table(from, to);
                    }
                }
            }
        }
    }

    fn names(&self, out: &mut Vec<String>) {
        match self {
            Expr::Subquery(query) => query.names(out),
            Expr::Condition(condition) => condition.names(out),
            Expr::Arithmetic(left, _, right) => {
                left.names(out);
                right.names(out);
            }
            Expr::Function(_, args) => args.iter().for_each(|e| e.names(out)),
            Expr::Aggregate(_, arg) | Expr::Cast(arg, _) => arg.names(out),
            Expr::Case(arms, otherwise) => {
                for (when, then) in arms {
                    when.names(out);
                    then.names(out);
                }
                if let Some(otherwise) = otherwise {
                    otherwise.names(out);
                }
            }
            _ => {}
        }
    }
}

impl<V> Condition<V> {
    /// See [`Expr::rename_table`].
    pub(crate) fn rename_table(&mut self, from: &str, to: &str) {
        match self {
            Condition::Compare(left, _, right) => {
                left.rename_table(from, to);
                right.rename_table(from, to);
            }
            Condition::In { expr, list, .. } => {
                expr.rename_table(from, to);
                match list {
                    InList::Values(values) | InList::Keys { values, .. } => {
                        values.iter_mut().for_each(|e| e.rename_table(from, to));
                    }
                    InList::Query(query) => query.rename_table(from, to),
                }
            }
            Condition::Null { expr, .. } | Condition::Like { expr, .. } | Condition::Expr(expr) => {
                expr.rename_table(from, to);
            }
            Condition::Between { expr, low, high, .. } => {
                expr.rename_table(from, to);
                low.rename_table(from, to);
                high.rename_table(from, to);
            }
            Condition::DistinctFrom { left, right, .. } => {
                left.rename_table(from, to);
                right.rename_table(from, to);
            }
            Condition::Exists { query, .. } => query.rename_table(from, to),
            Condition::All(conditions) | Condition::Any(conditions) => {
                conditions.iter_mut().for_each(|c| c.rename_table(from, to));
            }
            Condition::Not(condition) => condition.rename_table(from, to),
            Condition::JsonContains { target, value } => {
                target.rename_table(from, to);
                value.rename_table(from, to);
            }
            Condition::JsonHasKey { target, .. } => target.rename_table(from, to),
            Condition::Search(search) => search.rename_table(from, to),
        }
    }

    /// The table names and aliases the condition's subqueries bind.
    pub(crate) fn names(&self, out: &mut Vec<String>) {
        match self {
            Condition::Compare(left, _, right) | Condition::DistinctFrom { left, right, .. } => {
                left.names(out);
                right.names(out);
            }
            Condition::In { expr, list, .. } => {
                expr.names(out);
                if let InList::Query(query) = list {
                    query.names(out);
                }
            }
            Condition::Null { expr, .. } | Condition::Like { expr, .. } | Condition::Expr(expr) => expr.names(out),
            Condition::Exists { query, .. } => query.names(out),
            Condition::All(conditions) | Condition::Any(conditions) => {
                conditions.iter().for_each(|c| c.names(out));
            }
            Condition::Not(condition) => condition.names(out),
            _ => {}
        }
    }
}

impl<V> Query<V> {
    /// See [`Expr::rename_table`].
    pub(crate) fn rename_table(&mut self, from: &str, to: &str) {
        match self {
            Query::Select(select) => select.rename_table(from, to),
            Query::Union(union) => {
                union.first.rename_table(from, to);
                for (_, select) in &mut union.rest {
                    select.rename_table(from, to);
                }
            }
        }
    }

    fn names(&self, out: &mut Vec<String>) {
        match self {
            Query::Select(select) => select.names(out),
            Query::Union(union) => {
                union.first.names(out);
                union.rest.iter().for_each(|(_, select)| select.names(out));
            }
        }
    }
}

impl<V> Source<V> {
    /// The name the source is known by in its query.
    pub(crate) fn binding(&self) -> &str {
        match self {
            Source::Table(table) => table.alias.as_deref().unwrap_or(&table.name),
            Source::Subquery(_, alias) => alias,
        }
    }
}

impl<V> Select<V> {
    /// Whether the select names a table or alias `name` itself.
    fn binds(&self, name: &str) -> bool {
        self.from
            .iter()
            .chain(self.joins.iter().map(|j| &j.source))
            .any(|s| s.binding() == name)
    }

    /// See [`Expr::rename_table`].
    pub(crate) fn rename_table(&mut self, from: &str, to: &str) {
        if self.binds(from) {
            return;
        }
        if let Distinct::On(exprs) = &mut self.distinct {
            exprs.iter_mut().for_each(|e| e.rename_table(from, to));
        }
        self.columns.iter_mut().for_each(|s| s.expr.rename_table(from, to));
        for join in &mut self.joins {
            if let Some(on) = &mut join.on {
                on.rename_table(from, to);
            }
        }
        self.filter.iter_mut().for_each(|c| c.rename_table(from, to));
        self.group_by.iter_mut().for_each(|e| e.rename_table(from, to));
        self.having.iter_mut().for_each(|c| c.rename_table(from, to));
        self.order_by.iter_mut().for_each(|o| o.expr.rename_table(from, to));
    }

    /// The table names and aliases the select and its subqueries bind.
    pub(crate) fn names(&self, out: &mut Vec<String>) {
        for source in self.from.iter().chain(self.joins.iter().map(|j| &j.source)) {
            out.push(source.binding().to_owned());
            if let Source::Subquery(query, _) = source {
                query.names(out);
            }
        }
        self.columns.iter().for_each(|s| s.expr.names(out));
        for join in &self.joins {
            if let Some(on) = &join.on {
                on.names(out);
            }
        }
        self.filter.iter().for_each(|c| c.names(out));
        self.having.iter().for_each(|c| c.names(out));
    }
}
