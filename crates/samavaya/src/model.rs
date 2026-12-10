//! Models: plain structs with `#[model]` (decisions 0010 and 0011).
//!
//! ```rust,ignore
//! use samavaya::model::{create, model, update};
//!
//! #[model]
//! pub struct Post {
//!     pub id: i64,
//!     pub title: String,
//!     #[samavaya(db_default)]
//!     pub views: i64,
//!     pub published_at: Option<DateTime<Utc>>,
//!     pub created_at: DateTime<Utc>,
//!     pub updated_at: DateTime<Utc>,
//! }
//!
//! let mut post = create!(Post { title: "Hello" }).await?;
//! update!(post { title: "Hello again", views += 1 }).await?;
//! let popular = Post::query().filter(Post::views.gt(100)).get().await?;
//! post.delete().await?;
//! ```
//!
//! `#[model]` keeps the struct as written, adds `Clone`, `Debug` and `PartialEq`, and generates:
//!
//! - a typed [`Column`](crate::db::Column) per field (`Post::title`) and decoding from rows;
//! - `query()`, `all()`, `find(key)`, `find_or_fail(key)`, `find_many(keys)`, `first_where(..)`,
//!   `destroy(keys)` and `create()`;
//! - on a model: `update()`, `delete()`, `delete_quietly()`, `fresh()`, `refresh()`, `key()`,
//!   `increment(column, n)` and `decrement(column, n)`.
//!
//! By convention the table is the snake_case plural of the struct's name
//! (`BlogPost` is `blog_posts`), the key is `id`, columns are the field names, and the
//! connection is the default. `#[model(table = "..", connection = "..")]` and the field
//! attributes `#[samavaya(key)]` and `#[samavaya(rename = "..")]` change them.
//! `#[samavaya(db_default)]` marks a column with a database default, which `create!` may omit.
//! Fields named `created_at` and `updated_at` are managed timestamps.
//!
//! # Writes
//!
//! [`create!`] inserts a model and returns it as stored, with its key, timestamps and database
//! defaults. Leaving out a required column (not an `Option`, no database default, not a
//! generated key or managed timestamp) is a compile error, unless the fields end with `..` or
//! fill from a struct (`..input`), which checks at run time instead.
//!
//! [`update!`] changes a model and writes only the columns that changed, plus `updated_at`;
//! `field += n` and `field -= n` write `col = col + n`. If nothing changed, nothing runs. On a
//! query it updates every matching row in one statement, without hooks or events.
//!
//! Leaving out a required field fails to compile:
//!
//! ```compile_fail
//! # use samavaya::model::{create, model};
//! #[model]
//! pub struct Post { pub id: i64, pub title: String }
//!
//! async fn example() -> samavaya::Result<Post> {
//!     create!(Post {}).await
//! }
//! ```
//!
//! ```
//! # use samavaya::model::{create, model};
//! # #[model]
//! # pub struct Post { pub id: i64, pub title: String }
//! async fn example() -> samavaya::Result<Post> {
//!     create!(Post { title: "Hello" }).await
//! }
//! ```
//!
//! as does writing a value of the wrong type, or a field the model doesn't have:
//!
//! ```compile_fail
//! # use samavaya::model::{model, update};
//! # #[model]
//! # pub struct Post { pub id: i64, pub title: String }
//! async fn example(mut post: Post) -> samavaya::Result<()> {
//!     update!(post { title: 5 }).await
//! }
//! ```
//!
//! ```compile_fail
//! # use samavaya::model::{model, update};
//! # #[model]
//! # pub struct Post { pub id: i64, pub title: String }
//! async fn example(mut post: Post) -> samavaya::Result<()> {
//!     update!(post { titel: "typo" }).await
//! }
//! ```
//!
//! There is no `save()`: models hold no original values. Bulk writes on queries (`insert`,
//! `upsert`, `update`, `delete`) skip hooks and events.
//!
//! # Relations
//!
//! A relation is a field whose type names its kind: [`BelongsTo`], [`HasOne`], [`HasMany`] or
//! [`BelongsToMany`]. Keys follow from the names (`user` reads `user_id`; a user's `posts` are
//! the posts whose `user_id` is its key), and `#[samavaya(..)]` changes them or adds a `filter`
//! or a one-of-many choice:
//!
//! ```rust,ignore
//! #[model]
//! pub struct User {
//!     pub id: i64,
//!     pub name: String,
//!
//!     pub posts: HasMany<Post>,
//!     #[samavaya(latest_of_many)]
//!     pub latest_post: HasOne<Option<Post>>,
//!     #[samavaya(filter = Post::published.eq(true))]
//!     pub published_posts: HasMany<Post>,
//!     pub roles: BelongsToMany<Role, RoleUser>,
//! }
//!
//! let users = User::query()
//!     .with((User::posts.with(Post::comments), User::latest_post))
//!     .with_count(User::roles)
//!     .has_where(User::posts, Post::votes.gt(10))
//!     .get()
//!     .await?;
//! let drafts = user.posts().filter(Post::published.eq(false)).get().await?;
//! let post = create!(user.posts() { title: "Hello", published: false }).await?;
//! user.roles().sync(&role_ids).await?;
//! ```
//!
//! Relations are never loaded lazily: [`with`](crate::db::Builder::with) eager-loads them
//! (one-to-one relations through a join, the others with one query each) and [`Load`] loads them
//! into models already fetched. Reading an unloaded relation panics with the call that loads
//! it. The relation's method, `user.posts()`, is its query; the method itself, `User::posts`,
//! names the relation everywhere else, and the compiler checks it belongs to the model:
//!
//! ```compile_fail
//! # use samavaya::model::{HasMany, model};
//! # #[model] pub struct User { pub id: i64, pub posts: HasMany<Post> }
//! # #[model] pub struct Post { pub id: i64, pub user_id: i64, pub comments: HasMany<Comment> }
//! # #[model] pub struct Comment { pub id: i64, pub post_id: i64 }
//! let query = User::query().with(Post::comments);
//! ```
//!
//! ```
//! # use samavaya::model::{HasMany, Relation, model};
//! # #[model] pub struct User { pub id: i64, pub posts: HasMany<Post> }
//! # #[model] pub struct Post { pub id: i64, pub user_id: i64, pub comments: HasMany<Comment> }
//! # #[model] pub struct Comment { pub id: i64, pub post_id: i64 }
//! let query = User::query().with(User::posts.with(Post::comments));
//! ```
//!
//! A foreign key's type must match the key it refers to:
//!
//! ```compile_fail
//! # use samavaya::model::{BelongsTo, model};
//! #[model]
//! pub struct Post { pub id: i64, pub user_id: String, pub user: BelongsTo<User> }
//! #[model]
//! pub struct User { pub id: i64 }
//! ```
//!
//! # Hooks and events
//!
//! `#[model(hooks)]` lets a model implement [`Hooks`], which run inside each single-model write
//! and may change or reject it. Each write then reports a [`Created`], [`Updated`] or
//! [`Deleted`] event to the [`EventSink`] the application installs, such as kavi's event bus.

