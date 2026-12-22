//! Typed columns and typed rows: `RoleUser::user_id.eq(5)`, and queries that
//! return `RoleUser`s or typed tuples.

use std::any::Any as AnyType;
use std::borrow::Borrow;
use std::fmt;
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::rc::Rc;

use karmaio::stream::Stream;
use samavaya_db::FromRow;
use samavaya_db::any::Any;

use super::Builder;
use super::computed::{Nullable, Numeric, Typed};
use super::expr::{
    Condition, Expr, IntoColumn, IntoExpr, IntoList, IntoOrder, IntoSelections, Known, Order, Selection, SelectionItem,
    parse_column,
};
use super::target::On;
use crate::backend::Backend;
use crate::db::stream::{TryAsyncStream, Yielder};
use crate::error::{Error, Result};
use crate::sql::Value;
use crate::sql::ast::{self, ColumnRef, InList, Select};

/// A column of table or model `M` whose values are `T`, such as `RoleUser::user_id`.
///
/// `#[derive(Table)]` generates one per field, as an associated constant named after it. Columns
/// compare only with values of their type ([`Operand`]), select into typed rows, and are written
/// qualified by their table (`"role_user"."user_id"`).
///
/// Mismatches are compile errors:
///
/// ```compile_fail
/// # #[derive(samavaya::Table)] #[cfg_attr(feature = "serde", derive(serde::Serialize))] struct RoleUser { user_id: i64 }
/// let query = RoleUser::query().filter(RoleUser::user_id.eq("seven"));
/// ```
///
/// `is_null` exists only for `Option` columns, and `like` only for text columns:
///
/// ```compile_fail
/// # #[derive(samavaya::Table)] #[cfg_attr(feature = "serde", derive(serde::Serialize))] struct RoleUser { user_id: i64 }
/// let query = RoleUser::query().filter(RoleUser::user_id.is_null());
/// ```
///
/// ```compile_fail
/// # #[derive(samavaya::Table)] #[cfg_attr(feature = "serde", derive(serde::Serialize))] struct RoleUser { user_id: i64 }
/// let query = RoleUser::query().filter(RoleUser::user_id.like("7%"));
/// ```
///
/// ```
/// # #[derive(samavaya::Table)] #[cfg_attr(feature = "serde", derive(serde::Serialize))] struct RoleUser { user_id: i64, note: Option<String> }
/// let note = String::from("hi");
/// let query = RoleUser::query()
///     .filter(RoleUser::user_id.eq(7) & RoleUser::note.eq(&note) & RoleUser::note.like("h%"));
/// ```
pub struct Column<M, T> {
    table: &'static str,
    name: &'static str,
    marker: PhantomData<fn() -> (M, T)>,
}

impl<M, T> Clone for Column<M, T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<M, T> Copy for Column<M, T> {}

impl<M, T> fmt::Debug for Column<M, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.table, self.name)
    }
}

/// Something a column of type `T` compares with: a `T`, a `&T`, a `&str` for a text column, a `T`
/// for an `Option<T>` column, or another column of type `T`.
#[diagnostic::on_unimplemented(
    message = "a `{Self}` can't be compared with a column of type `{T}`",
    label = "expected a `{T}`, a `&{T}` or a column of type `{T}`"
)]
pub trait Operand<T, DB: Backend> {
    #[doc(hidden)]
    fn into_operand(self) -> Expr<DB>;
}

impl<T: IntoExpr<DB>, DB: Backend> Operand<T, DB> for T {
    fn into_operand(self) -> Expr<DB> {
        self.into_expr()
    }
}

impl<T: IntoExpr<DB> + Clone, DB: Backend> Operand<T, DB> for &T {
    fn into_operand(self) -> Expr<DB> {
        self.clone().into_expr()
    }
}

impl<T: IntoExpr<DB>, DB: Backend> Operand<Option<T>, DB> for T {
    fn into_operand(self) -> Expr<DB> {
        self.into_expr()
    }
}

impl<T: IntoExpr<DB> + Clone, DB: Backend> Operand<Option<T>, DB> for &T {
    fn into_operand(self) -> Expr<DB> {
        self.clone().into_expr()
    }
}

impl<DB: Backend> Operand<String, DB> for &str
where
    String: IntoExpr<DB>,
{
    fn into_operand(self) -> Expr<DB> {
        self.to_owned().into_expr()
    }
}

impl<DB: Backend> Operand<Option<String>, DB> for &str
where
    String: IntoExpr<DB>,
{
    fn into_operand(self) -> Expr<DB> {
        self.to_owned().into_expr()
    }
}

impl<M, T, DB: Backend> Operand<T, DB> for Column<M, T> {
    fn into_operand(self) -> Expr<DB> {
        self.expr()
    }
}

/// The values a column of type `T` is compared with in [`Column::is_in`]: an array, `Vec` or
/// slice of operands, or a single-column subquery.
pub trait OperandList<T, DB: Backend> {
    #[doc(hidden)]
    fn into_operand_list(self) -> InList<Value<DB>>;
}

