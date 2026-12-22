//! Models: plain structs with `#[model]`.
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
//!     pub published_at: Option<Timestamp>,
//!     pub created_at: Timestamp,
//!     pub updated_at: Timestamp,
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
//! - a typed [`Column`] per field (`Post::title`) and decoding from rows;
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
//! The key's type says where a new row's key comes from ([`ModelKey`]): the database assigns an
//! integer key, a `Uuid` key is generated (version 7) when a create leaves it out, and a create
//! must set a `String` key. A [`Newtype`](crate::db::Newtype) over one of these, such as
//! `struct UserId(i64)`, is a key of the same kind.
//!
//! The struct attribute takes, comma-separated: `table = ".."`, `connection = ".."`,
//! `db = Postgres` (a backend for the model's queries instead of `Any`), `hooks` (the model
//! implements [`Hooks`]), `soft_deletes` (see below), `morph = ".."` (its name in polymorphic
//! relations) and `crate = ".."` (when samavaya is re-exported under another path).
//!
//! The generated functions take their names from the model's API, so no field may be called
//! `query`, `all`, `find`, `find_or_fail`, `find_many`, `first_where`, `destroy`, `create`,
//! `update`, `delete`, `delete_quietly`, `fresh`, `refresh`, `increment`, `decrement`, `key` or
//! `replicate`, nor, on a soft-deleting model, `trashed`, `restore`, `restore_quietly`,
//! `force_delete` or `force_delete_quietly`. Name such a field otherwise and keep its column
//! with `#[samavaya(rename = "..")]`.
//!
//! # Writes
//!
//! [`create!`] inserts a model and returns it as stored, with its key, timestamps and database
//! defaults. Leaving out a required column (not an `Option`, no database default, not a
//! generated key or managed timestamp) is a compile error, unless the fields end with `..` or
//! fill from a struct (`..input`), which checks at run time instead. Fields named beside `..input`
//! win over the struct's.
//!
//! `model.replicate()` fills a create with a copy of a model's columns but its key and
//! timestamps: `create!(Address { kind: "billing", ..shipping.replicate() })`. See [`Replica`].
//!
//! `create!([Post { title: "One" }, Post { title: "Two" }])` creates several models of one type
//! in one transaction and returns them in order; a relation's `create_many` does the same
//! through the relation. See [`CreateMany`].
//!
//! A struct literal in a relation field creates the related model too, all in one transaction:
//! `belongs_to` and `MorphTo` parents before the model, and `has_one`, `has_many`, polymorphic
//! and many-to-many children (one, or a list) after it. The model comes back with those
//! relations loaded, and a nested model's required columns are checked when it is inserted,
//! since the relation sets its foreign key.
//!
//! ```rust,ignore
//! let post = create!(Post {
//!     title: "Hello",
//!     user: User { name: "Abigail" },
//!     comments: [Comment { body: "First" }, Comment { body: "Second" }],
//! })
//! .await?;
//! ```
//!
//! A parent can also be a create made elsewhere, so code can choose it. Unlike a struct literal's,
//! its required columns are checked at compile time:
//!
//! ```rust,ignore
//! let author = match name {
//!     Some(name) => create!(User { name }),
//!     None => create!(User { name: "Guest" }).quietly(),
//! };
//! let post = create!(Post { title: "Hello", user: author }).await?;
//! ```
//!
//! Children can be a list of creates, for a number of them known only at run time. `..` tells
//! each create that the relation will set its foreign key:
//!
//! ```rust,ignore
//! let comments: Vec<_> = bodies.iter().map(|body| create!(Comment { body, .. })).collect();
//! let post = create!(Post { title: "Hello", comments }).await?;
//! ```
//!
//! A builder takes them with [`children`](CreateBuilder::children).
//!
//! An update creates no parents or children: it takes a `&` to a parent that exists, and
//! children are created through their relation, `create!(post.comments() { .. })`.
//!
//! A struct written to a column, such as an embedded field or a JSON value, is therefore
//! wrapped in parentheses, `address: (Address { .. })`; a bare struct literal there fails to
//! compile:
//!
//! ```compile_fail
//! # use samavaya::model::{create, model};
//! # #[derive(Clone, Debug, PartialEq, samavaya::db::Embed)] #[cfg_attr(feature = "serde", derive(serde::Serialize))]
//! # pub struct Address { pub city: String }
//! #[model]
//! pub struct Order { pub id: i64, #[samavaya(embed)] pub address: Address }
//!
//! async fn example() -> samavaya::Result<Order> {
//!     create!(Order { address: Address { city: "Paris".into() } }).await
//! }
//! ```
//!
//! ```
//! # use samavaya::model::{create, model};
//! # #[derive(Clone, Debug, PartialEq, samavaya::db::Embed)] #[cfg_attr(feature = "serde", derive(serde::Serialize))]
//! # pub struct Address { pub city: String }
//! # #[model]
//! # pub struct Order { pub id: i64, #[samavaya(embed)] pub address: Address }
//! async fn example() -> samavaya::Result<Order> {
//!     create!(Order { address: (Address { city: "Paris".into() }) }).await
//! }
//! ```
//!
//! as does a list in a `belongs_to` field:
//!
//! ```compile_fail
//! # use samavaya::model::{BelongsTo, create, model};
//! # #[model]
//! # pub struct User { pub id: i64, pub name: String }
//! #[model]
//! pub struct Post { pub id: i64, pub user_id: i64, pub user: BelongsTo<User> }
//!
//! async fn example() -> samavaya::Result<Post> {
//!     create!(Post { user: [User { name: "A".into() }] }).await
//! }
//! ```
//!
//! and a create of another model:
//!
//! ```compile_fail
//! # use samavaya::model::{BelongsTo, create, model};
//! # #[model] pub struct User { pub id: i64 }
//! # #[model] pub struct Tag { pub id: i64 }
//! # #[model] pub struct Post { pub id: i64, pub user_id: i64, pub user: BelongsTo<User> }
//! async fn example() -> samavaya::Result<Post> {
//!     create!(Post { user: create!(Tag {}) }).await
//! }
//! ```
//!
//! a list of creates of another model:
//!
//! ```compile_fail
//! # use samavaya::model::{HasMany, create, model};
//! # #[model] pub struct User { pub id: i64, pub posts: HasMany<Post> }
//! # #[model] pub struct Post { pub id: i64, pub user_id: i64 }
//! # #[model] pub struct Tag { pub id: i64 }
//! async fn example() -> samavaya::Result<User> {
//!     create!(User { posts: vec![create!(Tag {})] }).await
//! }
//! ```
//!
//! ```
//! # use samavaya::model::{HasMany, create, model};
//! # #[model] pub struct User { pub id: i64, pub posts: HasMany<Post> }
//! # #[model] pub struct Post { pub id: i64, pub user_id: i64 }
//! async fn example() -> samavaya::Result<User> {
//!     create!(User { posts: vec![create!(Post { .. })] }).await
//! }
//! ```
//!
//! children in an update:
//!
//! ```compile_fail
//! # use samavaya::model::{HasMany, create, model, update};
//! # #[model] pub struct User { pub id: i64, pub posts: HasMany<Post> }
//! # #[model] pub struct Post { pub id: i64, pub user_id: i64 }
//! async fn example(mut user: User) -> samavaya::Result<()> {
//!     update!(user { posts: vec![create!(Post { .. })] }).await
//! }
//! ```
//!
//! or a create in an update:
//!
//! ```compile_fail
//! # use samavaya::model::{BelongsTo, create, model, update};
//! # #[model] pub struct User { pub id: i64 }
//! # #[model] pub struct Post { pub id: i64, pub user_id: i64, pub user: BelongsTo<User> }
//! async fn example(mut post: Post) -> samavaya::Result<()> {
//!     update!(post { user: create!(User {}) }).await
//! }
//! ```
//!
//! ```
//! # use samavaya::model::{BelongsTo, create, model, update};
//! # #[model] pub struct User { pub id: i64 }
//! # #[model] pub struct Post { pub id: i64, pub user_id: i64, pub user: BelongsTo<User> }
//! async fn example() -> samavaya::Result<()> {
//!     let mut post = create!(Post { user: create!(User {}) }).await?;
//!     let user = create!(User {}).await?;
//!     update!(post { user: &user }).await
//! }
//! ```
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
//! Two more families build on these. Through relations, [`HasOneThrough`] and
//! [`HasManyThrough`], reach models two relations away and are read-only:
//! `#[samavaya(through(Project::environments, Environment::deployments))]`. Polymorphic
//! relations point at one of several models, listed by a `#[derive(Morph)]` enum: [`MorphTo`]
//! with a [`MorphType`] column on the child, [`MorphOne`] and [`MorphMany`] on the parents
//! (`#[samavaya(morph = Comment::commentable)]`), and [`MorphToMany`] and [`MorphedByMany`]
//! over a join row with a [`MorphKey`].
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
//! # Local scopes
//!
//! A scope is a plain function on the model: one that filters returns a
//! [`Condition`](crate::db::Condition) for `filter`, and one that orders, limits or eager-loads
//! takes and returns the query, for [`scope`](crate::db::Builder::scope):
//!
//! ```rust,ignore
//! impl Post {
//!     pub fn popular() -> Condition { Post::views.gt(100) }
//!     pub fn newest(query: Builder<Post>) -> Builder<Post> {
//!         query.order_by(Post::created_at.desc()).limit(10)
//!     }
//! }
//!
//! let posts = Post::query().filter(Post::popular()).scope(Post::newest).get().await?;
//! ```
//!
//! # Soft deletes
//!
//! `#[model(soft_deletes)]`, with a `deleted_at: Option<..>` timestamp field, makes deletes set
//! `deleted_at` instead of removing the row: `delete()`, `destroy(keys)` and a query's
//! `delete()`. The model's queries, its relations' queries, eager loads, aggregates and `has`
//! conditions then leave out the soft-deleted ("trashed") rows. [`SoftDeletes`] models also get:
//!
//! - on queries: `with_trashed()`, `only_trashed()`, `restore()` and `force_delete()`;
//! - on a model: `trashed()`, `restore()` and `force_delete()`, with `_quietly` variants;
//! - `#[samavaya(with_trashed)]` on a relation to them, which includes their trashed rows.
//!
//! Writes and reloads of a model already fetched (`update!`, `fresh`, `refresh`) find it even
//! when it is trashed. `deleting` runs before soft and force deletes, and `restoring` before a
//! restore; a force delete reports [`Deleted`] and then [`ForceDeleted`], and a restore reports
//! [`Restored`]. Soft deletes don't cascade to related models.
//!
//! ```rust,ignore
//! #[model(soft_deletes)]
//! pub struct Post {
//!     pub id: i64,
//!     pub title: String,
//!     pub deleted_at: Option<Timestamp>,
//! }
//!
//! post.delete().await?;
//! let trashed = Post::query().only_trashed().get().await?;
//! ```
//!
//! Only soft-deleting models have trashed rows to ask for. `with_trashed()` changes nothing on
//! another model's query, so code generic over models can call it, but the rest is refused:
//!
//! ```compile_fail
//! # use samavaya::model::model;
//! # #[model] pub struct Post { pub id: i64 }
//! let query = Post::query().only_trashed();
//! ```
//!
//! ```compile_fail
//! # use samavaya::model::{HasMany, model};
//! #[model]
//! pub struct User { pub id: i64, #[samavaya(with_trashed)] pub posts: HasMany<Post> }
//! #[model]
//! pub struct Post { pub id: i64, pub user_id: i64 }
//! ```
//!
//! and `soft_deletes` needs the `deleted_at` field:
//!
//! ```compile_fail
//! # use samavaya::model::model;
//! #[model(soft_deletes)]
//! pub struct Post { pub id: i64 }
//! ```
//!
//! # Serialization
//!
//! With the `serde` feature, every model derives `Serialize`, through samavaya's own serde so an
//! application needn't depend on it:
//!
//! ```rust,ignore
//! #[model]
//! #[serde(rename_all = "camelCase")]
//! pub struct User {
//!     pub id: i64,
//!     pub display_name: String,
//!     #[serde(skip)]
//!     pub password: PasswordHash,
//!
//!     pub blog_posts: HasMany<Post>,
//! }
//!
//! let users = User::query().with(User::blog_posts).with_count(User::blog_posts).get().await?;
//! // {"id": 1, "displayName": "Ann", "blogPosts": [{..}, {..}], "blogPostsCount": 2}
//! let json = serde_json::to_string(&users)?;
//! ```
//!
//! - Every column is included; `#[serde(..)]` attributes such as `skip`, `rename`, `rename_all`
//!   and `skip_serializing_if` apply. The column types must implement `Serialize`: derive it on
//!   your enum, JSON, embedded and newtype columns.
//! - A loaded relation appears under its field's name, and an unloaded one is left out. Its
//!   aggregates appear beside it when they were queried: `blog_posts_count`,
//!   `blog_posts_exists`, `blog_posts_sum_votes`, `blog_posts_max_published_at`. The model's
//!   `rename_all` renames them too, so a relation field can't take `#[serde(rename)]`.
//! - A model with its join row ([`Joined`]) has the join row under `join`; derive `Serialize`
//!   on the join row. A [`MorphTo`] serializes as its model, without a tag; a [`MorphType`] as
//!   its morph name, and a [`MorphKey`] as `{"type": .., "id": ..}`.
//! - A `PasswordHash` or `Encrypted` field fails to compile unless it's marked
//!   `#[serde(skip)]`, so secrets don't leave the server by accident.
//! - `#[model]` derives `Serialize` itself, so a model can't derive it as well.
//!   [`without_relations`](#method.without_relations), generated on every model, returns a copy
//!   with only the columns.
//! - Paginators serialize as page JSON without the URLs, which the framework adds.
//!
//! Models don't derive `Deserialize`.
//!
//! # Hooks and events
//!
//! `#[model(hooks)]` lets a model implement [`Hooks`], which run inside each single-model write
//! and may change or reject it. Each write then reports a [`Created`], [`Updated`],
//! [`Deleted`], [`ForceDeleted`] or [`Restored`] event to the [`EventSink`] the application
//! installs, such as kavi's event bus.
//!
//! # Factories
//!
//! With the `factory` feature, `#[factory(User)]` on a unit struct makes it the model's factory:
//! its `definition` gives every column a default, often from fake data, and `User::factory()`
//! creates models from it, with states, sequences, related models and recycled parents. See
//! `Factory` and `Faker`.