mod events;
mod many_to_many;
mod relation;
mod write;

use std::any::{Any, TypeId};
use std::fmt;
use std::hash::Hash;
use std::sync::Arc;

use samavaya_db::Database;

pub use events::{Created, Deleted, Event, EventKind, EventSink, Updated, set_event_sink, without_events};
pub use many_to_many::{AttachItem, AttachItems, ManyToMany, SyncChanges};
pub use relation::{
    BelongsTo, BelongsToMany, Eager, Extreme, HasMany, HasOne, IntoCount, IntoEager, IntoRelation, JoinItem, Joined,
    Load, ParentValue, Relation, RelationCount, RelationQuery, Scalar,
};
pub use samavaya_macros::{Fill, create, model, update};
pub use write::{Changes, CreateBuilder, Draft, FieldValue, Fill, Setter, UpdateBuilder, Updater};

use crate::backend::Backend;
use crate::db::{Builder, Column, Record};
use crate::error::{Error, Result};
use crate::query::On;
use crate::query::{Expr, IntoExpr, Operand, OperandList};
use crate::sql::ast;

/// A model: what `#[model]` implements. Use the generated associated functions rather than this
/// trait's hidden methods.
pub trait Model: Record + Clone + PartialEq + fmt::Debug + Sized + 'static {
    /// The backend: [`Any`](samavaya_db::any::Any) unless the model declares one with
    /// `#[model(db = Postgres)]`.
    type Db: Backend;

    /// The key's type.
    type Key: Clone + fmt::Debug + Eq + Hash + IntoExpr<Self::Db> + 'static;

    /// The struct of the model's columns, for macros.
    #[doc(hidden)]
    type Columns: 'static;

    /// The struct's name, for errors.
    const NAME: &'static str;

    /// The table.
    const TABLE: &'static str;

    /// The key column.
    const KEY: &'static str;

    /// The connection, if the model names one.
    const CONNECTION: Option<&'static str>;

    /// The model's key.
    fn key(&self) -> Self::Key;

    #[doc(hidden)]
    fn __columns() -> &'static Self::Columns;

    /// The columns, in field order.
    #[doc(hidden)]
    const __COLUMNS: &'static [&'static str];

    #[doc(hidden)]
    fn __from_row(row: &<Self::Db as Database>::Row) -> std::result::Result<Self, samavaya_db::Error>;

    /// Decodes the model from the columns named `prefix` followed by its column names, as a
    /// joined relation is read.
    #[doc(hidden)]
    fn __from_prefixed(
        row: &<Self::Db as Database>::Row,
        prefix: &str,
    ) -> std::result::Result<Self, samavaya_db::Error>;

    /// The relation whose method has the type `id`, as a `&'static dyn AnyRelation<Self, N>`.
    #[doc(hidden)]
    fn __relation(id: TypeId) -> Option<&'static dyn Any> {
        let _ = id;
        None
    }

    /// The fields `create!` must set, as `(field, column)`.
    #[doc(hidden)]
    fn __required() -> &'static [(&'static str, &'static str)];

    #[doc(hidden)]
    fn __field(&self, column: &str) -> Option<&dyn Any>;

    #[doc(hidden)]
    fn __field_mut(&mut self, column: &str) -> Option<&mut dyn Any>;

    /// The field of `column` as a bound value.
    #[doc(hidden)]
    fn __expr(&self, column: &str) -> Option<Expr<Self::Db>>;

    /// The columns whose fields differ from `before`'s.
    #[doc(hidden)]
    fn __changed(&self, before: &Self) -> Vec<&'static str>;

    /// Sets the managed timestamps a draft leaves out, and generates a key it needs.
    #[doc(hidden)]
    fn __prepare(draft: &mut Draft<Self>);

    /// Sets `updated_at` to now, if the model has it.
    #[doc(hidden)]
    fn __touch(&mut self);

    /// `updated_at` and the current time, for bulk updates.
    #[doc(hidden)]
    fn __touch_value() -> Option<(&'static str, Expr<Self::Db>)>;
}

