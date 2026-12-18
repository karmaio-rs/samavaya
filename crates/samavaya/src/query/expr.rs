//! Untyped expressions and conditions: `col("votes").gt(100) & col("name").starts_with("T")`.

use std::borrow::Borrow;
use std::fmt;
use std::marker::PhantomData;
use std::ops::{Add, BitAnd, BitOr, Div, Mul, Not, Rem, Sub};

use samavaya_db::any::Any;
use samavaya_db::types::Untyped;
use samavaya_db::{Encode, Type};

use super::Builder;
use crate::backend::Backend;
use crate::sql::Value;
use crate::sql::ast::{
    self, Aggregate, Arithmetic, ColumnRef, Compare, Function, InList, JsonKey, LikeKind, LikePattern, Name, RawPart,
};

/// Implements `Clone` and `Debug` without the bounds a derive would put on `DB`.
macro_rules! wrapper_impls {
    ($($ty:ident),*) => {$(
        impl<DB: Backend> Clone for $ty<DB> {
            fn clone(&self) -> Self {
                Self(self.0.clone())
            }
        }

        impl<DB: Backend> fmt::Debug for $ty<DB> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }
    )*};
}

/// A SQL expression: a column, a bound value, or a function, aggregate or calculation of them.
///
/// Build one with [`col`](crate::db::col), [`val`](crate::db::val) or [`raw`](fn@crate::db::raw) (or [`raw!`](macro@crate::db::raw) with captures),
/// and compare it to get a [`Condition`]. Rust values convert into expressions wherever a method
/// takes [`IntoExpr`].
pub struct Expr<DB: Backend = Any>(pub(crate) ast::Expr<Value<DB>>);

/// A boolean condition, for [`filter`](Builder::filter), [`having`](Builder::having) and joins.
///
/// Combine conditions with `&` (and), `|` (or) and `!` (not).
pub struct Condition<DB: Backend = Any>(pub(crate) ast::Condition<Value<DB>>);

/// A column or expression to sort by, from [`Expr::asc`] or [`Expr::desc`].
pub struct Order<DB: Backend = Any>(pub(crate) ast::Order<Value<DB>>);

/// An expression to select, optionally with an alias, from [`Expr::alias`].
pub struct Selection<DB: Backend = Any>(pub(crate) ast::Selection<Value<DB>>);

/// A table or a subquery to read from or join, from a table name or [`sub`](crate::db::sub).
pub struct Source<DB: Backend = Any>(pub(crate) ast::Source<Value<DB>>);

wrapper_impls!(Expr, Condition, Order, Selection, Source);

// Names.

/// Parses `"table.column"`, `"*"`, `"table.*"` and JSON paths: `"options->theme"` is the text at
/// `theme` inside the JSON column `options`, and `"tags->list[0]"` indexes an array.
pub(crate) fn parse_column<DB: Backend>(name: &str) -> ast::Expr<Value<DB>> {
    let (column, path) = match name.split_once("->") {
        Some((column, path)) => (column.trim(), Some(path)),
        None => (name.trim(), None),
    };

    let (table, column) = match column.rsplit_once('.') {
        Some((table, column)) => (Some(Name::from(table.to_owned())), column),
        None => (None, column),
    };

    let expr = if column == "*" {
        ast::Expr::All(table)
    } else {
        ast::Expr::Column(ColumnRef::new(table, column.to_owned()))
    };

    match path {
        Some(path) => ast::Expr::Json {
            target: Box::new(expr),
            path: parse_json_path(path),
            as_text: true,
        },
        None => expr,
    }
}

/// Parses `"a->b[0]->c"` into keys and array indexes.
pub(crate) fn parse_json_path(path: &str) -> Vec<JsonKey> {
    let mut keys = Vec::new();
    for step in path.split("->") {
        let step = step.trim();
        let (key, indexes) = match step.find('[') {
            Some(at) => step.split_at(at),
            None => (step, ""),
        };
        if !key.is_empty() {
            keys.push(JsonKey::Key(key.to_owned().into()));
        }
        for index in indexes.split('[').filter(|i| !i.is_empty()) {
            match index.trim_end_matches(']').trim().parse() {
                Ok(index) => keys.push(JsonKey::Index(index)),
                Err(_) => keys.push(JsonKey::Key(index.trim_end_matches(']').to_owned().into())),
            }
        }
    }
    keys
}

/// Splits `"expression as alias"` (any case of `as`).
pub(crate) fn split_alias(text: &str) -> (&str, Option<&str>) {
    let lower = text.to_ascii_lowercase();
    match lower.rfind(" as ") {
        Some(at) => (text[..at].trim(), Some(text[at + 4..].trim())),
        None => (text.trim(), None),
    }
}

/// Parses `"schema.table as alias"`.
pub(crate) fn parse_table(text: &str) -> ast::Table {
    let (name, alias) = split_alias(text);
    let mut table = match name.rsplit_once('.') {
        Some((schema, name)) => {
            let mut table = ast::Table::new(name.to_owned());
            table.schema = Some(schema.to_owned().into());
            table
        }
        None => ast::Table::new(name.to_owned()),
    };
    table.alias = alias.map(|alias| alias.to_owned().into());
    table
}