mod events;
#[cfg(feature = "factory")]
mod factory;
#[cfg(feature = "factory")]
mod faker;
mod many_to_many;
mod morph;
pub(crate) mod relation;
#[cfg(feature = "serde")]
mod serialize;
mod write;

use std::any::{Any, TypeId};
use std::fmt;
use std::hash::Hash;
use std::rc::Rc;
use std::sync::Arc;

use samavaya_db::Database;

#[doc(inline)]
pub use crate::__samavaya_joined as joined;
#[doc(inline)]
pub use crate::{__samavaya_create as create, __samavaya_update as update};
pub use events::{
    Created, Deleted, Event, EventKind, EventSink, ForceDeleted, Restored, Updated, set_event_sink, without_events,
};
#[cfg(feature = "factory")]
#[cfg_attr(docsrs, doc(cfg(feature = "factory")))]
pub use factory::{Factory, ForParent, IntoChildren, IntoModels, Many};
#[cfg(feature = "factory")]
#[cfg_attr(docsrs, doc(cfg(feature = "factory")))]
pub use faker::{FakeInteger, Faker, Unique};
pub use many_to_many::{AttachItem, AttachItems, JoinFill, JoinRowValues, JoinValues, ManyToMany, SyncChanges};
pub use morph::{
    Morph, MorphEager, MorphKey, MorphOf, MorphOfType, MorphQuery, MorphRelation, MorphTo, MorphType, MorphValue,
};
pub use relation::{
    AggregateValue, BelongsTo, BelongsToMany, Eager, Extreme, HasMany, HasManyThrough, HasOne, HasOneThrough,
    IntoCount, IntoEager, IntoExists, IntoRelation, JoinItem, Joined, Load, MorphMany, MorphOne, MorphToMany,
    MorphedByMany, ParentValue, Relation, RelationCount, RelationQuery, Scalar,
};
#[cfg(feature = "factory")]
#[cfg_attr(docsrs, doc(cfg(feature = "factory")))]
pub use samavaya_macros::factory;
pub use samavaya_macros::{Enum, Fill, Morph, model};
pub use write::{
    Changes, ColumnList, CreateBuilder, CreateMany, Draft, FieldValue, Fill, OptionalValue, Replica, Setter,
    UpdateBuilder, Updater,
};