/// Model hooks, which run inside single-model writes and may change or reject them. Each is a
/// no-op unless the model implements it; declare the model with `#[model(hooks)]` to write your
/// own `impl Hooks`.
#[allow(async_fn_in_trait, reason = "futures are not `Send` on karmaio")]
pub trait Hooks: Model {
    /// Before an insert, with the columns about to be written.
    async fn creating(draft: &mut Draft<Self>) -> Result<()> {
        let _ = draft;
        Ok(())
    }

    /// Before an update, with the changes applied to the model. Changes the hook makes are
    /// written too.
    async fn updating(&mut self, changes: &Changes<Self>) -> Result<()> {
        let _ = changes;
        Ok(())
    }

    /// Before a delete.
    async fn deleting(&self) -> Result<()> {
        Ok(())
    }
}

/// A value that can be a managed timestamp (`created_at`, `updated_at`): set to the current
/// time, truncated to microseconds, as the databases store it.
pub trait Timestamp: Sized {
    /// The current time.
    fn now() -> Self;
}

impl<T: Timestamp> Timestamp for Option<T> {
    fn now() -> Self {
        Some(T::now())
    }
}

#[cfg(feature = "chrono")]
mod chrono_timestamps {
    use samavaya_db::types::chrono::{DateTime, Local, NaiveDateTime, Utc};

    use super::Timestamp;

    fn micros(now: DateTime<Utc>) -> DateTime<Utc> {
        DateTime::from_timestamp_micros(now.timestamp_micros()).unwrap_or(now)
    }

    impl Timestamp for DateTime<Utc> {
        fn now() -> Self {
            micros(Utc::now())
        }
    }

    impl Timestamp for DateTime<Local> {
        fn now() -> Self {
            micros(Utc::now()).with_timezone(&Local)
        }
    }

    impl Timestamp for NaiveDateTime {
        fn now() -> Self {
            micros(Utc::now()).naive_utc()
        }
    }
}

#[cfg(feature = "time")]
mod time_timestamps {
    use samavaya_db::types::time::{OffsetDateTime, PrimitiveDateTime};

    use super::Timestamp;