impl<T, DB: Backend, O: Operand<T, DB>, const N: usize> OperandList<T, DB> for [O; N] {
    fn into_operand_list(self) -> InList<Value<DB>> {
        InList::Values(self.into_iter().map(|o| o.into_operand().0).collect())
    }
}

impl<T, DB: Backend, O: Operand<T, DB>> OperandList<T, DB> for Vec<O> {
    fn into_operand_list(self) -> InList<Value<DB>> {
        InList::Values(self.into_iter().map(|o| o.into_operand().0).collect())
    }
}

impl<T, DB: Backend, O: Operand<T, DB> + Clone> OperandList<T, DB> for &[O] {
    fn into_operand_list(self) -> InList<Value<DB>> {
        InList::Values(self.iter().map(|o| o.clone().into_operand().0).collect())
    }
}

/// A subquery selecting one typed column of type `T`.
impl<T, DB: Backend> OperandList<T, DB> for Builder<(T,), DB> {
    fn into_operand_list(self) -> InList<Value<DB>> {
        self.into_list()
    }
}

/// An untyped single-column subquery.
impl<T, DB: Backend> OperandList<T, DB> for Builder<(), DB> {
    fn into_operand_list(self) -> InList<Value<DB>> {
        self.into_list()
    }
}

impl<M, T> Column<M, T> {
    #[doc(hidden)]
    pub const fn new(table: &'static str, name: &'static str) -> Self {
        Self {
            table,
            name,
            marker: PhantomData,
        }
    }

    /// The column's name.
    pub const fn name(self) -> &'static str {
        self.name
    }

    /// The name of the column's table.
    pub const fn table(self) -> &'static str {
        self.table
    }

    /// The column as an untyped expression, for functions and untyped selections:
    /// `RoleUser::granted_at.expr().year()`.
    pub fn expr<DB: Backend>(self) -> Expr<DB> {
        Expr(ast::Expr::Column(ColumnRef::new(Some(self.table.into()), self.name)))
    }

    fn compare<DB: Backend>(
        self,
        other: impl Operand<T, DB>,
        f: fn(Expr<DB>, Expr<DB>) -> Condition<DB>,
    ) -> Condition<DB> {
        f(self.expr(), other.into_operand())
    }

    /// `self = other`.
    pub fn eq<DB: Backend>(self, other: impl Operand<T, DB>) -> Condition<DB> {
        self.compare(other, Expr::eq)
    }

    /// `self = value` when `value` is `Some`; `None` is no condition, so `filter` adds nothing:
    /// `filter(Post::status.eq_if_some(status))`.
    pub fn eq_if_some<DB: Backend>(self, value: Option<impl Operand<T, DB>>) -> Option<Condition<DB>> {
        value.map(|value| self.eq(value))
    }

    /// `self <> other`.
    pub fn ne<DB: Backend>(self, other: impl Operand<T, DB>) -> Condition<DB> {
        self.compare(other, Expr::ne)
    }

    /// `self < other`.
    pub fn lt<DB: Backend>(self, other: impl Operand<T, DB>) -> Condition<DB> {
        self.compare(other, Expr::lt)
    }

    /// `self <= other`.
    pub fn le<DB: Backend>(self, other: impl Operand<T, DB>) -> Condition<DB> {
        self.compare(other, Expr::le)
    }

    /// `self > other`.
    pub fn gt<DB: Backend>(self, other: impl Operand<T, DB>) -> Condition<DB> {
        self.compare(other, Expr::gt)
    }

    /// `self >= other`.
    pub fn ge<DB: Backend>(self, other: impl Operand<T, DB>) -> Condition<DB> {
        self.compare(other, Expr::ge)
    }

    /// `self BETWEEN low AND high`, inclusive.
    pub fn between<DB: Backend>(self, low: impl Operand<T, DB>, high: impl Operand<T, DB>) -> Condition<DB> {
        self.expr().between(low.into_operand(), high.into_operand())
    }

    /// `self NOT BETWEEN low AND high`.
    pub fn not_between<DB: Backend>(self, low: impl Operand<T, DB>, high: impl Operand<T, DB>) -> Condition<DB> {
        self.expr().not_between(low.into_operand(), high.into_operand())
    }

    /// `self IN (..)`: one of the values, or of the rows of a single-column subquery. An empty
    /// list matches nothing.
    pub fn is_in<DB: Backend>(self, list: impl OperandList<T, DB>) -> Condition<DB> {
        Condition(ast::Condition::In {
            expr: self.expr::<DB>().0,
            list: list.into_operand_list(),
            negated: false,
        })
    }

    /// `self NOT IN (..)`. An empty list matches everything.
    pub fn is_not_in<DB: Backend>(self, list: impl OperandList<T, DB>) -> Condition<DB> {
        Condition(ast::Condition::In {
            expr: self.expr::<DB>().0,
            list: list.into_operand_list(),
            negated: true,
        })
    }

    /// `self IS DISTINCT FROM other`: unequal, treating two `NULL`s as equal.
    pub fn is_distinct_from<DB: Backend>(self, other: impl Operand<T, DB>) -> Condition<DB> {
        self.compare(other, Expr::is_distinct_from)
    }

    /// `self IS NOT DISTINCT FROM other`: equal, treating two `NULL`s as equal.
    pub fn is_not_distinct_from<DB: Backend>(self, other: impl Operand<T, DB>) -> Condition<DB> {
        self.compare(other, Expr::is_not_distinct_from)
    }

    /// Selects the column as `alias`, in an untyped selection.
    pub fn alias<DB: Backend>(self, alias: &str) -> Selection<DB> {
        self.expr().alias(alias)
    }

    /// Sorts by the column, ascending.
    pub fn asc<DB: Backend>(self) -> Order<DB> {
        self.expr().asc()
    }

    /// Sorts by the column, descending.
    pub fn desc<DB: Backend>(self) -> Order<DB> {
        self.expr().desc()
    }
}

