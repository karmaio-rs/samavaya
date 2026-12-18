//! Newtypes: structs that wrap one value and are stored as it (decision 0018).

use super::typed::{Column, JsonColumn, TextColumn};

/// A struct that wraps one value and is stored as that value: what
/// [`#[derive(Newtype)]`](derive@crate::db::Newtype) implements.
///
/// ```rust,ignore
/// #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, db::Newtype)]
/// pub struct UserId(i64);
///
/// #[derive(Clone, Debug, PartialEq, db::Newtype)]
/// pub struct Email(String);
///
/// #[model]
/// pub struct User {
///     pub id: UserId,
///     pub email: Email,
/// }
///
/// let user = User::find(UserId(1)).await?;
/// let gmail = User::query().filter(User::email.ends_with("@gmail.com")).get().await?;
/// let low = User::query().filter(User::id.inner().lt(100)).get().await?;
/// ```
///
/// The newtype binds and decodes as the value it wraps on every backend, and takes every
/// capability that value has:
///
/// - It compares only with itself, a reference to itself, or a column of its type, so a
///   `PostId` can't be compared with a `UserId` column. [`Column::inner`] views the column as
///   the wrapped type, for comparing with raw values.
/// - Text conditions (`like`, `starts_with`) and text functions apply when it wraps text.
/// - Arithmetic and sums apply when it wraps a number. Arithmetic keeps the newtype (`Votes`);
///   a sum is the wrapped type's widened sum (`Option<i64>`). `update!`'s `+=` needs `Add` on
///   the newtype, since it also changes the model in memory.
/// - Date parts apply when it wraps a date or time, and JSON paths when it wraps JSON.
/// - It is a model key when the wrapped type is one ([`ModelKey`](crate::model::ModelKey)),
///   generated the same way: an integer newtype key comes from the database, a `Uuid` one is
///   generated.
/// - On Postgres, `Vec`s of it are arrays when the wrapped type has an array type.
///
/// The derive takes a struct with one field, tuple or named, and isn't generic.
///
/// A newtype column compares with its own type, or through `inner()` with the wrapped one:
///
/// ```
/// # use samavaya::db::{self, Builder};
/// # use samavaya::model::model;
/// # #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, db::Newtype)] #[cfg_attr(feature = "serde", derive(serde::Serialize))] pub struct UserId(i64);
/// # #[model] pub struct User { pub id: UserId, pub name: String }
/// let query: Builder<User> = User::query().filter(User::id.eq(UserId(5)) | User::id.inner().gt(100));
/// ```
///
/// but not with the wrapped type directly, nor with another newtype:
///
/// ```compile_fail
/// # use samavaya::db::{self, Builder};
/// # use samavaya::model::model;
/// # #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, db::Newtype)] #[cfg_attr(feature = "serde", derive(serde::Serialize))] pub struct UserId(i64);
/// # #[model] pub struct User { pub id: UserId, pub name: String }
/// let query: Builder<User> = User::query().filter(User::id.eq(5));
/// ```
///
/// ```compile_fail
/// # use samavaya::db::{self, Builder};
/// # use samavaya::model::model;
/// # #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, db::Newtype)] #[cfg_attr(feature = "serde", derive(serde::Serialize))] pub struct UserId(i64);
/// # #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, db::Newtype)] #[cfg_attr(feature = "serde", derive(serde::Serialize))] pub struct PostId(i64);
/// # #[model] pub struct User { pub id: UserId, pub name: String }
/// let query: Builder<User> = User::query().filter(User::id.eq(PostId(5)));
/// ```
///
/// Capabilities follow the wrapped type: a number newtype has no text conditions, and a text one
/// no sum:
///
/// ```compile_fail
/// # use samavaya::db::{self, Builder};
/// # use samavaya::model::model;
/// # #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, db::Newtype)] #[cfg_attr(feature = "serde", derive(serde::Serialize))] pub struct UserId(i64);
/// # #[model] pub struct User { pub id: UserId, pub name: String }
/// let query: Builder<User> = User::query().filter(User::id.like("1%"));
/// ```
///
/// ```compile_fail
/// # use samavaya::db::{self, Builder};
/// # use samavaya::model::model;
/// # #[derive(Clone, Debug, PartialEq, db::Newtype)] #[cfg_attr(feature = "serde", derive(serde::Serialize))] pub struct Email(String);
/// # #[model] pub struct User { pub id: i64, pub email: Email }
/// async fn example() -> samavaya::Result<Option<i64>> {
///     User::query().sum(User::email).await
/// }
/// ```
///
/// A key is generated the way the wrapped type's is, so a create must set a newtype over
/// `String`:
///
/// ```compile_fail
/// # use samavaya::db;
/// # use samavaya::model::{create, model};
/// # #[derive(Clone, Debug, PartialEq, Eq, Hash, db::Newtype)] #[cfg_attr(feature = "serde", derive(serde::Serialize))] pub struct Slug(String);
/// # #[model] pub struct Tag { pub id: Slug, pub name: String }
/// async fn example() -> samavaya::Result<Tag> {
///     create!(Tag { name: "Rust" }).await
/// }
/// ```
///
/// ```compile_fail
/// # use samavaya::db;
/// #[derive(db::Newtype)]
/// pub struct Range(i64, i64);
/// ```
pub trait Newtype: Sized {
    /// The wrapped type.
    type Inner;