    fn micros(now: OffsetDateTime) -> OffsetDateTime {
        now.replace_nanosecond(now.nanosecond() / 1000 * 1000).unwrap_or(now)
    }

    impl Timestamp for OffsetDateTime {
        fn now() -> Self {
            micros(OffsetDateTime::now_utc())
        }
    }

    impl Timestamp for PrimitiveDateTime {
        fn now() -> Self {
            let now = micros(OffsetDateTime::now_utc());
            PrimitiveDateTime::new(now.date(), now.time())
        }
    }
}

/// Where a model's queries and writes run.
pub(crate) fn target<M: Model>() -> On<M::Db> {
    match M::CONNECTION {
        Some(name) => On::Named(Arc::from(name)),
        None => On::Default,
    }
}

/// The connection `M`'s writes run on, for transactions of several writes.
pub(crate) fn connection_of<M: Model>() -> Result<crate::db::Connection> {
    match M::CONNECTION {
        Some(name) => crate::db::connection(name),
        None => crate::db::default_connection(),
    }
}

/// A query on `M`'s table, selecting its columns.
pub fn query<M: Model>() -> Builder<M, M::Db> {
    let mut query = Builder::from_source(ast::Source::Table(ast::Table::new(M::TABLE)), target::<M>());
    query.select.columns = vec![ast::Selection {
        expr: ast::Expr::All(Some(M::TABLE.into())),
        alias: None,
    }];
    query
}

/// The models a query returns, with the relations it loads.
async fn models<M: Model>(query: &Builder<M, M::Db>) -> Result<Vec<M>> {
    relation::get_models(query).await
}

/// The first model a query returns.
async fn first_model<M: Model>(query: Builder<M, M::Db>) -> Result<Option<M>> {
    Ok(models(&query.limit(1)).await?.into_iter().next())
}

fn key_column<M: Model>() -> Column<M, M::Key> {
    Column::new(M::TABLE, M::KEY)
}

/// Every row of `M`'s table.
///
/// # Errors
///
/// Returns an error if the query fails or a row doesn't decode.
pub async fn all<M: Model>() -> Result<Vec<M>> {
    models(&query::<M>()).await
}

/// The model with key `key`, if any.
///
/// # Errors
///
/// Returns an error if the query fails or the row doesn't decode.
pub async fn find<M: Model>(key: impl Operand<M::Key, M::Db>) -> Result<Option<M>> {
    first_model(query::<M>().filter(key_column::<M>().eq(key))).await
}

/// The model with key `key`.
///
/// # Errors
///
/// Returns [`Error::ModelNotFound`] if there is none, or an error if the query fails.
pub async fn find_or_fail<M: Model>(key: M::Key) -> Result<M> {
    match find::<M>(key.clone()).await? {
        Some(model) => Ok(model),
        None => Err(not_found::<M>(Some(&key))),
    }
}

/// The models with these keys, in key order.
///
/// # Errors
///
/// Returns an error if the query fails or a row doesn't decode.
pub async fn find_many<M: Model>(keys: impl OperandList<M::Key, M::Db>) -> Result<Vec<M>> {
    models(
        &query::<M>()
            .filter(key_column::<M>().is_in(keys))
            .order_by(key_column::<M>()),
    )
    .await
}

/// Deletes the models with these keys, loading each first so their hooks and events run, and
/// returns how many were deleted.
///
/// # Errors
///
/// Returns an error if a query or hook fails.
pub async fn destroy<M: Model + Hooks>(keys: impl OperandList<M::Key, M::Db>) -> Result<u64> {
    let mut deleted = 0;
    for model in find_many::<M>(keys).await? {
        delete(model, false).await?;
        deleted += 1;
    }
    Ok(deleted)
}

fn not_found<M: Model>(key: Option<&M::Key>) -> Error {
    Error::ModelNotFound {
        model: M::NAME,
        key: key.map(|key| format!("{key:?}")),
    }
}

/// The condition that selects `model`'s row.
fn key_of<M: Model>(model: &M) -> crate::db::Condition<M::Db> {
    key_column::<M>().eq(model.key())
}

/// Deletes `model`, running its `deleting` hook, and reports `Deleted` unless `quiet`.
async fn delete<M: Model + Hooks>(model: M, quiet: bool) -> Result<()> {
    model.deleting().await?;
    query::<M>().filter(key_of(&model)).delete().await?;
    if !quiet {
        events::deleted(model);
    }
    Ok(())
}