use crate::backend::Backend;
use crate::db::{Builder, Column, Record};
use crate::error::{Error, Result};
use crate::query::On;
use crate::query::{Expr, IntoExpr, Operand, OperandList, Values};
use crate::sql::ast;

/// A model: what `#[model]` implements. Use the generated associated functions rather than this
/// trait's hidden methods.
///
/// A model decodes from its backend's rows, so code generic over `M: Model` can call a model
/// query's [`get`](Builder::get), [`first`](Builder::first) and [`sole`](Builder::sole) without
/// naming [`FromRow`](samavaya_db::FromRow) itself.
pub trait Model: Record + Clone + PartialEq + fmt::Debug + Sized + 'static
where
    Self: for<'r> samavaya_db::FromRow<'r, <<Self as Model>::Db as Database>::Row>,
{
    /// The backend: [`Any`](samavaya_db::any::Any) unless the model declares one with
    /// `#[model(db = Postgres)]`.
    type Db: Backend;

    /// The key's type.
    type Key: ModelKey + IntoExpr<Self::Db>;

    /// The struct of the model's columns, for macros.
    #[doc(hidden)]
    type Columns: 'static;

    /// The struct's name, for errors.
    const NAME: &'static str;

    /// The struct's name in snake_case: `blog_post` for `BlogPost`. Unlike [`MORPH`](Self::MORPH),
    /// `#[model]`'s arguments don't change it, so other code can name things after the model,
    /// such as a route parameter.
    const SNAKE_NAME: &'static str;

    /// The table.
    const TABLE: &'static str;

    /// The name a polymorphic relation's type column stores for this model: the snake_case
    /// struct name, or the one `#[model(morph = "..")]` gives.
    const MORPH: &'static str;

    /// The key column.
    const KEY: &'static str;

    /// The connection, if the model names one.
    const CONNECTION: Option<&'static str>;

    /// The model's key.
    fn key(&self) -> Self::Key;

    /// The key column, qualified by the table: `posts.id` for `Post`. For conditions on the
    /// key without naming its field, such as `Post::key_column().ne(id)`.
    #[inline]
    fn key_column() -> Column<Self, Self::Key> {
        Column::new(Self::TABLE, Self::KEY)
    }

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

    /// Fills the `belongs_to` or `MorphTo` field that `link` points back along with `parent`,
    /// after a nested create.
    #[doc(hidden)]
    fn __set_parent(&mut self, link: &__private::Link, parent: &dyn Any);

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

    /// Sets each column on `setter` but the key, the timestamps, the columns in `except` and
    /// those set already: a [`Replica`]'s fill.
    #[doc(hidden)]
    fn __replicate<S: Setter<Self>>(&self, setter: S, except: &[&'static str]) -> S;

    /// Sets `updated_at` to now, if the model has it.
    #[doc(hidden)]
    fn __touch(&mut self);

    /// `updated_at` and the current time, for bulk updates.
    #[doc(hidden)]
    fn __touch_value() -> Option<(&'static str, Expr<Self::Db>)>;

    /// The columns of the embedded field `field`, if it is one.
    #[doc(hidden)]
    fn __embedded(field: &str) -> Option<&'static [&'static str]> {
        let _ = field;
        None
    }

    /// The `deleted_at` column of a model declared with `#[model(soft_deletes)]`.
    #[doc(hidden)]
    const __DELETED_AT: Option<&'static str> = None;

    /// The current time as a `deleted_at` value, for bulk soft deletes.
    #[doc(hidden)]
    fn __deleted_value() -> Option<Expr<Self::Db>> {
        None
    }

    /// Sets `deleted_at` to now, or clears it.
    #[doc(hidden)]
    fn __set_deleted(&mut self, deleted: bool) {
        let _ = deleted;
    }
}

/// An enum stored as text: what `#[derive(Enum)]` implements, for an enum whose variants have no
/// fields. Each variant is stored under the name serde gives it, so a column holds what JSON
/// does: `#[serde(rename_all = "..")]`, `#[serde(rename = "..")]` and `#[serde(alias = "..")]`
/// are followed, without needing serde at run time.
///
/// ```rust,ignore
/// #[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Enum)]
/// #[serde(rename_all = "snake_case")]
/// pub enum Plan { Free, Pro }
///
/// #[model]
/// pub struct Customer { pub id: i64, pub plan: Plan }
///
/// let pro = Customer::query().filter(Customer::plan.eq(Plan::Pro)).get().await?;
/// ```
///
/// A variant with fields fails to compile; store such enums in a JSON column:
///
/// ```compile_fail
/// #[derive(samavaya::model::Enum)]
/// pub enum Shape { Circle(f64) }
/// ```
pub trait Enum: Sized + 'static {
    /// Each variant's stored name, in declaration order.
    const NAMES: &'static [&'static str];

    /// This variant's stored name.
    fn name(&self) -> &'static str;

    /// The variant stored as `name`, or one of its serde aliases.
    fn from_name(name: &str) -> Option<Self>;
}