impl<M, T> Column<M, Option<T>> {
    /// `self IS NULL`.
    pub fn is_null<DB: Backend>(self) -> Condition<DB> {
        self.expr().is_null()
    }

    /// `self IS NOT NULL`.
    pub fn is_not_null<DB: Backend>(self) -> Condition<DB> {
        self.expr().is_not_null()
    }
}

/// JSON columns: [`Json<T>`](samavaya_db::types::Json), `JsonValue`, structs with
/// `#[derive(Json)]`, and `Option`s of them.
pub trait JsonColumn {}

impl<T: JsonColumn> JsonColumn for Option<T> {}

#[cfg(feature = "json")]
impl<T> JsonColumn for samavaya_db::types::Json<T> {}

#[cfg(feature = "json")]
impl JsonColumn for samavaya_db::types::JsonValue {}

impl<M, T: JsonColumn> Column<M, T> {
    /// The value at `path` inside the JSON column, as text: `User::preferences.path("theme")`.
    /// `->` separates keys and `[0]` indexes an array: `"notifications->email"`,
    /// `"languages[0]"`. Compare it with text, or call [`as_json`](Expr::as_json) to compare
    /// with JSON values.
    pub fn path<DB: Backend>(self, path: &str) -> Expr<DB> {
        Expr(ast::Expr::Json {
            target: Box::new(self.expr::<DB>().0),
            path: super::expr::parse_json_path(path),
            as_text: true,
        })
    }

    /// The JSON value contains `value`, given as JSON: `Post::tags.json_contains(json!(["rust"]))`.
    pub fn json_contains<DB: Backend>(self, value: impl IntoExpr<DB>) -> Condition<DB> {
        self.expr::<DB>().json_contains(value)
    }

    /// The JSON value has a value at `path`: `User::preferences.json_has_key("theme")`.
    pub fn json_has_key<DB: Backend>(self, path: &str) -> Condition<DB> {
        self.path::<DB>(path).json_has_key()
    }

    /// The number of elements of the JSON array.
    pub fn json_length<DB: Backend>(self) -> Expr<DB> {
        self.expr::<DB>().json_length()
    }
}

/// A struct stored across several columns of a model's table: what `#[derive(Embed)]`
/// implements. A model field marked `#[samavaya(embed)]` reads and writes it as columns named
/// after the field: `total: Money` is `total_amount` and `total_currency`.
/// `#[samavaya(embed = "refunded")]` sets another prefix, and `#[samavaya(embed = "")]` none.
///
/// ```rust,ignore
/// #[derive(Clone, Debug, PartialEq, db::Embed)]
/// pub struct Money { pub amount: i64, pub currency: String }
///
/// #[model]
/// pub struct Order {
///     pub id: i64,
///     #[samavaya(embed)]
///     pub total: Money,
/// }
///
/// let order = create!(Order { total: Money { amount: 1500, currency: "USD".into() } }).await?;
/// let large = Order::query().filter(Order::total.amount.gt(1000)).get().await?;
/// let same = Order::query().filter(Order::total.eq(&price)).get().await?;
/// ```
///
/// `update!` writes only the columns whose fields changed. An embedded field can't be an
/// `Option`; make its fields `Option`s instead:
///
/// ```compile_fail
/// # use samavaya::db;
/// # use samavaya::model::model;
/// #[derive(Clone, Debug, PartialEq, db::Embed)]
/// pub struct Money { pub amount: i64 }
///
/// #[model]
/// pub struct Order { pub id: i64, #[samavaya(embed)] pub total: Option<Money> }
/// ```
pub trait Embed: Clone + PartialEq + 'static {
    /// The columns, in field order, before a model's prefix.
    #[doc(hidden)]
    const __FIELDS: &'static [&'static str];

    /// The typed columns of a model `M` that embeds this type: `Order::total`.
    #[doc(hidden)]
    type __Columns<M: 'static>: Copy;

    /// The indexes of the fields that differ from `before`'s.
    #[doc(hidden)]
    fn __changed(&self, before: &Self) -> Vec<usize>;

    #[doc(hidden)]
    fn __field(&self, index: usize) -> Option<&dyn AnyType>;

    #[doc(hidden)]
    fn __field_mut(&mut self, index: usize) -> Option<&mut dyn AnyType>;
}