/// What the generated model methods call. Not public API.
#[doc(hidden)]
pub mod __private {
    pub use super::relation::{
        AnyRelation, Definition, ForeignKey, Kind, OfMany, Parent, Pivot, Present, Related, Slot, key_of, reader,
        relation_for, type_id_of,
    };
    pub use super::write::{DraftValue, Field, IntoCreate, Updatable};

    use super::*;

    /// Deletes `model`, running its hook and reporting `Deleted` unless `quiet`.
    pub async fn delete<M: Model + Hooks>(model: M, quiet: bool) -> Result<()> {
        super::delete(model, quiet).await
    }

    /// Reloads `model` from the database.
    pub async fn fresh<M: Model>(model: &M) -> Result<Option<M>> {
        find::<M>(model.key()).await
    }

    /// Replaces `model` with its row from the database.
    pub async fn refresh<M: Model>(model: &mut M) -> Result<()> {
        match fresh(model).await? {
            Some(fresh) => {
                *model = fresh;
                Ok(())
            }
            None => Err(not_found::<M>(Some(&model.key()))),
        }
    }

    /// A version 7 UUID, for a `Uuid` key `create!` leaves out.
    #[cfg(feature = "uuid")]
    pub fn new_uuid() -> samavaya_db::types::Uuid {
        uuid::Uuid::now_v7()
    }

    /// The value of a field as a draft value.
    pub fn draft_value<DB: Backend, T: IntoExpr<DB> + Clone + 'static>(value: T) -> Box<dyn DraftValue<DB>> {
        Box::new(value)
    }

    const fn str_eq(a: &str, b: &str) -> bool {
        let (a, b) = (a.as_bytes(), b.as_bytes());
        if a.len() != b.len() {
            return false;
        }
        let mut i = 0;
        while i < a.len() {
            if a[i] != b[i] {
                return false;
            }
            i += 1;
        }
        true
    }

    /// Whether `required` is among `given`, for `create!`'s compile-time check of each required
    /// field.
    pub const fn has(given: &[&str], required: &str) -> bool {
        let mut j = 0;
        while j < given.len() {
            if str_eq(required, given[j]) {
                return true;
            }
            j += 1;
        }
        false
    }
}

// Model queries.

impl<M: Model> Builder<M, M::Db> {
    /// The first matching model.
    ///
    /// # Errors
    ///
    /// Returns [`Error::ModelNotFound`] if none matches, or an error if the query fails.
    pub async fn first_or_fail(&self) -> Result<M> {
        first_model(self.clone()).await?.ok_or_else(|| not_found::<M>(None))
    }

    /// The matching model with key `key`, if any.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or the row doesn't decode.
    pub async fn find_key(&self, key: impl Operand<M::Key, M::Db>) -> Result<Option<M>> {
        first_model(self.clone().filter(key_column::<M>().eq(key))).await
    }

    /// The first matching model, or `create` inserted when none matches. Two queries: run it in
    /// a transaction to make it atomic.
    ///
    /// ```rust,ignore
    /// let user = User::query()
    ///     .filter(User::email.eq(email))
    ///     .first_or_create(create!(User { email, name }))
    ///     .await?;
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if a query or hook fails.
    pub async fn first_or_create(&self, create: CreateBuilder<M>) -> Result<M>
    where
        M: Hooks,
    {
        match first_model(self.clone()).await? {
            Some(model) => Ok(model),
            None => create.run().await,
        }
    }

    /// Updates the first matching model with `create`'s values, or inserts `create` when none
    /// matches, and returns the model.
    ///
    /// # Errors
    ///
    /// Returns an error if a query or hook fails.
    pub async fn update_or_create(&self, create: CreateBuilder<M>) -> Result<M>
    where
        M: Hooks,
    {
        match first_model(self.clone()).await? {
            Some(mut model) => {
                create.into_update(&mut model).run().await?;
                Ok(model)
            }
            None => create.run().await,
        }
    }
}

/// The keys of models, in order: `users.keys()`.
pub trait Keys<M: Model> {
    /// The models' keys.
    fn keys(&self) -> Vec<M::Key>;
}

impl<M: Model> Keys<M> for [M] {
    fn keys(&self) -> Vec<M::Key> {
        self.iter().map(Model::key).collect()
    }
}

impl<M: Model> Keys<M> for Vec<M> {
    fn keys(&self) -> Vec<M::Key> {
        self.as_slice().keys()
    }
}