/// A model declared with `#[model(soft_deletes)]`: deleting it sets its `deleted_at`, and its
/// queries leave out soft-deleted ("trashed") rows unless they ask for them with
/// [`with_trashed`](Builder::with_trashed) or [`only_trashed`](Builder::only_trashed).
pub trait SoftDeletes: Model {
    /// Whether the model is soft-deleted.
    fn trashed(&self) -> bool;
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

    /// Before a delete, soft or forced.
    async fn deleting(&self) -> Result<()> {
        Ok(())
    }

    /// Before a soft-deleted model is restored.
    async fn restoring(&self) -> Result<()> {
        Ok(())
    }
}

/// Where a create gets a new row's key when it doesn't set one: [`ModelKey::SOURCE`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeySource {
    /// The database assigns the key, such as an auto-incrementing integer.
    Database,
    /// The application generates it with [`ModelKey::generate`], such as a version 7 UUID.
    Generated,
    /// The create must set the key.
    Input,
}

/// A type that can be a model's key, and where a new row's key comes from.
///
/// The database assigns integer keys, a version 7 [`Uuid`](samavaya_db::types::Uuid) is
/// generated when a create leaves it out, and a create must set a `String` key. A
/// [`Newtype`](crate::db::Newtype) over one of these is a key of the same kind. `create!`
/// requires the key at compile time only when its source is [`KeySource::Input`] (and the key
/// has no `#[samavaya(db_default)]`).
///
/// Implement it for another key type, such as a ULID:
///
/// ```rust,ignore
/// impl ModelKey for Ulid {
///     const SOURCE: KeySource = KeySource::Generated;
///
///     fn generate() -> Option<Self> {
///         Some(Ulid::new())
///     }
/// }
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be a model key",
    label = "expected an integer, `Uuid` or `String` key",
    note = "a `Newtype` over one of these is a key too; implement `samavaya::model::ModelKey` for another key type"
)]
pub trait ModelKey: Clone + fmt::Debug + Eq + Hash + 'static {
    /// Where a create gets the key when it doesn't set one.
    const SOURCE: KeySource;

    /// A new key, for [`KeySource::Generated`] keys; `None` for the others.
    fn generate() -> Option<Self> {
        None
    }
}