/// Text columns: `String` and `Option<String>`.
pub trait TextColumn {}

impl TextColumn for String {}

impl TextColumn for Option<String> {}

impl<M, T: TextColumn> Column<M, T> {
    /// Matches a `LIKE` pattern, case-insensitively: `%` matches any text, `_` one character.
    pub fn like<DB: Backend>(self, pattern: &str) -> Condition<DB> {
        self.expr().like(pattern)
    }

    /// Doesn't match a `LIKE` pattern, case-insensitively.
    pub fn not_like<DB: Backend>(self, pattern: &str) -> Condition<DB> {
        self.expr().not_like(pattern)
    }

    /// Matches a `LIKE` pattern, case-sensitively.
    pub fn like_case_sensitive<DB: Backend>(self, pattern: &str) -> Condition<DB> {
        self.expr().like_case_sensitive(pattern)
    }

    /// Starts with `text`, taken literally, case-insensitively.
    pub fn starts_with<DB: Backend>(self, text: &str) -> Condition<DB> {
        self.expr().starts_with(text)
    }

    /// Ends with `text`, taken literally, case-insensitively.
    pub fn ends_with<DB: Backend>(self, text: &str) -> Condition<DB> {
        self.expr().ends_with(text)
    }

    /// Contains `text`, taken literally, case-insensitively.
    pub fn contains<DB: Backend>(self, text: &str) -> Condition<DB> {
        self.expr().contains(text)
    }

    /// [`contains`](Self::contains) when `text` is `Some`; `None` is no condition:
    /// `filter(Post::title.contains_if_some(&search))`.
    pub fn contains_if_some<DB: Backend, S: AsRef<str>>(self, text: impl Borrow<Option<S>>) -> Option<Condition<DB>> {
        self.expr().contains_if_some(text)
    }
}

// Columns in untyped positions.

impl<M, T, DB: Backend> IntoColumn<DB> for Column<M, T> {
    fn into_column(self) -> Expr<DB> {
        self.expr()
    }
}

impl<M, T, DB: Backend> IntoOrder<DB> for Column<M, T> {
    fn into_order(self) -> Order<DB> {
        self.asc()
    }
}

impl<M, T, DB: Backend> IntoExpr<DB> for Column<M, T> {
    fn into_expr(self) -> Expr<DB> {
        self.expr()
    }
}

/// A column for [`in_order_of`](super::Builder::in_order_of): an untyped name or expression,
/// which takes any values, or a typed [`Column`], which takes values of its own type.
pub trait InOrderOfColumn<DB: Backend, V> {
    /// Whether the column holds `value`, treating `NULL`s as equal.
    #[doc(hidden)]
    fn __holds(&self, value: V) -> Condition<DB>;
}

impl<DB: Backend, V: IntoExpr<DB>> InOrderOfColumn<DB, V> for &str {
    fn __holds(&self, value: V) -> Condition<DB> {
        Expr::<DB>(parse_column(self)).is_not_distinct_from(value)
    }
}

impl<DB: Backend, V: IntoExpr<DB>> InOrderOfColumn<DB, V> for String {
    fn __holds(&self, value: V) -> Condition<DB> {
        self.as_str().__holds(value)
    }
}

impl<DB: Backend, V: IntoExpr<DB>> InOrderOfColumn<DB, V> for Expr<DB> {
    fn __holds(&self, value: V) -> Condition<DB> {
        self.clone().is_not_distinct_from(value)
    }
}

impl<M, T, DB: Backend, V: Operand<T, DB>> InOrderOfColumn<DB, V> for Column<M, T> {
    fn __holds(&self, value: V) -> Condition<DB> {
        self.is_not_distinct_from(value)
    }
}

/// A column read as values of `T`: a typed [`Column`] of type `T`, or an untyped name or
/// expression, whose `T` the caller names (`pluck::<String>("email")`).
pub trait ColumnOf<DB: Backend, T> {
    #[doc(hidden)]
    fn column_of(self) -> Expr<DB>;
}

impl<M, T, DB: Backend> ColumnOf<DB, T> for Column<M, T> {
    fn column_of(self) -> Expr<DB> {
        self.expr()
    }
}

impl<DB: Backend, T> ColumnOf<DB, T> for &str {
    fn column_of(self) -> Expr<DB> {
        Expr(parse_column(self))
    }
}

impl<DB: Backend, T> ColumnOf<DB, T> for String {
    fn column_of(self) -> Expr<DB> {
        Expr(parse_column(&self))
    }
}

impl<DB: Backend, T> ColumnOf<DB, T> for Expr<DB> {
    fn column_of(self) -> Expr<DB> {
        self
    }
}

/// A column [`Builder::sum`](crate::db::Builder::sum) adds up, read as `S`: a typed
/// [`Column`] or [`Typed`] expression of numbers, whose sum widens as [`Typed::sum`] does
/// (`i64` for integers, `f64` for floats, the decimal type itself), or an untyped name or
/// expression, whose sum is converted to the type the caller names: `sum::<i64>("votes")`,
/// `i16`, `i32`, `i64`, `f32`, `f64` or a decimal type.
pub trait SumOf<DB: Backend, S> {
    #[doc(hidden)]
    fn __sum(self) -> Expr<DB>;
}