// Conversions.

/// A value or expression usable in a query on `DB`.
///
/// Implemented for expressions, single-column subqueries, and the Rust types the backend encodes:
/// numbers, `bool`, strings (bound untyped, and `&str` copied), bytes, `Option`s of them (`None`
/// is `NULL`), and the date, time, JSON, UUID and other types of the enabled features. Other types the backend encodes go
/// through [`val`](crate::db::val).
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be used as a value in a query on `{DB}`",
    label = "not a value for this query",
    note = "wrap another type that implements `Encode` and `Type` for the backend in `db::val(..)`",
    note = "a type only one backend supports needs a query narrowed to it: `.narrow::<Postgres>()`"
)]
pub trait IntoExpr<DB: Backend> {
    /// Converts `self` into an expression.
    fn into_expr(self) -> Expr<DB>;

    /// `keys` bound as one array, which batched loads compare with `= ANY(..)` on Postgres.
    /// Not public API.
    #[doc(hidden)]
    fn __key_array(keys: &[Self]) -> Option<Value<DB>>
    where
        Self: Sized,
    {
        let _ = keys;
        None
    }
}

/// The body of [`IntoExpr::__key_array`] for a key type that binds as an array.
#[cfg(feature = "_backend")]
macro_rules! key_array {
    () => {
        fn __key_array(keys: &[Self]) -> Option<Value<DB>> {
            DB::key_array(keys)
        }
    };
}

#[cfg(not(feature = "_backend"))]
macro_rules! key_array {
    () => {};
}

impl<DB: Backend> IntoExpr<DB> for Expr<DB> {
    #[inline]
    fn into_expr(self) -> Expr<DB> {
        self
    }
}

/// A single-column subquery, used as a value.
impl<M, DB: Backend> IntoExpr<DB> for Builder<M, DB> {
    fn into_expr(self) -> Expr<DB> {
        Expr(ast::Expr::Subquery(Box::new(self.into_query())))
    }
}

/// Text, bound [untyped](samavaya_db::types::Untyped): Postgres infers its type from where it
/// is used, so it compares with enum, `citext` and date columns as a string literal would.
impl<DB: Backend> IntoExpr<DB> for String
where
    Untyped: Encode<DB> + Type<DB>,
{
    fn into_expr(self) -> Expr<DB> {
        Expr(ast::Expr::Value(Value::untyped(Untyped(self))))
    }

    key_array!();
}

/// Copies the text, bound like a `String`.
impl<DB: Backend> IntoExpr<DB> for &str
where
    Untyped: Encode<DB> + Type<DB>,
{
    fn into_expr(self) -> Expr<DB> {
        self.to_owned().into_expr()
    }
}

/// The value, or an untyped SQL `NULL` for `None`, which takes the type of where it is used.
impl<DB: Backend, T: IntoExpr<DB>> IntoExpr<DB> for Option<T> {
    fn into_expr(self) -> Expr<DB> {
        match self {
            Some(value) => value.into_expr(),
            None => Expr(ast::Expr::Null),
        }
    }
}

/// Copies the bytes.
impl<DB: Backend> IntoExpr<DB> for &[u8]
where
    Vec<u8>: Encode<DB> + Type<DB>,
{
    fn into_expr(self) -> Expr<DB> {
        self.to_vec().into_expr()
    }
}

/// Clones the value.
impl<DB: Backend, T: IntoExpr<DB> + Clone> IntoExpr<DB> for &T {
    fn into_expr(self) -> Expr<DB> {
        self.clone().into_expr()
    }
}

