//! Typed expressions (decision 0017): date parts, arithmetic, aggregates and text functions of
//! typed columns, which know the Rust type they read as.

use std::fmt;
use std::marker::PhantomData;
use std::ops::{Add, Div, Mul, Rem, Sub};

use samavaya_db::any::Any;

use super::expr::{
    Condition, Expr, IntoColumn, IntoExpr, IntoOrder, IntoSelections, Known, Order, Selection, SelectionItem,
};
use super::newtype::Newtype;
use super::typed::{Column, ColumnOf, Operand, OperandList, TextColumn};
use crate::backend::Backend;
use crate::model::{Extreme, Scalar};
use crate::sql::ast::{self, Aggregate, Arithmetic, Cast, Function};

/// An expression whose values are `T`: a date part, calculation, aggregate or function of typed
/// columns, such as `Post::votes.sum()` or `Post::created_at.year()`.
///
/// It is built from a [`Column`]'s methods, and works where the column does: in typed
/// selections, which then return rows of `T`, in conditions through the same comparisons, in
/// ordering and grouping, in [`pluck`](super::Builder::pluck) and
/// [`value`](super::Builder::value), and as the value of a query update
/// ([`set`](super::Builder::set)).
///
/// ```
/// # use samavaya::db::Typed;
/// # #[derive(samavaya::Table)] #[cfg_attr(feature = "serde", derive(serde::Serialize))] struct Post { id: i64, user_id: i64, votes: i32 }
/// let query = Post::query()
///     .select((Post::user_id, Post::id.count(), Post::votes.sum()))
///     .group_by([Post::user_id])
///     .having(Post::id.count().gt(5));
/// let _: &samavaya::db::Builder<(i64, i64, Option<i64>)> = &query;
/// ```
///
/// The methods exist only for the column types they apply to:
///
/// ```compile_fail
/// # #[derive(samavaya::Table)] #[cfg_attr(feature = "serde", derive(serde::Serialize))] struct Post { id: i64, title: String }
/// let query = Post::query().filter(Post::title.year().eq(2026));
/// ```
///
/// ```compile_fail
/// # #[derive(samavaya::Table)] #[cfg_attr(feature = "serde", derive(serde::Serialize))] struct Post { id: i64, title: String }
/// let query = Post::query().select(Post::title.sum());
/// ```
///
/// ```compile_fail
/// # #[derive(samavaya::Table)] #[cfg_attr(feature = "serde", derive(serde::Serialize))] struct Post { id: i64, votes: i32 }
/// let query = Post::query().filter(Post::votes.add(1).eq("two"));
/// ```
pub struct Typed<T, DB: Backend = Any> {
    expr: Expr<DB>,
    marker: PhantomData<fn() -> T>,
}

impl<T, DB: Backend> Clone for Typed<T, DB> {
    fn clone(&self) -> Self {
        Self::new(self.expr.0.clone())
    }
}

impl<T, DB: Backend> fmt::Debug for Typed<T, DB> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.expr.fmt(f)
    }
}

/// A column type that is a value of its own or an `Option` of one, for the types typed
/// expressions read: `year()` of an `Option` column is an `Option<i32>`. Not public API.
#[doc(hidden)]
pub trait Nullable {
    /// The value type, without its `Option`.
    type Inner;
    /// `U`, as an `Option` when the column is one.
    type Or<U>;
}

impl<T: Scalar> Nullable for T {
    type Inner = T;
    type Or<U> = U;
}

impl<T: Scalar> Nullable for Option<T> {
    type Inner = T;
    type Or<U> = Option<U>;
}

mod sealed {
    use crate::sql::ast::Cast;

    pub trait Numeric {
        /// What a sum is converted to, so it decodes the same way on every backend.
        const SUM: Option<Cast>;
        /// Integers divide with MySQL's `DIV`, since its `/` returns a decimal.
        const INTEGER: bool;
    }

    pub trait Temporal {}
}

/// A number column type, for arithmetic and sums: the integers, the floats, and the decimal types
/// of the `rust_decimal` and `bigdecimal` features.
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a number column type",
    label = "arithmetic, `sum` and `avg` need a column of numbers"
)]
pub trait Numeric: Scalar + sealed::Numeric {
    /// The type of a sum, which can't overflow the column's type: `i64` for integers, `f64` for
    /// floats, and the decimal type itself.
    type Sum: Clone + 'static;
}