impl<M, T, DB: Backend> SumOf<DB, <T::Inner as Numeric>::Sum> for Column<M, T>
where
    T: Nullable,
    T::Inner: Numeric,
{
    fn __sum(self) -> Expr<DB> {
        self.sum::<DB>().expr()
    }
}

impl<T, DB: Backend> SumOf<DB, <T::Inner as Numeric>::Sum> for Typed<T, DB>
where
    T: Nullable,
    T::Inner: Numeric,
{
    fn __sum(self) -> Expr<DB> {
        self.sum().expr()
    }
}

mod sum_target {
    use crate::sql::ast::Cast;

    /// A type an untyped sum is converted to.
    pub trait SumTarget {
        const CAST: Option<Cast>;
    }

    macro_rules! sum_targets {
        ($($(#[$cfg:meta])* $ty:ty => $cast:expr;)*) => {$(
            $(#[$cfg])*
            impl SumTarget for $ty {
                const CAST: Option<Cast> = $cast;
            }
        )*};
    }

    sum_targets! {
        i16 => Some(Cast::SmallInt);
        i32 => Some(Cast::Integer);
        i64 => Some(Cast::BigInt);
        f32 => Some(Cast::Real);
        f64 => Some(Cast::Double);
        #[cfg(feature = "rust_decimal")]
        samavaya_db::types::Decimal => None;
        #[cfg(feature = "bigdecimal")]
        samavaya_db::types::BigDecimal => None;
    }
}

fn untyped_sum<DB: Backend, S: sum_target::SumTarget>(column: ast::Expr<Value<DB>>) -> Expr<DB> {
    let sum = ast::Expr::Aggregate(ast::Aggregate::Sum, Box::new(column));
    Expr(match S::CAST {
        Some(cast) => ast::Expr::Cast(Box::new(sum), cast),
        None => sum,
    })
}

impl<DB: Backend, S: sum_target::SumTarget> SumOf<DB, S> for &str {
    fn __sum(self) -> Expr<DB> {
        untyped_sum::<DB, S>(parse_column(self))
    }
}

impl<DB: Backend, S: sum_target::SumTarget> SumOf<DB, S> for String {
    fn __sum(self) -> Expr<DB> {
        untyped_sum::<DB, S>(parse_column(&self))
    }
}

impl<DB: Backend, S: sum_target::SumTarget> SumOf<DB, S> for Expr<DB> {
    fn __sum(self) -> Expr<DB> {
        untyped_sum::<DB, S>(self.0)
    }
}

// Typed selections.

/// Tuples of typed selections are typed rows: `select((RoleUser::user_id, RoleUser::role_id))`
/// returns `(i64, i64)` rows.
macro_rules! tuple_records {
    ($($t:ident),+) => {
        impl<$($t),+> Record for ($($t,)+) {}
    };
}

tuple_records!(A);
tuple_records!(A, B);
tuple_records!(A, B, C);
tuple_records!(A, B, C, D);
tuple_records!(A, B, C, D, E);
tuple_records!(A, B, C, D, E, F);
tuple_records!(A, B, C, D, E, F, G);
tuple_records!(A, B, C, D, E, F, G, H);

impl<DB: Backend, M, T> SelectionItem<DB> for Column<M, T> {
    type Row = Known<T>;

    fn into_item(self) -> Selection<DB> {
        Selection(ast::Selection {
            expr: self.expr::<DB>().0,
            alias: None,
        })
    }
}

/// One typed column selected alone: its rows are 1-tuples. Use [`pluck`](Builder::pluck) for a
/// plain list of values.
impl<DB: Backend, M, T> IntoSelections<DB> for Column<M, T> {
    type Rows = (T,);

    fn into_selections(self) -> Vec<Selection<DB>> {
        vec![Selection(ast::Selection {
            expr: self.expr::<DB>().0,
            alias: None,
        })]
    }
}

// Typed rows.

/// A typed row a query returns: a [`Table`] struct, a model, or a tuple from a typed
/// [`select`](Builder::select). A query of `Record`s runs with [`get`](Builder::get) and the
/// other reads without naming the row type; untyped queries name it (`get::<T>()`).
pub trait Record: Sized {
    /// How a query of these rows loads its relations: models have a reader, other rows none.
    #[doc(hidden)]
    fn __reader<DB: Backend>() -> Option<Reader<Self, DB>> {
        None
    }
}

/// A boxed future, for the fn pointers of a [`Reader`].
pub(crate) type Boxed<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

/// Adds the joins and selections a query's eager loads read from its rows (none without a
/// select), and returns the plan to finish with.
type Prepare<M, DB> = fn(&Builder<M, DB>, Option<&mut Select<Value<DB>>>) -> Rc<dyn AnyType>;

/// Loads the planned relations into the models decoded from the rows.
type Finish<M, DB> =
    for<'a> fn(&'a dyn AnyType, &'a mut [M], &'a Vec<<DB as samavaya_db::Database>::Row>) -> Boxed<'a, Result<()>>;

/// How a model query loads relations around reading its rows. Not public API.
#[doc(hidden)]
pub struct Reader<M, DB: Backend> {
    pub(crate) prepare: Prepare<M, DB>,
    pub(crate) finish: Finish<M, DB>,
    /// The model's table and key column, which cursor pagination orders by when the query
    /// has no order.
    pub(crate) key: (&'static str, &'static str),
}

impl<M, DB: Backend> Clone for Reader<M, DB> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<M, DB: Backend> Copy for Reader<M, DB> {}

/// Decodes a struct from the columns of a row whose names start with a prefix, as a model or
/// join row joined into another model's query is read. `#[model]` and `#[derive(Table)]`
/// implement it. Not public API.
#[doc(hidden)]
pub trait Prefixed<'r, R>: Sized {
    fn __from_prefixed(row: &'r R, prefix: &str) -> std::result::Result<Self, samavaya_db::Error>;
}

/// A table with typed columns, from `#[derive(Table)]`: a pivot or reporting table that has no
/// model.
///
/// ```rust,ignore
/// use samavaya::db::{self, Table};
///
/// #[derive(Table)]
/// struct RoleUser {
///     user_id: i64,
///     role_id: i64,
///     granted_at: Option<jiff::Timestamp>,
/// }
///
/// let roles: Vec<i64> = RoleUser::query()
///     .filter(RoleUser::user_id.eq(7) & RoleUser::granted_at.is_not_null())
///     .pluck(RoleUser::role_id)
///     .await?;
/// let pairs: Vec<(i64, i64)> = RoleUser::query()
///     .select((RoleUser::user_id, RoleUser::role_id))
///     .get()
///     .await?;
/// ```
///
/// The derive generates:
///
/// - a [`Column`] per field, as an associated constant named after it (`RoleUser::user_id`);
/// - `query()`, a query on the table returning `Self`s, which it decodes with the
///   [`FromRow`](crate::FromRow) the derive also implements;
/// - this trait, whose [`NAME`](Self::NAME) is the table's name.
///
/// The table is the snake_case of the struct's name (`RoleUser` is `role_user`), the usual name
/// for a pivot table; `#[samavaya(table = "..")]` names another. The other attributes are those of
/// [`FromRow`](crate::FromRow): a `rename`d field's column has the new name, a `try_from` field's
/// column has the type it converts from, and `skip`ped and `flatten`ed fields have no column.
pub trait Table: Record + Sized {
    /// The table's name.
    const NAME: &'static str;