/// Implements `IntoExpr` for types bound as values.
macro_rules! value_types {
    ($( $(#[$attr:meta])* [$($generics:tt)*] $ty:ty ),* $(,)?) => {$(
        $(#[$attr])*
        impl<DB: Backend, $($generics)*> IntoExpr<DB> for $ty
        where
            $ty: Encode<DB> + Type<DB> + 'static,
        {
            #[inline]
            fn into_expr(self) -> Expr<DB> {
                Expr(ast::Expr::Value(Value::new(self)))
            }
        }
    )*};
}

/// Implements `IntoExpr` for key types that also bind as one array.
macro_rules! key_types {
    ($( $(#[$attr:meta])* $ty:ty ),* $(,)?) => {$(
        $(#[$attr])*
        impl<DB: Backend> IntoExpr<DB> for $ty
        where
            $ty: Encode<DB> + Type<DB> + 'static,
        {
            #[inline]
            fn into_expr(self) -> Expr<DB> {
                Expr(ast::Expr::Value(Value::new(self)))
            }

            key_array!();
        }
    )*};
}

key_types!(
    i16,
    i32,
    i64,
    #[cfg(feature = "uuid")]
    samavaya_db::types::Uuid
);

value_types!(
    [] bool,
    [] i8,
    [] u8,
    [] u16,
    [] u32,
    [] u64,
    [] f32,
    [] f64,
    [T] Vec<T>,
    [T] samavaya_db::types::Text<T>,
    [] std::time::Duration,
    [] std::net::IpAddr,
    #[cfg(feature = "json")] [T] samavaya_db::types::Json<T>,
    #[cfg(feature = "json")] [] samavaya_db::types::JsonValue,
    #[cfg(feature = "jiff")] [] samavaya_db::types::jiff::civil::Date,
    #[cfg(feature = "jiff")] [] samavaya_db::types::jiff::civil::Time,
    #[cfg(feature = "jiff")] [] samavaya_db::types::jiff::civil::DateTime,
    #[cfg(feature = "jiff")] [] samavaya_db::types::jiff::Timestamp,
    #[cfg(feature = "jiff")] [] samavaya_db::types::jiff::SignedDuration,
    #[cfg(feature = "jiff")] [] samavaya_db::types::jiff::Span,
    #[cfg(feature = "rust_decimal")] [] samavaya_db::types::Decimal,
    #[cfg(feature = "bigdecimal")] [] samavaya_db::types::BigDecimal,
    #[cfg(feature = "ipnet")] [] samavaya_db::types::ipnet::IpNet,
    #[cfg(feature = "ipnetwork")] [] samavaya_db::types::ipnetwork::IpNetwork,
    #[cfg(feature = "mac_address")] [] samavaya_db::types::mac_address::MacAddress,
    #[cfg(feature = "bit-vec")] [] samavaya_db::types::BitVec,
);

/// A column or expression, where a method expects one: a string is a column name, as for
/// [`col`](crate::db::col).
pub trait IntoColumn<DB: Backend> {
    /// Converts `self` into an expression.
    fn into_column(self) -> Expr<DB>;
}

impl<DB: Backend> IntoColumn<DB> for &str {
    fn into_column(self) -> Expr<DB> {
        Expr(parse_column(self))
    }
}

impl<DB: Backend> IntoColumn<DB> for String {
    fn into_column(self) -> Expr<DB> {
        Expr(parse_column(&self))
    }
}

impl<DB: Backend> IntoColumn<DB> for Expr<DB> {
    fn into_column(self) -> Expr<DB> {
        self
    }
}

/// What to sort by: a column name (ascending), an expression (ascending), or an [`Order`].
pub trait IntoOrder<DB: Backend> {
    /// Converts `self` into an order.
    fn into_order(self) -> Order<DB>;
}

impl<DB: Backend> IntoOrder<DB> for Order<DB> {
    fn into_order(self) -> Order<DB> {
        self
    }
}

impl<DB: Backend> IntoOrder<DB> for Expr<DB> {
    fn into_order(self) -> Order<DB> {
        self.asc()
    }
}

impl<DB: Backend> IntoOrder<DB> for &str {
    fn into_order(self) -> Order<DB> {
        Expr(parse_column(self)).asc()
    }
}

/// One selected expression: a column name (`"name"`, `"users.name as author"`), an expression,
/// or a [`Selection`] with an alias.
pub trait IntoSelection<DB: Backend> {
    /// Converts `self` into a selection.
    fn into_selection(self) -> Selection<DB>;
}

impl<DB: Backend> IntoSelection<DB> for Selection<DB> {
    fn into_selection(self) -> Selection<DB> {
        self
    }
}

impl<DB: Backend> IntoSelection<DB> for Expr<DB> {
    fn into_selection(self) -> Selection<DB> {
        Selection(ast::Selection {
            expr: self.0,
            alias: None,
        })
    }
}

impl<DB: Backend> IntoSelection<DB> for &str {
    fn into_selection(self) -> Selection<DB> {
        let (column, alias) = split_alias(self);
        Selection(ast::Selection {
            expr: parse_column(column),
            alias: alias.map(|alias| alias.to_owned().into()),
        })
    }
}

/// What a query selects: untyped names and expressions (one [`IntoSelection`], or an array,
/// `Vec` or tuple of them), whose rows are read with `get::<T>()`, or typed
/// [`Column`](crate::db::Column)s and [`Typed`](crate::db::Typed) expressions (one, or a tuple
/// of them), whose rows are tuples of their types. A tuple mixing the two selects untyped rows.
pub trait IntoSelections<DB: Backend> {
    /// The rows the query then returns: `()` for untyped selections, which name the row type when
    /// read, or a tuple of the typed columns' types.
    type Rows;

    /// Converts `self` into selections.
    fn into_selections(self) -> Vec<Selection<DB>>;
}

macro_rules! single_selections {
    ($($ty:ty),*) => {$(
        impl<DB: Backend> IntoSelections<DB> for $ty {
            type Rows = ();

            fn into_selections(self) -> Vec<Selection<DB>> {
                vec![self.into_selection()]
            }
        }
    )*};
}

single_selections!(Selection<DB>, Expr<DB>, &str);

impl<DB: Backend, S: IntoSelection<DB>, const N: usize> IntoSelections<DB> for [S; N] {
    type Rows = ();

    fn into_selections(self) -> Vec<Selection<DB>> {
        self.into_iter().map(IntoSelection::into_selection).collect()
    }
}

impl<DB: Backend, S: IntoSelection<DB>> IntoSelections<DB> for Vec<S> {
    type Rows = ();

    fn into_selections(self) -> Vec<Selection<DB>> {
        self.into_iter().map(IntoSelection::into_selection).collect()
    }
}

/// One element of a tuple a query selects: a column name, an expression or a [`Selection`]
/// (untyped), or a typed [`Column`](crate::db::Column) or [`Typed`](crate::db::Typed)
/// expression. A tuple of typed elements returns rows of their types; a tuple with any untyped
/// element returns untyped rows. Not public API.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be selected in a tuple",
    label = "expected a column name, an expression, a typed column or a typed expression"
)]
pub trait SelectionItem<DB: Backend> {
    /// [`Known`] with the value type of a typed element, [`Unknown`] for an untyped one.
    type Row;

    fn into_item(self) -> Selection<DB>;
}

/// The value type of a typed selection. Not public API.
#[doc(hidden)]
pub struct Known<T>(PhantomData<fn() -> T>);

/// An untyped selection. Not public API.
#[doc(hidden)]
pub struct Unknown;

macro_rules! untyped_items {
    ($($ty:ty),*) => {$(
        impl<DB: Backend> SelectionItem<DB> for $ty {
            type Row = Unknown;

            fn into_item(self) -> Selection<DB> {
                self.into_selection()
            }
        }
    )*};
}

untyped_items!(Selection<DB>, Expr<DB>, &str);

/// The rows of a tuple of typed selections, so far. Not public API.
#[doc(hidden)]
pub struct TypedRows<R>(PhantomData<fn() -> R>);

/// The rows of a tuple with an untyped selection. Not public API.
#[doc(hidden)]
pub struct UntypedRows;

/// Puts a selection in front of the rows of the selections after it. Not public API.
#[doc(hidden)]
pub trait Prepend<R> {
    type Out;
}

impl<R> Prepend<R> for Unknown {
    type Out = UntypedRows;
}

impl<T> Prepend<UntypedRows> for Known<T> {
    type Out = UntypedRows;
}

macro_rules! prepend {
    ($($a:ident),*) => {
        impl<T, $($a),*> Prepend<TypedRows<($($a,)*)>> for Known<T> {
            type Out = TypedRows<(T, $($a,)*)>;
        }
    };
}

prepend!();
prepend!(A);
prepend!(A, B);
prepend!(A, B, C);
prepend!(A, B, C, D);
prepend!(A, B, C, D, E);
prepend!(A, B, C, D, E, F);
prepend!(A, B, C, D, E, F, G);

/// The rows of a tuple of selections' [`SelectionItem::Row`]s. Not public API.
#[doc(hidden)]
pub trait Fold {
    type Out;
}

impl Fold for () {
    type Out = TypedRows<()>;
}

macro_rules! fold {
    ($h:ident $(, $r:ident)*) => {
        impl<$h, $($r),*> Fold for ($h, $($r,)*)
        where
            ($($r,)*): Fold,
            $h: Prepend<<($($r,)*) as Fold>::Out>,
        {
            type Out = <$h as Prepend<<($($r,)*) as Fold>::Out>>::Out;
        }
    };
}

fold!(A);
fold!(A, B);
fold!(A, B, C);
fold!(A, B, C, D);
fold!(A, B, C, D, E);
fold!(A, B, C, D, E, F);
fold!(A, B, C, D, E, F, G);
fold!(A, B, C, D, E, F, G, H);

/// The row type a query of folded selections returns. Not public API.
#[doc(hidden)]
pub trait FoldedRows {
    type Rows;
}

impl<R> FoldedRows for TypedRows<R> {
    type Rows = R;
}

impl FoldedRows for UntypedRows {
    type Rows = ();
}

macro_rules! tuple_selections {
    ($($s:ident),+) => {
        impl<DB: Backend, $($s: SelectionItem<DB>),+> IntoSelections<DB> for ($($s,)+)
        where
            ($(<$s as SelectionItem<DB>>::Row,)+): Fold,
            <($(<$s as SelectionItem<DB>>::Row,)+) as Fold>::Out: FoldedRows,
        {
            type Rows = <<($(<$s as SelectionItem<DB>>::Row,)+) as Fold>::Out as FoldedRows>::Rows;

            #[allow(non_snake_case, reason = "the bindings are named after their types")]
            fn into_selections(self) -> Vec<Selection<DB>> {
                let ($($s,)+) = self;
                vec![$($s.into_item()),+]
            }
        }
    };
}

tuple_selections!(A);
tuple_selections!(A, B);
tuple_selections!(A, B, C);
tuple_selections!(A, B, C, D);
tuple_selections!(A, B, C, D, E);
tuple_selections!(A, B, C, D, E, F);
tuple_selections!(A, B, C, D, E, F, G);
tuple_selections!(A, B, C, D, E, F, G, H);

/// The right-hand side of [`is_in`](Expr::is_in): values, or a single-column subquery.
pub trait IntoList<DB: Backend> {
    #[doc(hidden)]
    fn into_list(self) -> InList<Value<DB>>;
}

impl<DB: Backend, T: IntoExpr<DB>, const N: usize> IntoList<DB> for [T; N] {
    fn into_list(self) -> InList<Value<DB>> {
        InList::Values(self.into_iter().map(|v| v.into_expr().0).collect())
    }
}

impl<DB: Backend, T: IntoExpr<DB>> IntoList<DB> for Vec<T> {
    fn into_list(self) -> InList<Value<DB>> {
        InList::Values(self.into_iter().map(|v| v.into_expr().0).collect())
    }
}

impl<DB: Backend, T: IntoExpr<DB> + Clone> IntoList<DB> for &[T] {
    fn into_list(self) -> InList<Value<DB>> {
        InList::Values(self.iter().map(|v| v.clone().into_expr().0).collect())
    }
}

impl<DB: Backend, T: IntoExpr<DB> + Clone> IntoList<DB> for &Vec<T> {
    fn into_list(self) -> InList<Value<DB>> {
        self.as_slice().into_list()
    }
}

impl<M, DB: Backend> IntoList<DB> for Builder<M, DB> {
    fn into_list(self) -> InList<Value<DB>> {
        InList::Query(Box::new(self.into_query()))
    }
}

/// A table or subquery to read from or join: a table name (`"users"`, `"users as u"`,
/// `"schema.users"`) or a [`Source`].
pub trait IntoSource<DB: Backend> {
    /// Converts `self` into a source.
    fn into_source(self) -> Source<DB>;
}

impl<DB: Backend> IntoSource<DB> for Source<DB> {
    fn into_source(self) -> Source<DB> {
        self
    }
}

impl<DB: Backend> IntoSource<DB> for &str {
    fn into_source(self) -> Source<DB> {
        Source(ast::Source::Table(parse_table(self)))
    }
}

impl<DB: Backend> IntoSource<DB> for String {
    fn into_source(self) -> Source<DB> {
        self.as_str().into_source()
    }
}

// Expressions.

impl<DB: Backend> Expr<DB> {
    fn compare(self, op: Compare, other: impl IntoExpr<DB>) -> Condition<DB> {
        Condition(ast::Condition::Compare(self.0, op, other.into_expr().0))
    }

    /// `self = other`.
    pub fn eq(self, other: impl IntoExpr<DB>) -> Condition<DB> {
        self.compare(Compare::Eq, other)
    }

    /// `self <> other`.
    pub fn ne(self, other: impl IntoExpr<DB>) -> Condition<DB> {
        self.compare(Compare::Ne, other)
    }

    /// `self < other`.
    pub fn lt(self, other: impl IntoExpr<DB>) -> Condition<DB> {
        self.compare(Compare::Lt, other)
    }

    /// `self <= other`.
    pub fn le(self, other: impl IntoExpr<DB>) -> Condition<DB> {
        self.compare(Compare::Le, other)
    }

    /// `self > other`.
    pub fn gt(self, other: impl IntoExpr<DB>) -> Condition<DB> {
        self.compare(Compare::Gt, other)
    }

    /// `self >= other`.
    pub fn ge(self, other: impl IntoExpr<DB>) -> Condition<DB> {
        self.compare(Compare::Ge, other)
    }

    /// `self IN (..)`: one of the values, or of the rows of a single-column subquery. An empty
    /// list matches nothing.
    pub fn is_in(self, list: impl IntoList<DB>) -> Condition<DB> {
        Condition(ast::Condition::In {
            expr: self.0,
            list: list.into_list(),
            negated: false,
        })
    }

    /// `self NOT IN (..)`. An empty list matches everything.
    pub fn is_not_in(self, list: impl IntoList<DB>) -> Condition<DB> {
        Condition(ast::Condition::In {
            expr: self.0,
            list: list.into_list(),
            negated: true,
        })
    }

    /// `self IS NULL`.
    pub fn is_null(self) -> Condition<DB> {
        Condition(ast::Condition::Null {
            expr: self.0,
            negated: false,
        })
    }

    /// `self IS NOT NULL`.
    pub fn is_not_null(self) -> Condition<DB> {
        Condition(ast::Condition::Null {
            expr: self.0,
            negated: true,
        })
    }

    /// `self BETWEEN low AND high`, inclusive.
    pub fn between(self, low: impl IntoExpr<DB>, high: impl IntoExpr<DB>) -> Condition<DB> {
        Condition(ast::Condition::Between {
            expr: self.0,
            low: low.into_expr().0,
            high: high.into_expr().0,
            negated: false,
        })
    }

    /// `self NOT BETWEEN low AND high`.
    pub fn not_between(self, low: impl IntoExpr<DB>, high: impl IntoExpr<DB>) -> Condition<DB> {
        Condition(ast::Condition::Between {
            expr: self.0,
            low: low.into_expr().0,
            high: high.into_expr().0,
            negated: true,
        })
    }

    fn like_with(self, text: &str, kind: LikeKind, case_sensitive: bool, negated: bool) -> Condition<DB> {
        Condition(ast::Condition::Like {
            expr: self.0,
            pattern: LikePattern {
                text: text.to_owned(),
                kind,
            },
            case_sensitive,
            negated,
        })
    }

    /// Matches a `LIKE` pattern, where `%` matches any text, `_` one character, and `\` escapes.
    /// Case-insensitive on every backend; see [`like_case_sensitive`](Self::like_case_sensitive).
    pub fn like(self, pattern: &str) -> Condition<DB> {
        self.like_with(pattern, LikeKind::Pattern, false, false)
    }

    /// Doesn't match a `LIKE` pattern, case-insensitively.
    pub fn not_like(self, pattern: &str) -> Condition<DB> {
        self.like_with(pattern, LikeKind::Pattern, false, true)
    }

    /// Matches a `LIKE` pattern, case-sensitively.
    pub fn like_case_sensitive(self, pattern: &str) -> Condition<DB> {
        self.like_with(pattern, LikeKind::Pattern, true, false)
    }

    /// Starts with `text`, taken literally, case-insensitively.
    pub fn starts_with(self, text: &str) -> Condition<DB> {
        self.like_with(text, LikeKind::Prefix, false, false)
    }

    /// Ends with `text`, taken literally, case-insensitively.
    pub fn ends_with(self, text: &str) -> Condition<DB> {
        self.like_with(text, LikeKind::Suffix, false, false)
    }

    /// Contains `text`, taken literally, case-insensitively.
    pub fn contains(self, text: &str) -> Condition<DB> {
        self.like_with(text, LikeKind::Contains, false, false)
    }

    /// `self = value` when `value` is `Some`; `None` is no condition, so `filter` adds nothing:
    /// `filter(col("status").eq_if_some(status))`.
    pub fn eq_if_some(self, value: Option<impl IntoExpr<DB>>) -> Option<Condition<DB>> {
        value.map(|value| self.eq(value))
    }

    /// [`contains`](Self::contains) when `text` is `Some`; `None` is no condition:
    /// `filter(col("title").contains_if_some(&search))`.
    pub fn contains_if_some<S: AsRef<str>>(self, text: impl Borrow<Option<S>>) -> Option<Condition<DB>> {
        text.borrow().as_ref().map(|text| self.contains(text.as_ref()))
    }

    /// `self IS DISTINCT FROM other`: unequal, treating two `NULL`s as equal.
    pub fn is_distinct_from(self, other: impl IntoExpr<DB>) -> Condition<DB> {
        Condition(ast::Condition::DistinctFrom {
            left: self.0,
            right: other.into_expr().0,
            negated: false,
        })
    }

    /// `self IS NOT DISTINCT FROM other`: equal, treating two `NULL`s as equal.
    pub fn is_not_distinct_from(self, other: impl IntoExpr<DB>) -> Condition<DB> {
        Condition(ast::Condition::DistinctFrom {
            left: self.0,
            right: other.into_expr().0,
            negated: true,
        })
    }

    /// The JSON value `self` contains `value`, given as JSON: `col("tags").json_contains(json!(["rust"]))`.
    pub fn json_contains(self, value: impl IntoExpr<DB>) -> Condition<DB> {
        Condition(ast::Condition::JsonContains {
            target: self.0,
            value: value.into_expr().0,
        })
    }

    /// The JSON path of `self` exists: `col("options->theme").json_has_key()`.
    pub fn json_has_key(self) -> Condition<DB> {
        let (target, path) = match self.0 {
            ast::Expr::Json { target, path, .. } => (*target, path),
            expr => (expr, Vec::new()),
        };
        Condition(ast::Condition::JsonHasKey { target, path })
    }

    /// The JSON value `self` as JSON rather than text, for comparing with JSON values and for
    /// [`json_contains`](Self::json_contains).
    pub fn as_json(self) -> Self {
        match self.0 {
            ast::Expr::Json { target, path, .. } => Self(ast::Expr::Json {
                target,
                path,
                as_text: false,
            }),
            expr => Self(expr),
        }
    }

    fn function(self, function: Function) -> Self {
        Self(ast::Expr::Function(function, vec![self.0]))
    }

    /// The number of elements of the JSON array `self`.
    pub fn json_length(self) -> Self {
        self.as_json().function(Function::JsonLength)
    }

    /// `LOWER(self)`.
    pub fn lower(self) -> Self {
        self.function(Function::Lower)
    }

    /// `UPPER(self)`.
    pub fn upper(self) -> Self {
        self.function(Function::Upper)
    }

    /// The length of the text `self` in characters.
    pub fn length(self) -> Self {
        self.function(Function::Length)
    }

    /// `ABS(self)`.
    pub fn abs(self) -> Self {
        self.function(Function::Abs)
    }

    /// The date part of the timestamp `self`.
    pub fn date(self) -> Self {
        self.function(Function::Date)
    }

    /// The time part of the timestamp `self`.
    pub fn time(self) -> Self {
        self.function(Function::Time)
    }

    /// Earlier than now, by the application's clock, bound as a `Timestamp`. A `NULL` matches
    /// neither this nor its negation (`!`). Typed columns compare a `civil::DateTime` column with
    /// the current time in UTC instead: [`Column::is_past`](super::Column::is_past).
    #[cfg(feature = "jiff")]
    pub fn is_past(self) -> Condition<DB>
    where
        samavaya_db::types::jiff::Timestamp: IntoExpr<DB>,
    {
        self.lt(samavaya_db::types::jiff::Timestamp::now())
    }

    /// Later than now, by the application's clock.
    #[cfg(feature = "jiff")]
    pub fn is_future(self) -> Condition<DB>
    where
        samavaya_db::types::jiff::Timestamp: IntoExpr<DB>,
    {
        self.gt(samavaya_db::types::jiff::Timestamp::now())
    }

    /// On today's date in UTC, by the application's clock.
    #[cfg(feature = "jiff")]
    pub fn is_today(self) -> Condition<DB>
    where
        samavaya_db::types::jiff::civil::Date: IntoExpr<DB>,
    {
        self.date().eq(super::computed::today())
    }

    /// On a date before today in UTC.
    #[cfg(feature = "jiff")]
    pub fn is_before_today(self) -> Condition<DB>
    where
        samavaya_db::types::jiff::civil::Date: IntoExpr<DB>,
    {
        self.date().lt(super::computed::today())
    }

    /// On a date after today in UTC.
    #[cfg(feature = "jiff")]
    pub fn is_after_today(self) -> Condition<DB>
    where
        samavaya_db::types::jiff::civil::Date: IntoExpr<DB>,
    {
        self.date().gt(super::computed::today())
    }

    /// The year of the date or timestamp `self`, as an integer.
    pub fn year(self) -> Self {
        self.function(Function::Year)
    }

    /// The month of the date or timestamp `self`, from 1, as an integer.
    pub fn month(self) -> Self {
        self.function(Function::Month)
    }

    /// The day of the month of the date or timestamp `self`, as an integer.
    pub fn day(self) -> Self {
        self.function(Function::Day)
    }

    fn aggregate(self, aggregate: Aggregate) -> Self {
        Self(ast::Expr::Aggregate(aggregate, Box::new(self.0)))
    }

    /// `COUNT(self)`; `col("*").count()` counts rows.
    pub fn count(self) -> Self {
        self.aggregate(Aggregate::Count)
    }

    /// `COUNT(DISTINCT self)`.
    pub fn count_distinct(self) -> Self {
        self.aggregate(Aggregate::CountDistinct)
    }

    /// `SUM(self)`.
    pub fn sum(self) -> Self {
        self.aggregate(Aggregate::Sum)
    }

    /// `AVG(self)`.
    pub fn avg(self) -> Self {
        self.aggregate(Aggregate::Avg)
    }

    /// `MIN(self)`.
    pub fn min(self) -> Self {
        self.aggregate(Aggregate::Min)
    }

    /// `MAX(self)`.
    pub fn max(self) -> Self {
        self.aggregate(Aggregate::Max)
    }

    /// Selects `self` as `alias`.
    pub fn alias(self, alias: &str) -> Selection<DB> {
        Selection(ast::Selection {
            expr: self.0,
            alias: Some(alias.to_owned().into()),
        })
    }

    /// Sorts by `self`, ascending.
    pub fn asc(self) -> Order<DB> {
        Order(ast::Order {
            expr: self.0,
            descending: false,
        })
    }

    /// Sorts by `self`, descending.
    pub fn desc(self) -> Order<DB> {
        Order(ast::Order {
            expr: self.0,
            descending: true,
        })
    }
}

impl Expr<Any> {
    /// Converts the expression for a query narrowed to `DB`.
    pub fn narrow<DB: Backend>(self) -> Expr<DB> {
        Expr(self.0.map(&mut DB::narrow))
    }
}

macro_rules! arithmetic {
    ($($trait:ident $method:ident $op:ident),*) => {$(
        impl<DB: Backend, R: IntoExpr<DB>> $trait<R> for Expr<DB> {
            type Output = Expr<DB>;

            fn $method(self, rhs: R) -> Expr<DB> {
                Expr(ast::Expr::Arithmetic(Box::new(self.0), Arithmetic::$op, Box::new(rhs.into_expr().0)))
            }
        }
    )*};
}

arithmetic!(Add add Add, Sub sub Subtract, Mul mul Multiply, Div div Divide, Rem rem Remainder);

// Conditions.

/// A condition: a [`Condition`], an [`Expr`] such as [`raw!`](crate::db::raw!) that
/// evaluates to a boolean, or an `Option<Condition>`, from [`eq_if_some`](Expr::eq_if_some) and
/// the like, where `None` is no condition: `filter` and `having` add nothing for it, and
/// elsewhere it is always true.
pub trait IntoCondition<DB: Backend> {
    /// Converts `self` into a condition.
    fn into_condition(self) -> Condition<DB>;
}

impl<DB: Backend> IntoCondition<DB> for Condition<DB> {
    fn into_condition(self) -> Condition<DB> {
        self
    }
}

impl<DB: Backend> IntoCondition<DB> for Expr<DB> {
    fn into_condition(self) -> Condition<DB> {
        Condition(ast::Condition::Expr(self.0))
    }
}

impl<DB: Backend> IntoCondition<DB> for Option<Condition<DB>> {
    fn into_condition(self) -> Condition<DB> {
        self.unwrap_or_else(|| Condition(ast::Condition::All(Vec::new())))
    }
}

impl<DB: Backend> Condition<DB> {
    /// Uses the condition as a boolean value, for example to select it.
    pub fn into_expr(self) -> Expr<DB> {
        Expr(ast::Expr::Condition(Box::new(self.0)))
    }
}

impl Condition<Any> {
    /// Converts the condition for a query narrowed to `DB`.
    pub fn narrow<DB: Backend>(self) -> Condition<DB> {
        Condition(self.0.map(&mut DB::narrow))
    }
}

impl<DB: Backend> IntoExpr<DB> for Condition<DB> {
    fn into_expr(self) -> Expr<DB> {
        Condition::into_expr(self)
    }
}

impl<DB: Backend> BitAnd for Condition<DB> {
    type Output = Condition<DB>;

    fn bitand(self, rhs: Self) -> Self {
        match self.0 {
            ast::Condition::All(mut all) => {
                all.push(rhs.0);
                Self(ast::Condition::All(all))
            }
            left => Self(ast::Condition::All(vec![left, rhs.0])),
        }
    }
}

impl<DB: Backend> BitOr for Condition<DB> {
    type Output = Condition<DB>;

    fn bitor(self, rhs: Self) -> Self {
        match self.0 {
            ast::Condition::Any(mut any) => {
                any.push(rhs.0);
                Self(ast::Condition::Any(any))
            }
            left => Self(ast::Condition::Any(vec![left, rhs.0])),
        }
    }
}

impl<DB: Backend> Not for Condition<DB> {
    type Output = Condition<DB>;

    fn not(self) -> Self {
        Self(ast::Condition::Not(Box::new(self.0)))
    }
}

// Free functions, exported from `samavaya::db`.

/// A column: `"votes"`, `"users.votes"`, `"*"`, `"users.*"`, or a value inside a JSON column as
/// text: `"options->theme"`, `"options->languages[0]"`.
pub fn col<DB: Backend>(name: &str) -> Expr<DB> {
    Expr(parse_column(name))
}

/// A bound value of any type the backend encodes, for types [`IntoExpr`] doesn't cover.
pub fn val<DB: Backend, T: Encode<DB> + Type<DB> + 'static>(value: T) -> Expr<DB> {
    Expr(ast::Expr::Value(Value::new(value)))
}

/// Raw SQL, inserted as written. Never build it from untrusted input: use bound values instead.
pub fn raw<DB: Backend>(sql: &str) -> Expr<DB> {
    Expr(ast::Expr::Raw(ast::Raw {
        parts: vec![RawPart::Sql(sql.to_owned().into())],
    }))
}

/// A subquery to read from or join, with an alias: `db::sub(db::table("posts"), "p")`.
pub fn sub<M, DB: Backend>(query: Builder<M, DB>, alias: &str) -> Source<DB> {
    Source(ast::Source::Subquery(
        Box::new(query.into_query()),
        alias.to_owned().into(),
    ))
}

/// `EXISTS (query)`.
pub fn exists<M, DB: Backend>(query: Builder<M, DB>) -> Condition<DB> {
    Condition(ast::Condition::Exists {
        query: Box::new(query.into_query()),
        negated: false,
    })
}

/// `NOT EXISTS (query)`.
pub fn not_exists<M, DB: Backend>(query: Builder<M, DB>) -> Condition<DB> {
    Condition(ast::Condition::Exists {
        query: Box::new(query.into_query()),
        negated: true,
    })
}

/// Every condition holds; true when there are none.
pub fn all<DB: Backend>(conditions: impl IntoIterator<Item = Condition<DB>>) -> Condition<DB> {
    Condition(ast::Condition::All(conditions.into_iter().map(|c| c.0).collect()))
}

/// At least one condition holds; false when there are none.
pub fn any<DB: Backend>(conditions: impl IntoIterator<Item = Condition<DB>>) -> Condition<DB> {
    Condition(ast::Condition::Any(conditions.into_iter().map(|c| c.0).collect()))
}

/// The first expression that isn't `NULL`.
pub fn coalesce<DB: Backend>(exprs: impl IntoIterator<Item = Expr<DB>>) -> Expr<DB> {
    Expr(ast::Expr::Function(
        Function::Coalesce,
        exprs.into_iter().map(|e| e.0).collect(),
    ))
}

/// The current timestamp.
pub fn now<DB: Backend>() -> Expr<DB> {
    Expr(ast::Expr::Function(Function::Now, Vec::new()))
}