// A newtype over a number is a number, and over a date or time is one too (decision 0018).

#[diagnostic::do_not_recommend]
impl<T> sealed::Numeric for T
where
    T: Newtype,
    T::Inner: Numeric,
{
    const SUM: Option<Cast> = <T::Inner as sealed::Numeric>::SUM;
    const INTEGER: bool = <T::Inner as sealed::Numeric>::INTEGER;
}

#[diagnostic::do_not_recommend]
impl<T> Numeric for T
where
    T: Newtype + Clone + 'static,
    T::Inner: Numeric,
{
    type Sum = <T::Inner as Numeric>::Sum;
}

#[diagnostic::do_not_recommend]
impl<T> sealed::Temporal for T
where
    T: Newtype,
    T::Inner: sealed::Temporal,
{
}

#[diagnostic::do_not_recommend]
impl<T> DateLike for T
where
    T: Newtype + Clone + 'static,
    T::Inner: DateLike,
{
    type Date = <T::Inner as DateLike>::Date;
}

#[diagnostic::do_not_recommend]
impl<T> TimeLike for T
where
    T: Newtype + Clone + 'static,
    T::Inner: TimeLike,
{
    type Time = <T::Inner as TimeLike>::Time;
}

/// The SQL type a widened sum of `T`s is converted to, if any.
pub(crate) fn sum_cast<T: Numeric>() -> Option<Cast> {
    <T as sealed::Numeric>::SUM
}