    /// The table's columns.
    #[doc(hidden)]
    const __COLUMNS: &'static [&'static str] = &[];

    /// The columns an insert must set, as a join row: those that aren't `Option`s, timestamps or
    /// marked `#[samavaya(db_default)]`.
    #[doc(hidden)]
    const __REQUIRED: &'static [&'static str] = &[];

    /// A query on the table, selecting its columns, which returns `Self`s.
    fn query() -> Builder<Self, Any> {
        let mut query = Builder::from_source(ast::Source::Table(ast::Table::new(Self::NAME)), On::Default);
        query.select.columns = vec![ast::Selection {
            expr: ast::Expr::All(Some(Self::NAME.into())),
            alias: None,
        }];
        query
    }
}

/// The column type of the field of a `#[derive(Table)]` struct whose name `FIELD` stands for, so
/// `#[derive(Fill)]` can require it to encode for a backend. Not public API.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` doesn't have every column this struct fills",
    note = "each field fills the join row's column of its name, or the one `#[samavaya(rename = \"..\")]` names; \
            `#[samavaya(skip)]` leaves it out"
)]
pub trait TypedField<const FIELD: u64> {
    type Value;
}

/// The `created_at` and `updated_at` values a join-table write sets, which `#[derive(Table)]`
/// implements for the backends its timestamp types encode for. Not public API.
#[doc(hidden)]
pub trait JoinStamps<DB: Backend> {
    /// `created_at` and `updated_at` for an insert, or `updated_at` alone, with one instant.
    fn __stamps(write: JoinWrite) -> Vec<(&'static str, Expr<DB>)>;
}

/// The write a join row's timestamps are for. Not public API.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinWrite {
    Insert,
    Update,
}

impl<DB: Backend> Builder<(), DB> {
    /// Returns every row, decoded as `T`: a tuple (`get::<(i64, String)>()`), or a struct that
    /// derives [`FromRow`](crate::FromRow).
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or a row doesn't decode.
    pub async fn get<T>(&self) -> Result<Vec<T>>
    where
        T: for<'r> FromRow<'r, DB::Row>,
    {
        self.get_as().await
    }

    /// Returns the first row, if any.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or the row doesn't decode.
    pub async fn first<T>(&self) -> Result<Option<T>>
    where
        T: for<'r> FromRow<'r, DB::Row>,
    {
        self.first_as().await
    }

