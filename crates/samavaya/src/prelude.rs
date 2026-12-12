//! The names most code uses, in one import:
//!
//! ```rust,ignore
//! use samavaya::prelude::*;
//!
//! #[model]
//! pub struct Post {
//!     pub id: i64,
//!     pub title: String,
//!     pub user_id: i64,
//!     pub user: BelongsTo<User>,
//!     pub comments: HasMany<Comment>,
//! }
//!
//! let mut posts = Post::query().filter(Post::title.starts_with("Hello")).get().await?;
//! posts.load(Post::comments).await?;
//! let post = create!(Post { title: "Hello", user: &user }).await?;
//! ```
//!
//! It holds the [`db`] module and its query types, the macros and derives (`Newtype` among
//! them), the relation field
//! types, the traits whose methods models and relations use ([`Load`], [`Relation`],
//! [`MorphRelation`], [`Keys`]), the traits a model implements ([`Model`], [`Hooks`],
//! [`SoftDeletes`]), and [`Error`] and [`Result`]. `Result` takes an error type like the
//! standard library's, defaulting to samavaya's [`Error`].
//!
//! ```
//! use samavaya::prelude::*;
//!
//! #[model]
//! pub struct Author {
//!     pub id: i64,
//!     pub name: String,
//!     pub books: HasMany<Book>,
//! }
//!
//! #[model]
//! pub struct Book {
//!     pub id: i64,
//!     pub title: String,
//!     pub author_id: i64,
//!     pub author: BelongsTo<Author>,
//! }
//!
//! async fn example(author: &Author) -> Result<Vec<Author>> {
//!     create!(Book { title: "Dune", author }).await?;
//!     let mut authors = Author::query().filter(Author::name.starts_with("F")).get().await?;
//!     authors.load(Author::books).await?;
//!     db::table("authors").update(values! { name: "Frank" }).await?;
//!     Ok(authors)
//! }
//! ```

#[cfg(feature = "json")]
#[cfg_attr(docsrs, doc(cfg(feature = "json")))]
pub use crate::db::Json;
pub use crate::db::{
    self, Builder, Column, Condition, Embed, Expr, FromRow, Newtype, Table, Typed, query, raw, values,
};
pub use crate::model::{
    BelongsTo, BelongsToMany, Enum, Fill, HasMany, HasManyThrough, HasOne, HasOneThrough, Hooks, Joined, Keys, Load,
    Model, Morph, MorphKey, MorphMany, MorphOne, MorphRelation, MorphTo, MorphToMany, MorphType, MorphedByMany,
    Relation, SoftDeletes, create, joined, model, update,
};
pub use crate::{Error, Result};