macro_rules! numerics {
    ($($(#[$cfg:meta])* $ty:ty => $sum:ty, $cast:expr, $integer:expr;)*) => {$(
        $(#[$cfg])*
        impl Numeric for $ty {
            type Sum = $sum;
        }

        $(#[$cfg])*
        impl sealed::Numeric for $ty {
            const SUM: Option<Cast> = $cast;
            const INTEGER: bool = $integer;
        }
    )*};
}

numerics! {
    i8 => i64, Some(Cast::BigInt), true;
    i16 => i64, Some(Cast::BigInt), true;
    i32 => i64, Some(Cast::BigInt), true;
    i64 => i64, Some(Cast::BigInt), true;
    u8 => i64, Some(Cast::BigInt), true;
    u16 => i64, Some(Cast::BigInt), true;
    u32 => i64, Some(Cast::BigInt), true;
    u64 => i64, Some(Cast::BigInt), true;
    f32 => f64, Some(Cast::Double), false;
    f64 => f64, Some(Cast::Double), false;
    #[cfg(feature = "rust_decimal")]
    samavaya_db::types::Decimal => samavaya_db::types::Decimal, None, false;
    #[cfg(feature = "bigdecimal")]
    samavaya_db::types::BigDecimal => samavaya_db::types::BigDecimal, None, false;
}

/// A date or timestamp column type, for [`year`](Typed::year), [`month`](Typed::month),
/// [`day`](Typed::day) and [`date`](Typed::date): jiff's `civil::Date`,
/// `civil::DateTime` and `Timestamp`, with the `jiff` feature.
#[diagnostic::on_unimplemented(message = "`{Self}` isn't a date or timestamp column type")]
pub trait DateLike: Scalar + sealed::Temporal {
    /// The type of the date part.
    type Date;
}

/// A time or timestamp column type, for [`time`](Typed::time): jiff's `civil::Time`,
/// `civil::DateTime` and `Timestamp`, with the `jiff` feature.
#[diagnostic::on_unimplemented(message = "`{Self}` isn't a time or timestamp column type")]
pub trait TimeLike: Scalar + sealed::Temporal {
    /// The type of the time part.
    type Time;
}

/// A date and time column type, for [`is_past`](Column::is_past),
/// [`is_future`](Column::is_future), [`is_today`](Column::is_today),
/// [`is_before_today`](Column::is_before_today) and [`is_after_today`](Column::is_after_today):
/// jiff's `civil::DateTime` and `Timestamp`, with the `jiff` feature. A `civil::DateTime` is
/// compared with the current time in UTC.
#[diagnostic::on_unimplemented(message = "`{Self}` isn't a date and time column type")]
pub trait DateTimeLike: DateLike + TimeLike {
    /// The current time, as the type the column compares with.
    #[doc(hidden)]
    type Now: 'static;

    /// The current time, by the application's clock.
    #[doc(hidden)]
    fn __now() -> Self::Now;
}

#[diagnostic::do_not_recommend]
impl<T> DateTimeLike for T
where
    T: Newtype + Clone + 'static,
    T::Inner: DateTimeLike,
{
    type Now = <T::Inner as DateTimeLike>::Now;

    fn __now() -> Self::Now {
        <T::Inner as DateTimeLike>::__now()
    }
}

#[cfg(feature = "jiff")]
impl DateTimeLike for Timestamp {
    type Now = Timestamp;

    fn __now() -> Timestamp {
        Timestamp::now()
    }
}

#[cfg(feature = "jiff")]
impl DateTimeLike for civil::DateTime {
    type Now = civil::DateTime;

    fn __now() -> civil::DateTime {
        Offset::UTC.to_datetime(Timestamp::now())
    }
}

/// Today's date in UTC, by the application's clock.
#[cfg(feature = "jiff")]
pub(crate) fn today() -> civil::Date {
    Offset::UTC.to_datetime(Timestamp::now()).date()
}

macro_rules! temporals {
    ($feature:literal: $($ty:ty => $(date $date:ty)? $(, time $time:ty)?;)*) => {$(
        #[cfg(feature = $feature)]
        impl sealed::Temporal for $ty {}

        $(
            #[cfg(feature = $feature)]
            impl DateLike for $ty {
                type Date = $date;
            }
        )?

        $(
            #[cfg(feature = $feature)]
            impl TimeLike for $ty {
                type Time = $time;
            }
        )?
    )*};
}

#[cfg(feature = "jiff")]
use samavaya_db::types::jiff::{Timestamp, civil, tz::Offset};

temporals! { "jiff":
    civil::Date => date civil::Date;
    civil::Time => , time civil::Time;
    civil::DateTime => date civil::Date, time civil::Time;
    Timestamp => date civil::Date, time civil::Time;
}

impl<T, DB: Backend> Typed<T, DB> {
    fn new(expr: ast::Expr<crate::sql::Value<DB>>) -> Self {
        Self {
            expr: Expr(expr),
            marker: PhantomData,
        }
    }

    pub(crate) fn column<M>(column: Column<M, T>) -> Self {
        Self {
            expr: column.expr(),
            marker: PhantomData,
        }
    }

    fn map<U>(
        self,
        f: impl FnOnce(ast::Expr<crate::sql::Value<DB>>) -> ast::Expr<crate::sql::Value<DB>>,
    ) -> Typed<U, DB> {
        Typed::new(f(self.expr.0))
    }

    fn function<U>(self, function: Function) -> Typed<U, DB> {
        self.map(|expr| ast::Expr::Function(function, vec![expr]))
    }

    fn aggregate<U>(self, aggregate: Aggregate, cast: Option<Cast>) -> Typed<U, DB> {
        self.map(|expr| {
            let expr = ast::Expr::Aggregate(aggregate, Box::new(expr));
            match cast {
                Some(cast) => ast::Expr::Cast(Box::new(expr), cast),
                None => expr,
            }
        })
    }

    fn arithmetic(self, op: Arithmetic, other: Expr<DB>) -> Self {
        self.map(|expr| ast::Expr::Arithmetic(Box::new(expr), op, Box::new(other.0)))
    }

    /// The expression as an untyped one, for untyped selections and functions.
    pub fn expr(self) -> Expr<DB> {
        self.expr
    }

    // Comparisons, as on `Column`.

    fn compare(self, other: impl Operand<T, DB>, f: fn(Expr<DB>, Expr<DB>) -> Condition<DB>) -> Condition<DB> {
        f(self.expr, other.into_operand())
    }

    /// `self = other`.
    pub fn eq(self, other: impl Operand<T, DB>) -> Condition<DB> {
        self.compare(other, Expr::eq)
    }

    /// `self <> other`.
    pub fn ne(self, other: impl Operand<T, DB>) -> Condition<DB> {
        self.compare(other, Expr::ne)
    }

    /// `self < other`.
    pub fn lt(self, other: impl Operand<T, DB>) -> Condition<DB> {
        self.compare(other, Expr::lt)
    }

    /// `self <= other`.
    pub fn le(self, other: impl Operand<T, DB>) -> Condition<DB> {
        self.compare(other, Expr::le)
    }

    /// `self > other`.
    pub fn gt(self, other: impl Operand<T, DB>) -> Condition<DB> {
        self.compare(other, Expr::gt)
    }

    /// `self >= other`.
    pub fn ge(self, other: impl Operand<T, DB>) -> Condition<DB> {
        self.compare(other, Expr::ge)
    }

    /// `self BETWEEN low AND high`, inclusive.
    pub fn between(self, low: impl Operand<T, DB>, high: impl Operand<T, DB>) -> Condition<DB> {
        self.expr.between(low.into_operand(), high.into_operand())
    }

    /// `self NOT BETWEEN low AND high`.
    pub fn not_between(self, low: impl Operand<T, DB>, high: impl Operand<T, DB>) -> Condition<DB> {
        self.expr.not_between(low.into_operand(), high.into_operand())
    }

    /// `self IN (..)`: one of the values, or of the rows of a single-column subquery. An empty
    /// list matches nothing.
    pub fn is_in(self, list: impl OperandList<T, DB>) -> Condition<DB> {
        Condition(ast::Condition::In {
            expr: self.expr.0,
            list: list.into_operand_list(),
            negated: false,
        })
    }

    /// `self NOT IN (..)`. An empty list matches everything.
    pub fn is_not_in(self, list: impl OperandList<T, DB>) -> Condition<DB> {
        Condition(ast::Condition::In {
            expr: self.expr.0,
            list: list.into_operand_list(),
            negated: true,
        })
    }

    /// `self IS DISTINCT FROM other`: unequal, treating two `NULL`s as equal.
    pub fn is_distinct_from(self, other: impl Operand<T, DB>) -> Condition<DB> {
        self.compare(other, Expr::is_distinct_from)
    }

    /// `self IS NOT DISTINCT FROM other`: equal, treating two `NULL`s as equal.
    pub fn is_not_distinct_from(self, other: impl Operand<T, DB>) -> Condition<DB> {
        self.compare(other, Expr::is_not_distinct_from)
    }

    /// Selects the expression as `alias`, in an untyped selection.
    pub fn alias(self, alias: &str) -> Selection<DB> {
        self.expr.alias(alias)
    }

    /// Sorts by the expression, ascending.
    pub fn asc(self) -> Order<DB> {
        self.expr.asc()
    }

    /// Sorts by the expression, descending.
    pub fn desc(self) -> Order<DB> {
        self.expr.desc()
    }

    // Aggregates of any column.

    /// `COUNT(self)`: the number of rows where the expression isn't `NULL`.
    pub fn count(self) -> Typed<i64, DB> {
        self.aggregate(Aggregate::Count, None)
    }

    /// `COUNT(DISTINCT self)`: the number of distinct values that aren't `NULL`.
    pub fn count_distinct(self) -> Typed<i64, DB> {
        self.aggregate(Aggregate::CountDistinct, None)
    }

    /// `MIN(self)`, `None` when no row has a value.
    pub fn min(self) -> Typed<Option<T::Value>, DB>
    where
        T: Extreme,
    {
        self.aggregate(Aggregate::Min, None)
    }

    /// `MAX(self)`, `None` when no row has a value.
    pub fn max(self) -> Typed<Option<T::Value>, DB>
    where
        T: Extreme,
    {
        self.aggregate(Aggregate::Max, None)
    }
}

/// `Option` expressions.
impl<T, DB: Backend> Typed<Option<T>, DB> {
    /// `self IS NULL`.
    pub fn is_null(self) -> Condition<DB> {
        self.expr.is_null()
    }

    /// `self IS NOT NULL`.
    pub fn is_not_null(self) -> Condition<DB> {
        self.expr.is_not_null()
    }

    /// `COALESCE(self, other)`: `other` where the expression is `NULL`.
    pub fn or(self, other: impl Operand<T, DB>) -> Typed<T, DB> {
        let other = other.into_operand();
        self.map(|expr| ast::Expr::Function(Function::Coalesce, vec![expr, other.0]))
    }
}

/// Numbers.
#[allow(
    clippy::should_implement_trait,
    reason = "the methods are the operators' names; `Typed` also implements the operators"
)]
impl<T: Nullable, DB: Backend> Typed<T, DB>
where
    T::Inner: Numeric,
{
    /// `self + other`.
    pub fn add(self, other: impl Operand<T, DB>) -> Self {
        self.arithmetic(Arithmetic::Add, other.into_operand())
    }

    /// `self - other`.
    pub fn sub(self, other: impl Operand<T, DB>) -> Self {
        self.arithmetic(Arithmetic::Subtract, other.into_operand())
    }

    /// `self * other`.
    pub fn mul(self, other: impl Operand<T, DB>) -> Self {
        self.arithmetic(Arithmetic::Multiply, other.into_operand())
    }

    /// `self / other`. Integers divide to an integer, rounding toward zero, on every backend.
    /// Dividing by zero is an error on Postgres and `NULL` on the others, which doesn't decode
    /// into a type that isn't an `Option`.
    pub fn div(self, other: impl Operand<T, DB>) -> Self {
        let op = if <T::Inner as sealed::Numeric>::INTEGER {
            Arithmetic::IntegerDivide
        } else {
            Arithmetic::Divide
        };
        self.arithmetic(op, other.into_operand())
    }

    /// `self % other`, the remainder of an integer division.
    pub fn rem(self, other: impl Operand<T, DB>) -> Self {
        self.arithmetic(Arithmetic::Remainder, other.into_operand())
    }

    /// `ABS(self)`.
    pub fn abs(self) -> Self {
        self.function(Function::Abs)
    }

    /// `SUM(self)`, widened so it can't overflow: an `i64` for integers, an `f64` for floats,
    /// and the decimal type itself. `None` when no row has a value.
    pub fn sum(self) -> Typed<Option<<T::Inner as Numeric>::Sum>, DB> {
        self.aggregate(Aggregate::Sum, <T::Inner as sealed::Numeric>::SUM)
    }

    /// `AVG(self)`, as a float. `None` when no row has a value.
    pub fn avg(self) -> Typed<Option<f64>, DB> {
        self.aggregate(Aggregate::Avg, Some(Cast::Double))
    }
}

/// Dates and timestamps.
impl<T: Nullable, DB: Backend> Typed<T, DB>
where
    T::Inner: DateLike,
{
    /// The year.
    pub fn year(self) -> Typed<T::Or<i32>, DB> {
        self.function(Function::Year)
    }

    /// The month, from 1.
    pub fn month(self) -> Typed<T::Or<i32>, DB> {
        self.function(Function::Month)
    }

    /// The day of the month, from 1.
    pub fn day(self) -> Typed<T::Or<i32>, DB> {
        self.function(Function::Day)
    }

    /// The date, without the time of day.
    pub fn date(self) -> Typed<T::Or<<T::Inner as DateLike>::Date>, DB> {
        self.function(Function::Date)
    }
}

/// Times and timestamps.
impl<T: Nullable, DB: Backend> Typed<T, DB>
where
    T::Inner: TimeLike,
{
    /// The time of day.
    pub fn time(self) -> Typed<T::Or<<T::Inner as TimeLike>::Time>, DB> {
        self.function(Function::Time)
    }
}

/// Text.
impl<T: TextColumn + Nullable, DB: Backend> Typed<T, DB> {
    /// `LOWER(self)`.
    pub fn lower(self) -> Self {
        self.function(Function::Lower)
    }

    /// `UPPER(self)`.
    pub fn upper(self) -> Self {
        self.function(Function::Upper)
    }

    /// The length in characters.
    pub fn length(self) -> Typed<T::Or<i64>, DB> {
        self.function::<T::Or<i64>>(Function::Length)
            .map(|expr| ast::Expr::Cast(Box::new(expr), Cast::BigInt))
    }

    /// Matches a `LIKE` pattern, case-insensitively: `%` matches any text, `_` one character.
    pub fn like(self, pattern: &str) -> Condition<DB> {
        self.expr.like(pattern)
    }

    /// Doesn't match a `LIKE` pattern, case-insensitively.
    pub fn not_like(self, pattern: &str) -> Condition<DB> {
        self.expr.not_like(pattern)
    }

    /// Matches a `LIKE` pattern, case-sensitively.
    pub fn like_case_sensitive(self, pattern: &str) -> Condition<DB> {
        self.expr.like_case_sensitive(pattern)
    }

    /// Starts with `text`, taken literally, case-insensitively.
    pub fn starts_with(self, text: &str) -> Condition<DB> {
        self.expr.starts_with(text)
    }

    /// Ends with `text`, taken literally, case-insensitively.
    pub fn ends_with(self, text: &str) -> Condition<DB> {
        self.expr.ends_with(text)
    }

    /// Contains `text`, taken literally, case-insensitively.
    pub fn contains(self, text: &str) -> Condition<DB> {
        self.expr.contains(text)
    }
}

// Operators.

macro_rules! operators {
    ($($trait:ident $method:ident),*) => {$(
        impl<T: Nullable, DB: Backend, O: Operand<T, DB>> $trait<O> for Typed<T, DB>
        where
            T::Inner: Numeric,
        {
            type Output = Self;

            fn $method(self, other: O) -> Self {
                Typed::$method(self, other)
            }
        }
    )*};
}

operators!(Add add, Sub sub, Mul mul, Div div, Rem rem);

// The same methods on columns.

#[allow(
    clippy::should_implement_trait,
    reason = "a column can't implement the operators: its backend would be unconstrained"
)]
impl<M, T> Column<M, T> {
    /// The column as a typed expression.
    pub fn typed<DB: Backend>(self) -> Typed<T, DB> {
        Typed::column(self)
    }