    /// Returns the only row.
    ///
    /// # Errors
    ///
    /// Returns [`RowNotFound`](samavaya_db::Error::RowNotFound) if there is none,
    /// [`Error::MultipleRows`](crate::Error::MultipleRows) if there are several, or an error if
    /// the query fails or the row doesn't decode.
    pub async fn sole<T>(&self) -> Result<T>
    where
        T: for<'r> FromRow<'r, DB::Row>,
    {
        self.sole_as().await
    }

    /// Returns the row whose `id` column is `id`, if any.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or the row doesn't decode.
    pub async fn find<T>(&self, id: impl IntoExpr<DB>) -> Result<Option<T>>
    where
        T: for<'r> FromRow<'r, DB::Row>,
    {
        self.find_as(id).await
    }

    /// Streams the rows, decoded as `T`, holding one connection until the stream ends or is
    /// dropped. Inside a transaction, its connection is busy meanwhile: other queries on it fail
    /// rather than wait.
    pub fn cursor<T>(&self) -> impl Stream<Item = Result<T>> + use<DB, T>
    where
        T: for<'r> FromRow<'r, DB::Row> + 'static,
    {
        self.cursor_as()
    }

    /// Streams the rows in pages of `size`, one query per page, in the query's order, which it
    /// must have. Rows changed meanwhile can be skipped or repeated; prefer
    /// [`chunk_by_id`](Self::chunk_by_id) when changing the rows being read.
    ///
    /// The stream's first item is an error if `size` is 0 or the query has no order.
    pub fn chunk<T>(&self, size: u64) -> impl Stream<Item = Result<Vec<T>>> + use<DB, T>
    where
        T: for<'r> FromRow<'r, DB::Row> + 'static,
    {
        self.chunk_as(size, None)
    }

    /// Streams the rows in pages of `size`, ordered by the integer column `key` and read after the
    /// last key of the previous page, so rows can be changed while reading them. The selection
    /// must include `key`.
    ///
    /// The stream's first item is an error if `size` is 0.
    pub fn chunk_by_id<T>(&self, size: u64, key: &str) -> impl Stream<Item = Result<Vec<T>>> + use<DB, T>
    where
        T: for<'r> FromRow<'r, DB::Row> + 'static,
    {
        self.chunk_by_id_as(size, key, false, None)
    }

    /// [`chunk_by_id`](Self::chunk_by_id) from the highest key down.
    pub fn chunk_by_id_desc<T>(&self, size: u64, key: &str) -> impl Stream<Item = Result<Vec<T>>> + use<DB, T>
    where
        T: for<'r> FromRow<'r, DB::Row> + 'static,
    {
        self.chunk_by_id_as(size, key, true, None)
    }

    /// Streams the rows one by one, querying a page of `size` at a time as
    /// [`chunk_by_id`](Self::chunk_by_id) does, so rows can be changed while reading them and no
    /// connection is held between pages.
    ///
    /// The stream's first item is an error if `size` is 0.
    pub fn lazy_by_id<T>(&self, size: u64, key: &str) -> impl Stream<Item = Result<T>> + use<DB, T>
    where
        T: for<'r> FromRow<'r, DB::Row> + 'static,
    {
        self.lazy_by_id_as(size, key, false, None)
    }

    /// [`lazy_by_id`](Self::lazy_by_id) from the highest key down.
    pub fn lazy_by_id_desc<T>(&self, size: u64, key: &str) -> impl Stream<Item = Result<T>> + use<DB, T>
    where
        T: for<'r> FromRow<'r, DB::Row> + 'static,
    {
        self.lazy_by_id_as(size, key, true, None)
    }
}

impl<M, DB: Backend> Builder<M, DB> {
    /// Reads the rows of `select`, decoding each with `decode` and loading the query's relations
    /// with `reader`.
    pub(crate) async fn read_records(
        &self,
        mut select: Select<Value<DB>>,
        reader: Option<Reader<M, DB>>,
        decode: impl Fn(&DB::Row) -> std::result::Result<M, samavaya_db::Error>,
    ) -> Result<Vec<M>> {
        let plan = match reader {
            Some(reader) if !self.eager.is_empty() => Some((reader.prepare)(self, Some(&mut select))),
            _ => None,
        };
        let rows = self.fetch_all(select).await?;
        let mut records = rows
            .iter()
            .map(|row| decode(row).map_err(Error::from))
            .collect::<Result<Vec<_>>>()?;
        if let (Some(reader), Some(plan)) = (reader, plan) {
            (reader.finish)(&*plan, &mut records, &rows).await?;
        }
        Ok(records)
    }

    /// The reader and plan for streaming pages of a query that loads relations: they load with
    /// separate queries per page.
    pub(crate) fn page_loader(&self, reader: Option<Reader<M, DB>>) -> Option<(Reader<M, DB>, Rc<dyn AnyType>)> {
        match reader {
            Some(reader) if !self.eager.is_empty() => Some((reader, (reader.prepare)(self, None))),
            _ => None,
        }
    }
}

impl<M: Record, DB: Backend> Builder<M, DB> {
    /// Returns every row, with the relations the query loads.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or a row doesn't decode.
    pub async fn get(&self) -> Result<Vec<M>>
    where
        M: for<'r> FromRow<'r, DB::Row>,
    {
        self.read_records(self.select.clone(), M::__reader::<DB>(), |row| M::from_row(row))
            .await
    }