macro_rules! database_keys {
    ($($ty:ty),*) => {$(
        impl ModelKey for $ty {
            const SOURCE: KeySource = KeySource::Database;
        }
    )*};
}

database_keys!(i8, i16, i32, i64, u8, u16, u32, u64);

impl ModelKey for String {
    const SOURCE: KeySource = KeySource::Input;
}

/// A newtype over a key type is a key of the same kind, wrapping the keys it generates.
#[diagnostic::do_not_recommend]
impl<T> ModelKey for T
where
    T: crate::db::Newtype + Clone + fmt::Debug + Eq + Hash + 'static,
    T::Inner: ModelKey,
{
    const SOURCE: KeySource = <T::Inner as ModelKey>::SOURCE;

    fn generate() -> Option<Self> {
        <T::Inner as ModelKey>::generate().map(T::from_inner)
    }
}

#[cfg(feature = "uuid")]
impl ModelKey for samavaya_db::types::Uuid {
    const SOURCE: KeySource = KeySource::Generated;

    fn generate() -> Option<Self> {
        Some(uuid::Uuid::now_v7())
    }
}

/// A value that can be a managed timestamp (`created_at`, `updated_at`, `deleted_at`): set to
/// the current time, cut to the fractional digits of seconds the model's connection keeps
/// ([`Pools::time_precision`](crate::db::Pools::time_precision)), as the database stores it.
pub trait Timestamp: Sized {
    /// The current time, cut to `digits` fractional digits of seconds, from 0 to 6.
    fn now_with_precision(digits: u8) -> Self;

    /// The current time, cut to microseconds.
    fn now() -> Self {
        Self::now_with_precision(6)
    }
}

impl<T: Timestamp> Timestamp for Option<T> {
    fn now_with_precision(digits: u8) -> Self {
        Some(T::now_with_precision(digits))
    }
}

#[cfg(feature = "jiff")]
mod jiff_timestamps {
    use samavaya_db::types::jiff::Timestamp as Instant;
    use samavaya_db::types::jiff::civil::DateTime;
    use samavaya_db::types::jiff::tz::Offset;

    use super::Timestamp;