    /// `COUNT(self)`: the number of rows where the column isn't `NULL`.
    pub fn count<DB: Backend>(self) -> Typed<i64, DB> {
        self.typed().count()
    }

    /// `COUNT(DISTINCT self)`: the number of distinct values that aren't `NULL`.
    pub fn count_distinct<DB: Backend>(self) -> Typed<i64, DB> {
        self.typed().count_distinct()
    }

    /// `MIN(self)`, `None` when no row has a value.
    pub fn min<DB: Backend>(self) -> Typed<Option<T::Value>, DB>
    where
        T: Extreme,
    {
        self.typed().min()
    }

    /// `MAX(self)`, `None` when no row has a value.
    pub fn max<DB: Backend>(self) -> Typed<Option<T::Value>, DB>
    where
        T: Extreme,
    {
        self.typed().max()
    }
}

impl<M, T> Column<M, Option<T>> {
    /// `COALESCE(self, other)`: `other` where the column is `NULL`.
    pub fn or<DB: Backend>(self, other: impl Operand<T, DB>) -> Typed<T, DB> {
        self.typed().or(other)
    }
}

#[allow(
    clippy::should_implement_trait,
    reason = "a column can't implement the operators: its backend would be unconstrained"
)]
impl<M, T: Nullable> Column<M, T>
where
    T::Inner: Numeric,
{
    /// `self + other`.
    pub fn add<DB: Backend>(self, other: impl Operand<T, DB>) -> Typed<T, DB> {
        self.typed().add(other)
    }

    /// `self - other`.
    pub fn sub<DB: Backend>(self, other: impl Operand<T, DB>) -> Typed<T, DB> {
        self.typed().sub(other)
    }

    /// `self * other`.
    pub fn mul<DB: Backend>(self, other: impl Operand<T, DB>) -> Typed<T, DB> {
        self.typed().mul(other)
    }

    /// `self / other`; see [`Typed::div`].
    pub fn div<DB: Backend>(self, other: impl Operand<T, DB>) -> Typed<T, DB> {
        self.typed().div(other)
    }

    /// `self % other`, the remainder of an integer division.
    pub fn rem<DB: Backend>(self, other: impl Operand<T, DB>) -> Typed<T, DB> {
        self.typed().rem(other)
    }

    /// `ABS(self)`.
    pub fn abs<DB: Backend>(self) -> Typed<T, DB> {
        self.typed().abs()
    }

    /// `SUM(self)`; see [`Typed::sum`].
    pub fn sum<DB: Backend>(self) -> Typed<Option<<T::Inner as Numeric>::Sum>, DB> {
        self.typed().sum()
    }

    /// `AVG(self)`, as a float. `None` when no row has a value.
    pub fn avg<DB: Backend>(self) -> Typed<Option<f64>, DB> {
        self.typed().avg()
    }
}