    /// Wraps `inner`.
    fn from_inner(inner: Self::Inner) -> Self;

    /// The wrapped value.
    fn into_inner(self) -> Self::Inner;

    /// A reference to the wrapped value.
    fn inner(&self) -> &Self::Inner;
}

impl<M, T: Newtype> Column<M, T> {
    /// The column typed as the wrapped value, for comparing with raw values:
    /// `User::id.inner().lt(100)` for a `UserId(i64)` column.
    pub const fn inner(self) -> Column<M, T::Inner> {
        Column::new(self.table(), self.name())
    }
}

impl<M, T: Newtype> Column<M, Option<T>> {
    /// The column typed as an `Option` of the wrapped value, for comparing with raw values.
    pub const fn inner(self) -> Column<M, Option<T::Inner>> {
        Column::new(self.table(), self.name())
    }
}

#[diagnostic::do_not_recommend]
impl<T: Newtype> TextColumn for T where T::Inner: TextColumn {}

#[diagnostic::do_not_recommend]
impl<T: Newtype> TextColumn for Option<T> where T::Inner: TextColumn {}

#[diagnostic::do_not_recommend]
impl<T: Newtype> JsonColumn for T where T::Inner: JsonColumn {}

/// Implements `PgHasArrayType` for a newtype whose wrapped type has an array type, when
/// samavaya is built with Postgres. Not public API.
#[cfg(feature = "postgres")]
#[doc(hidden)]
#[macro_export]
macro_rules! __samavaya_pg_array {
    ($name:ty, $inner:ty) => {
        // The higher-ranked bound leaves the impl out, rather than failing to compile, when the
        // wrapped type has no array type.
        impl $crate::driver::postgres::PgHasArrayType for $name
        where
            for<'__samavaya> $inner: $crate::driver::postgres::PgHasArrayType,
        {
            fn array_type_info() -> $crate::driver::postgres::PgTypeInfo {
                <$inner as $crate::driver::postgres::PgHasArrayType>::array_type_info()
            }

            fn array_compatible(ty: &$crate::driver::postgres::PgTypeInfo) -> bool {
                <$inner as $crate::driver::postgres::PgHasArrayType>::array_compatible(ty)
            }
        }
    };
}

/// Postgres isn't built, so there's no array type to implement. Not public API.
#[cfg(not(feature = "postgres"))]
#[doc(hidden)]
#[macro_export]
macro_rules! __samavaya_pg_array {
    ($name:ty, $inner:ty) => {};
}