    impl Timestamp for Instant {
        fn now_with_precision(digits: u8) -> Self {
            let now = Instant::now();
            let unit = 10_i128.pow(9 - u32::from(digits.min(6)));
            let nanos = now.as_nanosecond();
            Instant::from_nanosecond(nanos - nanos.rem_euclid(unit)).unwrap_or(now)
        }
    }

    /// The current date and time in UTC.
    impl Timestamp for DateTime {
        fn now_with_precision(digits: u8) -> Self {
            Offset::UTC.to_datetime(<Instant as Timestamp>::now_with_precision(digits))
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

/// A query on `M`'s table, selecting its columns. A soft-deleting model's query leaves out
/// trashed rows.
pub fn query<M: Model>() -> Builder<M, M::Db> {
    let mut query = with_trashed::<M>();
    if let Some(column) = M::__DELETED_AT {
        query.select.filter.push(trashed_filter(M::TABLE, column, false));
    }
    query
}

/// A query on `M`'s table that includes trashed rows, for writes and reloads of models already
/// fetched. Its deletes are still soft.
pub(crate) fn with_trashed<M: Model>() -> Builder<M, M::Db> {
    let mut query = Builder::from_source(ast::Source::Table(ast::Table::new(M::TABLE)), target::<M>());
    query.select.columns = vec![ast::Selection {
        expr: ast::Expr::All(Some(M::TABLE.into())),
        alias: None,
    }];
    if let Some(column) = M::__DELETED_AT {
        query.soft_delete = Some(Rc::new(move || {
            let mut values = Values::new();
            if let Some(now) = M::__deleted_value() {
                values = values.set(column, now);
            }
            if let Some((updated_at, now)) = M::__touch_value() {
                values = values.set(updated_at, now);
            }
            values
        }));
    }
    query
}

/// `table.column IS NULL`, or `IS NOT NULL` when `trashed`.
pub(crate) fn trashed_filter<V>(table: &'static str, column: &'static str, trashed: bool) -> ast::Condition<V> {
    ast::Condition::Null {
        expr: ast::Expr::Column(ast::ColumnRef::new(Some(table.into()), column)),
        negated: trashed,
    }
}

/// Removes `M`'s trashed filters from `filter`: the one that leaves out trashed rows, and also
/// the one that keeps only them when `only` is set.
pub(crate) fn remove_trashed_filter<M: Model, V>(filter: &mut Vec<ast::Condition<V>>, only: bool) {
    let Some(deleted_at) = M::__DELETED_AT else {
        return;
    };
    filter.retain(|condition| {
        !matches!(
            condition,
            ast::Condition::Null { expr: ast::Expr::Column(column), negated }
                if column.table.as_deref() == Some(M::TABLE)
                    && &*column.name == deleted_at
                    && (only || !*negated)
        )
    });
}

/// The models a query returns, with the relations it loads.
async fn models<M: Model>(query: &Builder<M, M::Db>) -> Result<Vec<M>> {
    relation::get_models(query).await
}

/// The first model a query returns.
async fn first_model<M: Model>(query: Builder<M, M::Db>) -> Result<Option<M>> {
    Ok(models(&query.limit(1)).await?.into_iter().next())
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
    first_model(query::<M>().filter(M::key_column().eq(key))).await
}

/// The model with key `key`.
///
/// # Errors
///
/// Returns [`Error::ModelNotFound`] if there is none, or an error if the query fails.
pub async fn find_or_fail<M: Model>(key: impl Operand<M::Key, M::Db> + fmt::Debug) -> Result<M> {
    let shown = format!("{key:?}");
    match find::<M>(key).await? {
        Some(model) => Ok(model),
        None => Err(Error::ModelNotFound {
            model: M::NAME,
            key: Some(shown),
        }),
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
            .filter(M::key_column().is_in(keys))
            .order_by(M::key_column()),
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
        delete(model).await?;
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
    M::key_column().eq(model.key())
}

/// Deletes `model`, or soft-deletes it, running its `deleting` hook, and reports `Deleted`.
async fn delete<M: Model + Hooks>(mut model: M) -> Result<()> {
    model.deleting().await?;
    if M::__DELETED_AT.is_some() {
        model.__set_deleted(true);
        model.__touch();
        write_deleted_at(&model).await?;
    } else {
        with_trashed::<M>().filter(key_of(&model)).delete().await?;
    }
    events::deleted(&model);
    Ok(())
}

/// Writes `model`'s `deleted_at` and `updated_at` to its row.
async fn write_deleted_at<M: Model>(model: &M) -> Result<()> {
    let mut values = Values::new();
    for column in M::__DELETED_AT
        .into_iter()
        .chain(M::__touch_value().map(|(column, _)| column))
    {
        if let Some(value) = model.__expr(column) {
            values = values.set(column, value);
        }
    }
    with_trashed::<M>().filter(key_of(model)).update(values).await.map(drop)
}

/// What the generated model methods call. Not public API.
#[doc(hidden)]
pub mod __private {
    /// A timestamp type a join row's `created_at` or `updated_at` field can have on `DB`. Named
    /// in `#[derive(Table)]`'s bounds, which mention the backend so a table whose fields aren't
    /// timestamps still compiles.
    pub trait StampValue<DB: crate::Backend>: super::Timestamp + crate::db::IntoExpr<DB> + Clone {}

    /// The fractional digits of seconds `M`'s connection keeps, for its managed timestamps.
    pub fn time_precision<M: super::Model>() -> u8 {
        super::target::<M>().time_precision()
    }

    /// The fractional digits of seconds the scope's default connection keeps, for join rows'
    /// timestamps.
    pub fn default_time_precision() -> u8 {
        crate::query::On::<samavaya_db::any::Any>::Default.time_precision()
    }

    impl<DB: crate::Backend, T: super::Timestamp + crate::db::IntoExpr<DB> + Clone> StampValue<DB> for T {}

    #[cfg(feature = "factory")]
    pub use super::factory::{ChildRows, HasQuery, Shared};
    pub use super::morph::{MorphDef, MorphParent, MorphSlot, MorphVisitor, NewMorphParent};
    pub use super::relation::RelationQuery;
    pub use super::relation::{
        AnyRelation, Definition, EagerMethod, ExistsMethod, ForeignKey, HasOneOrMany, Hop, Kind, Meta, MorphCondition,
        NewParent, NotHasOneOrMany, OfMany, Parent, Pivot, Present, Related, Slot, Through, ThroughHop, ThroughSpec,
        check_hop, key_of, reader, relation_for, through, type_id_of,
    };
    #[cfg(feature = "serde")]
    pub use super::serialize::{RelationKeys, SerdeRename, SerializeRelation};
    pub use super::write::{
        AssignMethod, Assigned, ChildQuery, Children, DraftValue, Field, IntoCreate, IntoCreates, Link, Nest,
        NestedModel, Updatable, UpdateField, UpdateMethod, nested, set_morph_parent, set_parent,
    };

    /// Whether `names` are distinct, for `#[derive(Morph)]`'s compile-time check.
    pub const fn distinct(names: &[&str]) -> bool {
        let mut i = 0;
        while i < names.len() {
            let mut j = i + 1;
            while j < names.len() {
                if str_eq(names[i], names[j]) {
                    return false;
                }
                j += 1;
            }
            i += 1;
        }
        true
    }

    use super::*;

    /// Deletes `model`, running its hook and reporting `Deleted`.
    pub async fn delete<M: Model + Hooks>(model: M) -> Result<()> {
        super::delete(model).await
    }

    /// Reloads `model` from the database, even if it is soft-deleted.
    pub async fn fresh<M: Model>(model: &M) -> Result<Option<M>> {
        first_model(super::with_trashed::<M>().filter(super::key_of(model))).await
    }

    /// Deletes a soft-deleting `model` for good, running its `deleting` hook and reporting
    /// `Deleted` and `ForceDeleted`.
    pub async fn force_delete<M: SoftDeletes + Hooks>(model: M) -> Result<()> {
        model.deleting().await?;
        let mut query = super::with_trashed::<M>().filter(super::key_of(&model));
        query.soft_delete = None;
        query.delete().await?;
        events::deleted(&model);
        events::force_deleted(&model);
        Ok(())
    }

    /// Restores a soft-deleted `model`, running its `restoring` hook and reporting `Restored`.
    pub async fn restore<M: SoftDeletes + Hooks>(model: &mut M) -> Result<()> {
        model.restoring().await?;
        let before = model.clone();
        model.__set_deleted(false);
        model.__touch();
        if let Err(error) = write_deleted_at(model).await {
            *model = before;
            return Err(error);
        }
        events::restored(model);
        Ok(())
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

    /// Whether `create!` must be given a key of type `K`.
    pub const fn key_required<K: super::ModelKey>() -> bool {
        matches!(K::SOURCE, super::KeySource::Input)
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

    /// The most fields an embedded type may have.
    pub const MAX_EMBEDDED: usize = 32;

    /// The most columns a model with embedded fields may have.
    pub const MAX_COLUMNS: usize = 256;

    /// A column name built at compile time: an embedded field's prefix and column.
    #[derive(Clone, Copy)]
    pub struct EmbedName {
        bytes: [u8; 64],
        len: usize,
    }

    impl EmbedName {
        const EMPTY: Self = Self { bytes: [0; 64], len: 0 };

        const fn push(&mut self, text: &str) {
            let bytes = text.as_bytes();
            let mut i = 0;
            while i < bytes.len() {
                if self.len == 64 {
                    panic!("an embedded column's name is longer than 64 bytes");
                }
                self.bytes[self.len] = bytes[i];
                self.len += 1;
                i += 1;
            }
        }

        const fn as_str(&'static self) -> &'static str {
            match std::str::from_utf8(self.bytes.split_at(self.len).0) {
                Ok(name) => name,
                Err(_) => panic!("column names are UTF-8"),
            }
        }
    }

    /// The column names of an embedded field: `prefix_field`, or the fields themselves when the
    /// prefix is empty.
    pub const fn embed_names(prefix: &str, fields: &[&str]) -> [EmbedName; MAX_EMBEDDED] {
        if fields.len() > MAX_EMBEDDED {
            panic!("an embedded type has more than 32 fields");
        }
        let mut names = [EmbedName::EMPTY; MAX_EMBEDDED];
        let mut i = 0;
        while i < fields.len() {
            if !prefix.is_empty() {
                names[i].push(prefix);
                names[i].push("_");
            }
            names[i].push(fields[i]);
            i += 1;
        }
        names
    }

    /// The names as strings; the unused slots are empty.
    pub const fn embed_strs(names: &'static [EmbedName; MAX_EMBEDDED]) -> [&'static str; MAX_EMBEDDED] {
        let mut strs = [""; MAX_EMBEDDED];
        let mut i = 0;
        while i < MAX_EMBEDDED {
            strs[i] = names[i].as_str();
            i += 1;
        }
        strs
    }

    /// The model's columns, from its fields' columns in order.
    pub const fn column_list(parts: &[&'static [&'static str]]) -> ([&'static str; MAX_COLUMNS], usize) {
        let mut columns = [""; MAX_COLUMNS];
        let mut len = 0;
        let mut p = 0;
        while p < parts.len() {
            let mut i = 0;
            while i < parts[p].len() {
                if len == MAX_COLUMNS {
                    panic!("a model has more than 256 columns");
                }
                columns[len] = parts[p][i];
                len += 1;
                i += 1;
            }
            p += 1;
        }
        (columns, len)
    }

    /// The position of `column` among `columns`.
    pub fn column_index(columns: &[&str], column: &str) -> Option<usize> {
        columns.iter().position(|c| *c == column)
    }

    /// An embedded value's fields as a row.
    pub fn row<DB: Backend>(values: Vec<Expr<DB>>) -> Expr<DB> {
        Expr(ast::Expr::Row(values.into_iter().map(|value| value.0).collect()))
    }

    /// The `index`th value of an embedded value's row.
    pub fn row_item<DB: Backend>(row: Expr<DB>, index: usize) -> Option<Expr<DB>> {
        match row.0 {
            ast::Expr::Row(mut values) if index < values.len() => Some(Expr(values.swap_remove(index))),
            _ => None,
        }
    }

    /// The columns and values of `column` set to `value`: each column of an embedded field, or
    /// the column itself.
    pub(crate) fn spread<M: Model>(column: &'static str, value: Expr<M::Db>) -> Vec<(&'static str, Expr<M::Db>)> {
        match (M::__embedded(column), value.0) {
            (Some(columns), ast::Expr::Row(values)) => {
                columns.iter().copied().zip(values.into_iter().map(Expr)).collect()
            }
            (_, value) => vec![(column, Expr(value))],
        }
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

impl<M: SoftDeletes> Builder<M, M::Db> {
    /// Keeps only soft-deleted rows.
    pub fn only_trashed(mut self) -> Self {
        let deleted_at = M::__DELETED_AT.expect("soft-deleting models have `deleted_at`");
        remove_trashed_filter::<M, _>(&mut self.select.filter, true);
        self.select.filter.push(trashed_filter(M::TABLE, deleted_at, true));
        self
    }

    /// Restores the matching soft-deleted rows, returning how many were restored. Runs no hooks
    /// or events.
    ///
    /// # Errors
    ///
    /// Returns an error if the query isn't on one table, or the update fails.
    pub async fn restore(&self) -> Result<u64> {
        let deleted_at = M::__DELETED_AT.expect("soft-deleting models have `deleted_at`");
        let mut values = Values::new().set(deleted_at, Expr::<M::Db>(ast::Expr::Null));
        if let Some((column, now)) = M::__touch_value() {
            values = values.set(column, now);
        }
        self.clone().only_trashed().update(values).await
    }

    /// Deletes the matching rows for good, trashed or not, returning how many were deleted. Runs
    /// no hooks or events.
    ///
    /// # Errors
    ///
    /// Returns an error if the query isn't on one table, or the delete fails.
    pub async fn force_delete(&self) -> Result<u64> {
        let mut query = self.clone();
        remove_trashed_filter::<M, _>(&mut query.select.filter, false);
        query.soft_delete = None;
        query.delete().await
    }
}

impl<M: Model> Builder<M, M::Db> {
    /// Includes soft-deleted rows. A model without soft deletes has none, so its query is
    /// unchanged: code generic over models can call it, to match what a unique index sees.
    pub fn with_trashed(mut self) -> Self {
        remove_trashed_filter::<M, _>(&mut self.select.filter, true);
        self
    }

    /// The first matching model.
    ///
    /// # Errors
    ///
    /// Returns [`Error::ModelNotFound`] if none matches, or an error if the query fails.
    pub async fn first_or_fail(&self) -> Result<M> {
        first_model(self.clone()).await?.ok_or_else(|| not_found::<M>(None))
    }

    /// The matching model with key `key`, if any: `Post::query().with(Post::user).find(5)`.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or the row doesn't decode.
    pub async fn find(&self, key: impl Operand<M::Key, M::Db>) -> Result<Option<M>> {
        first_model(self.clone().filter(M::key_column().eq(key))).await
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
    /// An update creates no related models, so pass a `&` to a parent that exists, and create
    /// children once this returns.
    ///
    /// # Errors
    ///
    /// Returns an error if a query or hook fails, or, before writing anything, if a model
    /// matches and `create` creates related models too.
    pub async fn update_or_create(&self, create: CreateBuilder<M>) -> Result<M>
    where
        M: Hooks,
    {
        match first_model(self.clone()).await? {
            Some(mut model) => {
                create.into_update(&mut model)?.run().await?;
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