impl<M, T: Nullable> Column<M, T>
where
    T::Inner: DateLike,
{
    /// The year.
    pub fn year<DB: Backend>(self) -> Typed<T::Or<i32>, DB> {
        self.typed().year()
    }

    /// The month, from 1.
    pub fn month<DB: Backend>(self) -> Typed<T::Or<i32>, DB> {
        self.typed().month()
    }

    /// The day of the month, from 1.
    pub fn day<DB: Backend>(self) -> Typed<T::Or<i32>, DB> {
        self.typed().day()
    }

    /// The date, without the time of day.
    pub fn date<DB: Backend>(self) -> Typed<T::Or<<T::Inner as DateLike>::Date>, DB> {
        self.typed().date()
    }
}

/// Comparisons with the current time, which is read from the application's clock when the
/// condition is built and bound as a value. A `NULL` matches neither a condition nor its negation
/// (`!`).
#[cfg(feature = "jiff")]
impl<M, T: Nullable> Column<M, T>
where
    T::Inner: DateTimeLike,
{
    /// Earlier than now. `!Invoice::due_at.is_past()` matches now or later.
    pub fn is_past<DB: Backend>(self) -> Condition<DB>
    where
        <T::Inner as DateTimeLike>::Now: IntoExpr<DB>,
    {
        self.expr().lt(<T::Inner as DateTimeLike>::__now())
    }

    /// Later than now.
    pub fn is_future<DB: Backend>(self) -> Condition<DB>
    where
        <T::Inner as DateTimeLike>::Now: IntoExpr<DB>,
    {
        self.expr().gt(<T::Inner as DateTimeLike>::__now())
    }

    /// On today's date in UTC.
    pub fn is_today<DB: Backend>(self) -> Condition<DB>
    where
        civil::Date: IntoExpr<DB>,
    {
        self.expr::<DB>().date().eq(today())
    }

    /// On a date before today in UTC. `!Event::starts_at.is_before_today()` matches today or
    /// later.
    pub fn is_before_today<DB: Backend>(self) -> Condition<DB>
    where
        civil::Date: IntoExpr<DB>,
    {
        self.expr::<DB>().date().lt(today())
    }

    /// On a date after today in UTC.
    pub fn is_after_today<DB: Backend>(self) -> Condition<DB>
    where
        civil::Date: IntoExpr<DB>,
    {
        self.expr::<DB>().date().gt(today())
    }
}