    /// Returns the first row, if any.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or the row doesn't decode.
    pub async fn first(&self) -> Result<Option<M>>
    where
        M: for<'r> FromRow<'r, DB::Row>,
    {
        let mut select = self.select.clone();
        select.limit = Some(1);
        let rows = self
            .read_records(select, M::__reader::<DB>(), |row| M::from_row(row))
            .await?;
        Ok(rows.into_iter().next())
    }

    /// Returns the only row.
    ///
    /// # Errors
    ///
    /// Returns [`RowNotFound`](samavaya_db::Error::RowNotFound) if there is none,
    /// [`Error::MultipleRows`](crate::Error::MultipleRows) if there are several, or an error if
    /// the query fails or the row doesn't decode.
    pub async fn sole(&self) -> Result<M>
    where
        M: for<'r> FromRow<'r, DB::Row>,
    {
        let mut select = self.select.clone();
        select.limit = Some(2);
        let mut rows = self
            .read_records(select, M::__reader::<DB>(), |row| M::from_row(row))
            .await?;
        match rows.len() {
            1 => Ok(rows.remove(0)),
            0 => Err(samavaya_db::Error::RowNotFound.into()),
            _ => Err(Error::MultipleRows),
        }
    }

    /// Streams the rows, holding one connection until the stream ends or is dropped.
    ///
    /// A query that eager-loads relations can't stream row by row: its first item is an error.
    /// Read it in pages with [`chunk`](Self::chunk) instead.
    pub fn cursor(&self) -> impl Stream<Item = Result<M>> + use<M, DB>
    where
        M: for<'r> FromRow<'r, DB::Row> + 'static,
    {
        if self.eager.is_empty() {
            self.cursor_as()
        } else {
            TryAsyncStream::new(|_: Yielder<M>| async {
                Err(Error::InvalidQuery(
                    "`cursor` can't load relations row by row: read the query with `chunk`",
                ))
            })
        }
    }

    /// Streams the rows in pages of `size`, in the query's order, which it must have, loading
    /// the query's relations for each page. See [`Builder::chunk`](Builder::<(), DB>::chunk).
    pub fn chunk(&self, size: u64) -> impl Stream<Item = Result<Vec<M>>> + use<M, DB>
    where
        M: for<'r> FromRow<'r, DB::Row> + 'static,
    {
        self.chunk_as(size, self.page_loader(M::__reader::<DB>()))
    }

    /// Streams the rows in pages of `size`, ordered by the integer column `key`, loading the
    /// query's relations for each page. See
    /// [`Builder::chunk_by_id`](Builder::<(), DB>::chunk_by_id).
    pub fn chunk_by_id<K: ColumnOf<DB, i64>>(
        &self,
        size: u64,
        key: K,
    ) -> impl Stream<Item = Result<Vec<M>>> + use<M, DB, K>
    where
        M: for<'r> FromRow<'r, DB::Row> + 'static,
    {
        self.chunk_by_id_as(size, &key_name(key), false, self.page_loader(M::__reader::<DB>()))
    }

    /// [`chunk_by_id`](Self::chunk_by_id) from the highest key down.
    pub fn chunk_by_id_desc<K: ColumnOf<DB, i64>>(
        &self,
        size: u64,
        key: K,
    ) -> impl Stream<Item = Result<Vec<M>>> + use<M, DB, K>
    where
        M: for<'r> FromRow<'r, DB::Row> + 'static,
    {
        self.chunk_by_id_as(size, &key_name(key), true, self.page_loader(M::__reader::<DB>()))
    }

    /// Streams the rows one by one, querying a page of `size` at a time ordered by the integer
    /// column `key`, and loading the query's relations for each page. See
    /// [`Builder::lazy_by_id`](Builder::<(), DB>::lazy_by_id).
    pub fn lazy_by_id<K: ColumnOf<DB, i64>>(&self, size: u64, key: K) -> impl Stream<Item = Result<M>> + use<M, DB, K>
    where
        M: for<'r> FromRow<'r, DB::Row> + 'static,
    {
        self.lazy_by_id_as(size, &key_name(key), false, self.page_loader(M::__reader::<DB>()))
    }

    /// [`lazy_by_id`](Self::lazy_by_id) from the highest key down.
    pub fn lazy_by_id_desc<K: ColumnOf<DB, i64>>(
        &self,
        size: u64,
        key: K,
    ) -> impl Stream<Item = Result<M>> + use<M, DB, K>
    where
        M: for<'r> FromRow<'r, DB::Row> + 'static,
    {
        self.lazy_by_id_as(size, &key_name(key), true, self.page_loader(M::__reader::<DB>()))
    }
}

/// The unqualified name of a key column, for paging by it.
fn key_name<DB: Backend, K: ColumnOf<DB, i64>>(key: K) -> String {
    match key.column_of().0 {
        ast::Expr::Column(column) => column.name.into_owned(),
        _ => String::new(),
    }
}