impl<M, T: Nullable> Column<M, T>
where
    T::Inner: TimeLike,
{
    /// The time of day.
    pub fn time<DB: Backend>(self) -> Typed<T::Or<<T::Inner as TimeLike>::Time>, DB> {
        self.typed().time()
    }
}

impl<M, T: TextColumn + Nullable> Column<M, T> {
    /// `LOWER(self)`.
    pub fn lower<DB: Backend>(self) -> Typed<T, DB> {
        self.typed().lower()
    }

    /// `UPPER(self)`.
    pub fn upper<DB: Backend>(self) -> Typed<T, DB> {
        self.typed().upper()
    }

    /// The length in characters.
    pub fn length<DB: Backend>(self) -> Typed<T::Or<i64>, DB> {
        self.typed().length()
    }
}

// Typed expressions in other positions.

impl<T, DB: Backend> Operand<T, DB> for Typed<T, DB> {
    fn into_operand(self) -> Expr<DB> {
        self.expr
    }
}

impl<T, DB: Backend> Operand<Option<T>, DB> for Typed<T, DB> {
    fn into_operand(self) -> Expr<DB> {
        self.expr
    }
}

impl<T, DB: Backend> IntoExpr<DB> for Typed<T, DB> {
    fn into_expr(self) -> Expr<DB> {
        self.expr
    }
}

impl<T, DB: Backend> IntoColumn<DB> for Typed<T, DB> {
    fn into_column(self) -> Expr<DB> {
        self.expr
    }
}

impl<T, DB: Backend> IntoOrder<DB> for Typed<T, DB> {
    fn into_order(self) -> Order<DB> {
        self.asc()
    }
}

impl<T, DB: Backend> ColumnOf<DB, T> for Typed<T, DB> {
    fn column_of(self) -> Expr<DB> {
        self.expr
    }
}

/// One typed expression selected alone: its rows are 1-tuples. Use
/// [`pluck`](super::Builder::pluck) for a plain list of values.
impl<T, DB: Backend> IntoSelections<DB> for Typed<T, DB> {
    type Rows = (T,);

    fn into_selections(self) -> Vec<Selection<DB>> {
        vec![Selection(ast::Selection {
            expr: self.expr.0,
            alias: None,
        })]
    }
}

impl<T, DB: Backend> SelectionItem<DB> for Typed<T, DB> {
    type Row = Known<T>;

    fn into_item(self) -> Selection<DB> {
        Selection(ast::Selection {
            expr: self.expr.0,
            alias: None,
        })
    }
}
