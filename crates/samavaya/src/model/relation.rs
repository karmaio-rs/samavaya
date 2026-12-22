//! Relations: relation fields with load state, relation queries, eager loading,
//! relation conditions and aggregates.

use std::any::{Any, TypeId, type_name};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::hash::Hash;
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};
use std::rc::Rc;

use samavaya_db::{Database, Decode, Type};

use super::morph::{Morph, MorphOf, MorphOfType, MorphQuery};
use super::write::{Apply, DraftValue};
use super::{Model, query as model_query, remove_trashed_filter, trashed_filter, with_trashed};
use crate::backend::Backend;
use crate::backend::sealed::Sealed;
use crate::db::{Builder, Column, Table};
use crate::error::{Error, Result};
use crate::query::{
    Boxed, Condition, Expr, IntoCondition, IntoExpr, IntoOrder, JoinStamps, JoinWrite, Nullable, Numeric, Order,
    Prefixed, sum_cast,
};
use crate::sql::Value;
use crate::sql::ast::{self, Aggregate, Cast, Compare, Distinct, InList, JoinKind, Name, Select};

/// A backend's row type.
pub(crate) type Row<DB> = <DB as Database>::Row;

/// Decodes a join row from a row, under a column prefix.
type DecodeJoin<DB> = fn(&Row<DB>, &str) -> std::result::Result<Option<Rc<dyn Any>>, samavaya_db::Error>;

/// Decodes an aggregate from a row's named column.
type DecodeValue<DB> = fn(&Row<DB>, &str) -> std::result::Result<Rc<dyn AggregateValue>, samavaya_db::Error>;

/// The foreign key value of a `belongs_to`, for a create.
type DraftKey<K, DB> = fn(Option<K>) -> Option<Box<dyn DraftValue<DB>>>;

/// A `belongs_to` assignment: the foreign key column, its value, and what sets the model.
type Assignment<P> = (&'static str, Box<dyn DraftValue<<P as Model>::Db>>, Apply<P>);

/// A relation and the query of its related models.
type Parts<M, N> = (&'static dyn AnyRelation<M, N>, Builder<N, <N as Model>::Db>);

/// Keys per batched query.
/// `expr` matching one of `keys`: one array parameter on Postgres (`= ANY($1)`), an `IN` list
/// elsewhere.
pub(crate) fn keys_in<K: IntoExpr<DB> + Clone, DB: Backend>(
    expr: ast::Expr<Value<DB>>,
    keys: &[K],
) -> ast::Condition<Value<DB>> {
    ast::Condition::In {
        expr,
        list: InList::Keys {
            array: K::__key_array(keys),
            values: keys.iter().map(|key| key.clone().into_expr().0).collect(),
        },
        negated: false,
    }
}

fn name(text: &'static str) -> Name {
    Name::Borrowed(text)
}

fn column<V>(table: &'static str, column: &'static str) -> ast::Expr<V> {
    ast::Expr::Column(ast::ColumnRef::new(Some(name(table)), column))
}

fn column_in<V>(table: &str, column: &'static str) -> ast::Expr<V> {
    ast::Expr::Column(ast::ColumnRef::new(Some(table.to_owned().into()), column))
}

fn eq<V>(left: ast::Expr<V>, right: ast::Expr<V>) -> ast::Condition<V> {
    ast::Condition::Compare(left, Compare::Eq, right)
}

fn selection<V>(expr: ast::Expr<V>, alias: Option<String>) -> ast::Selection<V> {
    ast::Selection {
        expr,
        alias: alias.map(Name::Owned),
    }
}

// Relation fields.

/// A value a relation aggregate reads (`with_sum`, `with_max`, ..): any `'static` type, and with
/// the `serde` feature, one that implements `Serialize`, so the aggregate serializes with its
/// model.
#[cfg(feature = "serde")]
pub trait AggregateValue: Any + erased_serde::Serialize {}

#[cfg(feature = "serde")]
impl<T: Any + serde::Serialize> AggregateValue for T {}

/// A value a relation aggregate reads (`with_sum`, `with_max`, ..): any `'static` type, and with
/// the `serde` feature, one that implements `Serialize`, so the aggregate serializes with its
/// model.
#[cfg(not(feature = "serde"))]
pub trait AggregateValue: Any {}

#[cfg(not(feature = "serde"))]
impl<T: Any> AggregateValue for T {}

/// What a relation field holds: whether it's loaded, its value, and the aggregates queried
/// for it.
#[derive(Clone)]
struct State<T> {
    name: &'static str,
    value: Option<T>,
    aggregates: Vec<(Rc<str>, Rc<dyn AggregateValue>)>,
}

impl<T> State<T> {
    const fn new(name: &'static str) -> Self {
        Self {
            name,
            value: None,
            aggregates: Vec::new(),
        }
    }

    #[track_caller]
    fn get(&self) -> &T {
        match &self.value {
            Some(value) => value,
            None => panic!("{}", self.unloaded()),
        }
    }

    #[track_caller]
    fn get_mut(&mut self) -> &mut T {
        // The message is built only when it's needed: this runs on every mutable access.
        if self.value.is_none() {
            panic!("{}", self.unloaded());
        }
        self.value.as_mut().expect("checked above")
    }

    fn unloaded(&self) -> String {
        if self.name.is_empty() {
            "the relation isn't loaded; eager-load it with `.with(..)`, or call `load`".to_owned()
        } else {
            format!(
                "{} isn't loaded; add `.with({})` to the query, or call `load({})`",
                self.name, self.name, self.name
            )
        }
    }

    fn aggregate<V: Clone + 'static>(&self, key: &str) -> Option<V> {
        self.aggregates
            .iter()
            .find(|(k, _)| &**k == key)
            .and_then(|(_, value)| (&**value as &dyn Any).downcast_ref::<V>())
            .cloned()
    }

    #[track_caller]
    fn require<V: Clone + 'static>(&self, key: &str, call: &str, column: &str) -> V {
        self.aggregate(key).unwrap_or_else(|| {
            let relation = if self.name.is_empty() { ".." } else { self.name };
            panic!("{key} isn't loaded; add `.{call}({relation}{column})` to the query")
        })
    }

    fn set_aggregate(&mut self, key: Rc<str>, value: Rc<dyn AggregateValue>) {
        match self.aggregates.iter_mut().find(|(k, _)| *k == key) {
            Some(entry) => entry.1 = value,
            None => self.aggregates.push((key, value)),
        }
    }
}

impl<T: fmt::Debug> fmt::Debug for State<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.value {
            Some(value) => value.fmt(f),
            None => f.write_str("<not loaded>"),
        }
    }
}

/// Loaded relations compare by their models; aggregates don't take part.
impl<T: PartialEq> PartialEq for State<T> {
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value
    }
}

fn aggregate_key<C, T>(what: &str, column: Column<C, T>) -> String {
    format!("{what}({}.{})", column.table(), column.name())
}

fn column_note<C, T>(column: Column<C, T>) -> String {
    format!(", {}::{}", column.table(), column.name())
}

/// The aggregate readers every relation field has.
macro_rules! aggregates {
    () => {
        /// The sum of `column` over the related rows, from `with_sum` or `load_sum`; zero when
        /// there are none.
        ///
        /// # Panics
        ///
        /// Panics if the query didn't request it.
        #[track_caller]
        pub fn sum<C, V>(&self, column: Column<C, V>) -> <V::Inner as Numeric>::Sum
        where
            V: Nullable,
            V::Inner: Numeric,
        {
            self.0
                .require(&aggregate_key("sum", column), "with_sum", &column_note(column))
        }

        /// The average of `column` over the related rows, from `with_avg` or `load_avg`.
        ///
        /// # Panics
        ///
        /// Panics if the query didn't request it.
        #[track_caller]
        pub fn avg<C, V>(&self, column: Column<C, V>) -> Option<f64> {
            self.0
                .require(&aggregate_key("avg", column), "with_avg", &column_note(column))
        }

        /// The largest value of `column` among the related rows, from `with_max` or `load_max`.
        ///
        /// # Panics
        ///
        /// Panics if the query didn't request it.
        #[track_caller]
        pub fn max<C, V: Extreme>(&self, column: Column<C, V>) -> Option<V::Value> {
            self.0
                .require(&aggregate_key("max", column), "with_max", &column_note(column))
        }

        /// The smallest value of `column` among the related rows, from `with_min` or `load_min`.
        ///
        /// # Panics
        ///
        /// Panics if the query didn't request it.
        #[track_caller]
        pub fn min<C, V: Extreme>(&self, column: Column<C, V>) -> Option<V::Value> {
            self.0
                .require(&aggregate_key("min", column), "with_min", &column_note(column))
        }
    };
}

/// A relation to one model: `BelongsTo<User>`, or `BelongsTo<Option<User>>` when the foreign key
/// is nullable or the row may be missing.
macro_rules! one {
    ($(#[$doc:meta])* $wrapper:ident) => {
        $(#[$doc])*
        #[derive(Clone)]
        pub struct $wrapper<T>(State<Box<T>>);

        impl<T> $wrapper<T> {
            #[doc(hidden)]
            pub const fn __unloaded(name: &'static str) -> Self {
                Self(State::new(name))
            }

            /// Whether the relation is loaded.
            pub fn is_loaded(&self) -> bool {
                self.0.value.is_some()
            }

            /// The related model, if the relation is loaded.
            pub fn try_loaded(&self) -> Option<&T> {
                self.0.value.as_deref()
            }

            /// Whether a related row exists: from `with_exists` or `load_exists`, or from the
            /// loaded relation.
            ///
            /// # Panics
            ///
            /// Panics if neither was loaded.
            #[track_caller]
            pub fn exists(&self) -> bool
            where
                Self: Present,
            {
                match self.0.aggregate::<bool>("exists") {
                    Some(exists) => exists,
                    None => match self.present() {
                        Some(present) => present,
                        None => self.0.require("exists", "with_exists", ""),
                    },
                }
            }

            aggregates!();
        }

        #[cfg(feature = "serde")]
        impl<T: serde::Serialize> super::serialize::SerializeRelation for $wrapper<T> {
            fn __serialize<S: serde::Serializer>(
                &self,
                keys: &super::serialize::RelationKeys,
                serializer: S,
            ) -> std::result::Result<S::Ok, S::Error> {
                super::serialize::entries(serializer, keys, self.0.value.as_deref(), &self.0.aggregates)
            }
        }

        impl<T> Deref for $wrapper<T> {
            type Target = T;

            /// # Panics
            ///
            /// Panics if the relation isn't loaded.
            #[track_caller]
            fn deref(&self) -> &T {
                self.0.get()
            }
        }

        impl<T> DerefMut for $wrapper<T> {
            #[track_caller]
            fn deref_mut(&mut self) -> &mut T {
                self.0.get_mut()
            }
        }

        impl<T> Default for $wrapper<T> {
            fn default() -> Self {
                Self(State::new(""))
            }
        }

        impl<T: fmt::Debug> fmt::Debug for $wrapper<T> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }

        impl<T: PartialEq> PartialEq for $wrapper<T> {
            fn eq(&self, other: &Self) -> bool {
                self.0 == other.0
            }
        }

        impl<N: Model> Present for $wrapper<N> {
            fn present(&self) -> Option<bool> {
                self.0.value.as_ref().map(|_| true)
            }
        }

        impl<N: Model> Present for $wrapper<Option<N>> {
            fn present(&self) -> Option<bool> {
                self.0.value.as_ref().map(|model| model.is_some())
            }
        }

        impl<N: Model> Slot<N> for $wrapper<N> {
            fn is_loaded(&self) -> bool {
                self.0.value.is_some()
            }

            fn store(&mut self, name: &'static str, related: Vec<Related<N>>) -> bool {
                self.0.name = name;
                match related.into_iter().next() {
                    Some(related) => {
                        self.0.value = Some(Box::new(related.model));
                        true
                    }
                    None => false,
                }
            }

            fn take(&mut self) -> Option<Vec<Related<N>>> {
                self.0.value.take().map(|model| vec![Related::new(*model)])
            }

            fn set_aggregate(&mut self, name: &'static str, key: Rc<str>, value: Rc<dyn AggregateValue>) {
                self.0.name = name;
                self.0.set_aggregate(key, value);
            }
        }

        impl<N: Model> Slot<N> for $wrapper<Option<N>> {
            fn is_loaded(&self) -> bool {
                self.0.value.is_some()
            }

            fn store(&mut self, name: &'static str, related: Vec<Related<N>>) -> bool {
                self.0.name = name;
                self.0.value = Some(Box::new(related.into_iter().next().map(|related| related.model)));
                true
            }

            fn take(&mut self) -> Option<Vec<Related<N>>> {
                self.0
                    .value
                    .take()
                    .map(|model| (*model).into_iter().map(Related::new).collect())
            }

            fn set_aggregate(&mut self, name: &'static str, key: Rc<str>, value: Rc<dyn AggregateValue>) {
                self.0.name = name;
                self.0.set_aggregate(key, value);
            }
        }
    };
}

one! {
    /// The model a foreign key on this model refers to: a post's `user` through `user_id`.
    ///
    /// Declare it as a field; the foreign key is the field's name with `_id`
    /// (`#[samavaya(foreign_key = "..", owner_key = "..")]` names others). It reads as the
    /// related model once loaded, and panics with the call that loads it otherwise.
    BelongsTo
}

one! {
    /// The model whose foreign key refers to this model, when there is at most one: a user's
    /// `profile`, through `profiles.user_id`.
    ///
    /// The foreign key is this model's snake_case name with `_id`
    /// (`#[samavaya(foreign_key = "..", local_key = "..")]` names others).
    /// `#[samavaya(latest_of_many)]`, `oldest_of_many` or `of_many(Order::price, max)` pick one of
    /// many related rows.
    HasOne
}

one! {
    /// The model related through another model, when there is at most one: a project's
    /// `latest_deployment`, through its environments.
    ///
    /// `#[samavaya(through(Project::environments, Environment::deployments))]` names the two
    /// relations it goes through, each a `has_one` or `has_many`; the keys are theirs.
    /// `latest_of_many`, `oldest_of_many` or `of_many(..)` pick one of many related rows, among
    /// all of the parent's. Through relations are read-only.
    HasOneThrough
}

one! {
    /// The model whose `MorphTo` relation points to this model, when there is at most one: a
    /// post's `image`, through `images.imageable_type` and `images.imageable_id`.
    ///
    /// `#[samavaya(morph = Image::imageable)]` names the `MorphTo`, whose enum must list this
    /// model. It takes `local_key`, `filter` and the `of_many` options, like `HasOne`, and its
    /// creates set both columns.
    MorphOne
}

/// Whether a one-to-one relation's model is present, once loaded. Not public API.
#[doc(hidden)]
pub trait Present {
    fn present(&self) -> Option<bool>;
}

/// The models whose foreign key refers to this model: a user's `posts`, through
/// `posts.user_id`.
///
/// The foreign key is this model's snake_case name with `_id`
/// (`#[samavaya(foreign_key = "..", local_key = "..")]` names others). It reads as a slice of
/// the related models once loaded, and panics with the call that loads it otherwise.
pub struct HasMany<T>(State<Vec<T>>);

/// The models related through another model: a project's `deployments`, through its
/// environments.
///
/// `#[samavaya(through(Project::environments, Environment::deployments))]` names the two
/// relations it goes through, each a `has_one` or `has_many`; the keys are theirs. The query
/// joins the intermediate table, so its columns can filter and order:
/// `project.deployments().filter(Environment::name.eq("production"))`. Through relations are
/// read-only: `create!` through one fails before inserting.
///
/// ```
/// # use samavaya::model::{HasMany, HasManyThrough, model};
/// #[model]
/// pub struct Project {
///     pub id: i64,
///     pub environments: HasMany<Environment>,
///     #[samavaya(through(Project::environments, Environment::deployments))]
///     pub deployments: HasManyThrough<Deployment>,
/// }
/// # #[model] pub struct Environment { pub id: i64, pub project_id: i64, pub deployments: HasMany<Deployment> }
/// # #[model] pub struct Deployment { pub id: i64, pub environment_id: i64 }
/// ```
///
/// It goes through `has_one` and `has_many` relations only, so a `belongs_to` fails to compile:
///
/// ```compile_fail
/// # use samavaya::model::{BelongsTo, HasMany, HasManyThrough, model};
/// #[model]
/// pub struct Post {
///     pub id: i64,
///     pub user_id: i64,
///     pub user: BelongsTo<User>,
///     #[samavaya(through(Post::user, User::posts))]
///     pub siblings: HasManyThrough<Post>,
/// }
/// # #[model] pub struct User { pub id: i64, pub posts: HasMany<Post> }
/// ```
///
/// The relations it goes through are required:
///
/// ```compile_fail
/// # use samavaya::model::{HasManyThrough, model};
/// #[model]
/// pub struct Project {
///     pub id: i64,
///     pub deployments: HasManyThrough<Deployment>,
/// }
/// # #[model] pub struct Deployment { pub id: i64 }
/// ```
pub struct HasManyThrough<T>(State<Vec<T>>);

/// The models whose `MorphTo` relation points to this model: a post's `comments`, through
/// `comments.commentable_type` and `comments.commentable_id`.
///
/// `#[samavaya(morph = Comment::commentable)]` names the `MorphTo`, whose enum must list this
/// model. It takes `local_key` and `filter`, like `HasMany`, and its creates set both columns.
pub struct MorphMany<T>(State<Vec<T>>);

/// The models related through a join table: a post's `tags`, through `post_tag`.
///
/// The join table is both models' snake_case names in alphabetical order (`post_tag`), with the
/// columns `post_id` and `tag_id`; `#[samavaya(table = "..", foreign_join_key = "..",
/// related_join_key = "..")]` names others. With a join-row struct `J` (a `#[derive(Table)]`
/// of the join table), each item is a [`Joined`] model that also holds its join row.
pub struct BelongsToMany<T: Model, J: JoinItem<T> = ()>(State<Vec<J::Item>>);

macro_rules! many {
    ($wrapper:ident<$t:ident $(, $j:ident)?>, $item:ty) => {
        #[cfg(feature = "serde")]
        impl<$t: Model $(, $j: JoinItem<$t>)?> super::serialize::SerializeRelation for $wrapper<$t $(, $j)?>
        where
            $item: serde::Serialize,
        {
            fn __serialize<S: serde::Serializer>(
                &self,
                keys: &super::serialize::RelationKeys,
                serializer: S,
            ) -> std::result::Result<S::Ok, S::Error> {
                super::serialize::entries(serializer, keys, self.0.value.as_deref(), &self.0.aggregates)
            }
        }

        impl<$t: Model $(, $j: JoinItem<$t>)?> $wrapper<$t $(, $j)?> {
            #[doc(hidden)]
            pub const fn __unloaded(name: &'static str) -> Self {
                Self(State::new(name))
            }

            /// Whether the relation is loaded.
            pub fn is_loaded(&self) -> bool {
                self.0.value.is_some()
            }

            /// The related models, if the relation is loaded.
            pub fn try_loaded(&self) -> Option<&[$item]> {
                self.0.value.as_deref()
            }

            /// The number of related rows: from `with_count` or `load_count`, or from the loaded
            /// relation.
            ///
            /// # Panics
            ///
            /// Panics if neither was loaded.
            #[track_caller]
            pub fn count(&self) -> u64 {
                match (self.0.aggregate::<u64>("count"), &self.0.value) {
                    (Some(count), _) => count,
                    (None, Some(models)) => models.len() as u64,
                    (None, None) => self.0.require("count", "with_count", ""),
                }
            }

            /// Whether any related row exists: from `with_exists` or `load_exists`, or from the
            /// loaded relation.
            ///
            /// # Panics
            ///
            /// Panics if neither was loaded.
            #[track_caller]
            pub fn exists(&self) -> bool {
                match (self.0.aggregate::<bool>("exists"), self.0.aggregate::<u64>("count"), &self.0.value) {
                    (Some(exists), _, _) => exists,
                    (None, Some(count), _) => count > 0,
                    (None, None, Some(models)) => !models.is_empty(),
                    (None, None, None) => self.0.require("exists", "with_exists", ""),
                }
            }

            aggregates!();
        }

        impl<$t: Model $(, $j: JoinItem<$t>)?> Deref for $wrapper<$t $(, $j)?> {
            type Target = [$item];

            /// # Panics
            ///
            /// Panics if the relation isn't loaded.
            #[track_caller]
            fn deref(&self) -> &[$item] {
                self.0.get()
            }
        }

        impl<$t: Model $(, $j: JoinItem<$t>)?> DerefMut for $wrapper<$t $(, $j)?> {
            #[track_caller]
            fn deref_mut(&mut self) -> &mut [$item] {
                self.0.get_mut()
            }
        }

        impl<'a, $t: Model $(, $j: JoinItem<$t>)?> IntoIterator for &'a $wrapper<$t $(, $j)?> {
            type Item = &'a $item;
            type IntoIter = std::slice::Iter<'a, $item>;

            #[track_caller]
            fn into_iter(self) -> Self::IntoIter {
                self.0.get().iter()
            }
        }

        impl<$t: Model $(, $j: JoinItem<$t>)?> Default for $wrapper<$t $(, $j)?> {
            fn default() -> Self {
                Self(State::new(""))
            }
        }

        impl<$t: Model $(, $j: JoinItem<$t>)?> Clone for $wrapper<$t $(, $j)?> {
            fn clone(&self) -> Self {
                Self(self.0.clone())
            }
        }

        impl<$t: Model $(, $j: JoinItem<$t>)?> fmt::Debug for $wrapper<$t $(, $j)?> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }

        impl<$t: Model $(, $j: JoinItem<$t>)?> PartialEq for $wrapper<$t $(, $j)?> {
            fn eq(&self, other: &Self) -> bool {
                self.0 == other.0
            }
        }
    };
}

many!(HasMany<T>, T);
many!(HasManyThrough<T>, T);
many!(MorphMany<T>, T);
many!(BelongsToMany<T, J>, J::Item);
many!(MorphToMany<T, J>, J::Item);
many!(MorphedByMany<T, J>, J::Item);

macro_rules! many_slot {
    ($wrapper:ident) => {
        impl<N: Model> Slot<N> for $wrapper<N> {
            fn is_loaded(&self) -> bool {
                self.0.value.is_some()
            }

            fn store(&mut self, name: &'static str, related: Vec<Related<N>>) -> bool {
                self.0.name = name;
                self.0.value = Some(related.into_iter().map(|related| related.model).collect());
                true
            }

            fn take(&mut self) -> Option<Vec<Related<N>>> {
                self.0
                    .value
                    .take()
                    .map(|models| models.into_iter().map(Related::new).collect())
            }

            fn set_aggregate(&mut self, name: &'static str, key: Rc<str>, value: Rc<dyn AggregateValue>) {
                self.0.name = name;
                self.0.set_aggregate(key, value);
            }
        }
    };
}

many_slot!(HasMany);
many_slot!(HasManyThrough);
many_slot!(MorphMany);

/// The models related to this one through a polymorphic join table: a post's `tags`, through
/// `taggables`, whose rows name the post with `taggable_type` and `taggable_id`.
///
/// `J` is the join row, a `#[derive(Table)]` struct with a [`MorphKey`](super::MorphKey)
/// field; `#[samavaya(morph = Tagging::taggable)]` names it. The related model's join column is
/// its snake_case name with `_id` (`related_join_key = ".."` names another). Every query and
/// write adds the type condition, so syncing a video's tags never touches a post's.
pub struct MorphToMany<T: Model, J: JoinItem<T>>(State<Vec<J::Item>>);

/// The inverse of [`MorphToMany`]: the models of one type a model is related to through a
/// polymorphic join table, such as a tag's `posts`.
///
/// `#[samavaya(morph = Tagging::taggable)]` names the join row's [`MorphKey`](super::MorphKey)
/// field. This model's join column is its snake_case name with `_id` (`foreign_join_key = ".."`
/// names another).
pub struct MorphedByMany<T: Model, J: JoinItem<T>>(State<Vec<J::Item>>);

macro_rules! joined_slot {
    ($wrapper:ident) => {
        impl<N: Model, J: JoinItem<N>> Slot<N> for $wrapper<N, J> {
            fn is_loaded(&self) -> bool {
                self.0.value.is_some()
            }

            fn store(&mut self, name: &'static str, related: Vec<Related<N>>) -> bool {
                self.0.name = name;
                self.0.value = Some(related.into_iter().map(J::item).collect());
                true
            }

            fn take(&mut self) -> Option<Vec<Related<N>>> {
                self.0
                    .value
                    .take()
                    .map(|items| items.into_iter().map(J::split).collect())
            }

            fn set_aggregate(&mut self, name: &'static str, key: Rc<str>, value: Rc<dyn AggregateValue>) {
                self.0.name = name;
                self.0.set_aggregate(key, value);
            }
        }
    };
}

joined_slot!(BelongsToMany);
joined_slot!(MorphToMany);
joined_slot!(MorphedByMany);

/// A related model with its join row, if it was read through a join table. Not public API.
#[doc(hidden)]
#[derive(Clone)]
pub struct Related<N> {
    model: N,
    join: Option<Rc<dyn Any>>,
}

impl<N> Related<N> {
    pub(crate) fn new(model: N) -> Self {
        Self { model, join: None }
    }
}

/// A relation field, as eager loading fills it. `#[model]` implements it for its relation
/// fields. Not public API.
#[doc(hidden)]
pub trait Slot<N: Model> {
    fn is_loaded(&self) -> bool;

    /// Stores the related models; false if a required model is missing.
    fn store(&mut self, name: &'static str, related: Vec<Related<N>>) -> bool;

    /// Takes the related models out, leaving the relation unloaded.
    fn take(&mut self) -> Option<Vec<Related<N>>>;

    fn set_aggregate(&mut self, name: &'static str, key: Rc<str>, value: Rc<dyn AggregateValue>);
}

// Join rows.

/// A related model read through a join table, with its join row: `BelongsToMany<Role,
/// Membership>` holds `Joined<Role, Membership>`s. It dereferences to the model.
#[derive(Clone, Debug, PartialEq)]
pub struct Joined<N, J> {
    model: N,
    /// The join row.
    pub join: J,
}

impl<N, J> Joined<N, J> {
    /// The model, without its join row.
    pub fn into_model(self) -> N {
        self.model
    }

    /// The model.
    pub fn model(&self) -> &N {
        &self.model
    }
}

/// A related model and its join row read from one row: from
/// [`ManyToMany::joined`](super::ManyToMany::joined), whose query selects the join row's
/// columns under `__pivot_`.
impl<'r, R, N, J> samavaya_db::FromRow<'r, R> for Joined<N, J>
where
    R: samavaya_db::Row,
    N: samavaya_db::FromRow<'r, R>,
    J: Prefixed<'r, R>,
{
    fn from_row(row: &'r R) -> std::result::Result<Self, samavaya_db::Error> {
        Ok(Self {
            model: N::from_row(row)?,
            join: J::__from_prefixed(row, "__pivot_")?,
        })
    }
}

impl<N, J> crate::db::Record for Joined<N, J> {}

impl<N, J> Deref for Joined<N, J> {
    type Target = N;

    fn deref(&self) -> &N {
        &self.model
    }
}

/// What a `BelongsToMany<N, J>` holds per related model: `N` itself when `J` is `()`, or a
/// [`Joined<N, J>`] for a join-row struct, a `#[derive(Table)]` of the join table.
pub trait JoinItem<N: Model>: 'static {
    /// The item.
    type Item: Clone + fmt::Debug + PartialEq + 'static;

    #[doc(hidden)]
    const COLUMNS: &'static [&'static str];

    #[doc(hidden)]
    const REQUIRED: &'static [&'static str];

    /// The timestamps a write sets: both for an insert, `updated_at` for an update.
    #[doc(hidden)]
    fn stamps(write: JoinWrite) -> Vec<(&'static str, ast::Expr<Value<N::Db>>)>;

    #[doc(hidden)]
    fn decode(row: &Row<N::Db>, prefix: &str) -> std::result::Result<Option<Rc<dyn Any>>, samavaya_db::Error>;

    #[doc(hidden)]
    fn item(related: Related<N>) -> Self::Item;

    #[doc(hidden)]
    fn split(item: Self::Item) -> Related<N>;
}

impl<N: Model> JoinItem<N> for () {
    type Item = N;

    const COLUMNS: &'static [&'static str] = &[];

    const REQUIRED: &'static [&'static str] = &[];

    fn stamps(_: JoinWrite) -> Vec<(&'static str, ast::Expr<Value<N::Db>>)> {
        Vec::new()
    }

    fn decode(_: &Row<N::Db>, _: &str) -> std::result::Result<Option<Rc<dyn Any>>, samavaya_db::Error> {
        Ok(None)
    }

    fn item(related: Related<N>) -> N {
        related.model
    }

    fn split(item: N) -> Related<N> {
        Related::new(item)
    }
}

impl<N, J> JoinItem<N> for J
where
    N: Model,
    J: Table + JoinStamps<N::Db> + Clone + fmt::Debug + PartialEq + for<'r> Prefixed<'r, Row<N::Db>> + 'static,
{
    type Item = Joined<N, J>;

    const COLUMNS: &'static [&'static str] = J::__COLUMNS;

    const REQUIRED: &'static [&'static str] = J::__REQUIRED;

    fn stamps(write: JoinWrite) -> Vec<(&'static str, ast::Expr<Value<N::Db>>)> {
        J::__stamps(write)
            .into_iter()
            .map(|(column, value)| (column, value.0))
            .collect()
    }

    fn decode(row: &Row<N::Db>, prefix: &str) -> std::result::Result<Option<Rc<dyn Any>>, samavaya_db::Error> {
        Ok(Some(Rc::new(J::__from_prefixed(row, prefix)?)))
    }

    fn item(related: Related<N>) -> Joined<N, J> {
        let join = related
            .join
            .and_then(|join| join.downcast_ref::<J>().cloned())
            .expect("a join row is read with its model");
        Joined {
            model: related.model,
            join,
        }
    }

    fn split(item: Joined<N, J>) -> Related<N> {
        Related {
            model: item.model,
            join: Some(Rc::new(item.join)),
        }
    }
}

// Aggregate values.

/// A column type [`with_max`](Builder::with_max) and [`with_min`](Builder::with_min) read: the
/// column's type, or the inner type of an `Option` column.
pub trait Extreme {
    /// The type read.
    type Value: Clone + 'static;
}

/// A type that is a column value of its own, for [`Extreme`].
pub trait Scalar: Clone + 'static {}

/// A newtype over a value is a value.
#[diagnostic::do_not_recommend]
impl<T> Scalar for T
where
    T: crate::db::Newtype + Clone + 'static,
    T::Inner: Scalar,
{
}

impl<T: Scalar> Extreme for T {
    type Value = T;
}

impl<T: Scalar> Extreme for Option<T> {
    type Value = T;
}

macro_rules! scalars {
    ($($(#[$cfg:meta])* $ty:ty),* $(,)?) => {$(
        $(#[$cfg])*
        impl Scalar for $ty {}
    )*};
}

scalars!(
    i8,
    i16,
    i32,
    i64,
    u8,
    u16,
    u32,
    u64,
    f32,
    f64,
    bool,
    String,
    #[cfg(feature = "jiff")]
    samavaya_db::types::jiff::civil::Date,
    #[cfg(feature = "jiff")]
    samavaya_db::types::jiff::civil::Time,
    #[cfg(feature = "jiff")]
    samavaya_db::types::jiff::civil::DateTime,
    #[cfg(feature = "jiff")]
    samavaya_db::types::jiff::Timestamp,
    #[cfg(feature = "rust_decimal")]
    samavaya_db::types::Decimal,
    #[cfg(feature = "bigdecimal")]
    samavaya_db::types::BigDecimal,
    #[cfg(feature = "uuid")]
    samavaya_db::types::Uuid,
);

// Relation definitions.

/// A key a foreign key column holds: `K` itself, or `Option<K>` for a nullable column. Not
/// public API.
#[doc(hidden)]
pub trait ForeignKey<K>: Sized {
    fn foreign_key(&self) -> Option<K>;

    fn from_key(key: Option<K>) -> Option<Self>;
}

impl<K: Clone> ForeignKey<K> for K {
    fn foreign_key(&self) -> Option<K> {
        Some(self.clone())
    }

    fn from_key(key: Option<K>) -> Option<Self> {
        key
    }
}

impl<K: Clone> ForeignKey<K> for Option<K> {
    fn foreign_key(&self) -> Option<K> {
        self.clone()
    }

    fn from_key(key: Option<K>) -> Option<Self> {
        Some(key)
    }
}

/// The key in `model`'s `column`. Not public API.
#[doc(hidden)]
pub fn key_of<N: Model, T: ForeignKey<K> + 'static, K>(model: &N, column: Column<N, T>) -> Option<K> {
    model
        .__field(column.name())
        .and_then(|field| field.downcast_ref::<T>())
        .and_then(ForeignKey::foreign_key)
}

/// The kind of a relation. Not public API.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    BelongsTo,
    HasOne,
    HasMany,
    BelongsToMany,
    HasOneThrough,
    HasManyThrough,
}

impl Kind {
    fn is_one(self) -> bool {
        matches!(self, Kind::BelongsTo | Kind::HasOne | Kind::HasOneThrough)
    }
}

/// Which row a one-of-many relation picks: the first by `column`, then by key. Not public API.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct OfMany {
    pub column: &'static str,
    pub descending: bool,
}

/// A polymorphic relation's type condition: `column = name`, on the related table, or on the
/// join table of a many-to-many relation. Not public API.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct MorphCondition {
    pub column: &'static str,
    /// The morph name of the model the type column names.
    pub name: &'static str,
}

/// The timestamps a join-table write sets: `created_at` and `updated_at` for an insert, or
/// `updated_at` alone.
pub(crate) type Stamps<DB> = fn(JoinWrite) -> Vec<(&'static str, ast::Expr<Value<DB>>)>;

/// A many-to-many relation's join table. Not public API.
#[doc(hidden)]
pub struct Pivot<N: Model> {
    pub table: &'static str,
    /// The name the query reads the table under: its own, or `__through` for a through
    /// relation's intermediate table that is also the parent's or the related table.
    pub binding: &'static str,
    /// The column holding the parent's key.
    pub parent: &'static str,
    /// The column holding the related model's key.
    pub related: &'static str,
    /// The join row's columns.
    pub columns: &'static [&'static str],
    /// The join row's columns an insert must set.
    pub required: &'static [&'static str],
    pub stamps: Stamps<N::Db>,
    pub decode: DecodeJoin<N::Db>,
    /// A through relation's intermediate model.
    pub through: Option<Through<N::Db>>,
}

impl<N: Model> Pivot<N> {
    fn source<V>(&self) -> ast::Source<V> {
        let table = ast::Table::new(self.table);
        ast::Source::Table(if self.binding == self.table {
            table
        } else {
            table.alias(self.binding)
        })
    }
}

/// What a through relation takes from the relations it goes through. Not public API.
#[doc(hidden)]
pub struct Through<DB: Backend> {
    /// The first relation's filter, on the intermediate table.
    pub filter: Option<fn() -> Condition<DB>>,
    /// The intermediate model's soft-delete column, unless the first relation has `with_trashed`.
    pub deleted_at: Option<&'static str>,
    /// The second relation's filter, on the related table.
    pub related_filter: Option<fn() -> Condition<DB>>,
    /// The second relation, which creates the related models.
    pub second: &'static str,
    /// The first relation's type condition, on the intermediate table.
    pub morph: Option<MorphCondition>,
}

/// `table.column = 'name'`.
fn morph_condition<DB: Backend>(table: &str, morph: MorphCondition) -> ast::Condition<Value<DB>> {
    eq(
        column_in(table, morph.column),
        ast::Expr::Value(DB::text(morph.name.to_owned())),
    )
}

/// One `&&`-joined condition, or the only one.
fn all<V>(mut conditions: Vec<ast::Condition<V>>) -> ast::Condition<V> {
    if conditions.len() == 1 {
        conditions.pop().expect("one condition")
    } else {
        ast::Condition::All(conditions)
    }
}

/// What a relation is, apart from its key type: what the code that erases the key reads. Not
/// public API.
#[doc(hidden)]
pub struct Meta<P: Model, N: Model> {
    /// `Post::comments`.
    pub name: &'static str,
    pub kind: Kind,
    /// The column of `P` the relation matches: a foreign key, or the local key.
    pub parent_column: &'static str,
    /// The column of `N` that column matches: its key (owner key), or its foreign key. Unused
    /// through a join table.
    pub related_column: &'static str,
    pub pivot: Option<Pivot<N>>,
    pub filter: Option<fn() -> Condition<N::Db>>,
    pub of_many: Option<OfMany>,
    /// A polymorphic relation's type condition.
    pub morph: Option<MorphCondition>,
    /// Whether the relation includes soft-deleted related models.
    pub with_trashed: bool,
    pub slot: for<'a> fn(&'a mut P) -> &'a mut dyn Slot<N>,
    pub slot_ref: for<'a> fn(&'a P) -> &'a dyn Slot<N>,
}

impl<P: Model, N: Model> Meta<P, N> {
    /// `parent`'s field for the relation.
    pub(crate) fn slot<'a>(&self, parent: &'a mut P) -> &'a mut dyn Slot<N> {
        (self.slot)(parent)
    }

    /// For a through relation, the relation that creates its models.
    pub(crate) fn read_only(&self) -> Option<&'static str> {
        self.pivot
            .as_ref()
            .and_then(|pivot| pivot.through.as_ref())
            .map(|through| through.second)
    }
}

/// A relation, as `#[model]` declares it for a relation field. Not public API.
#[doc(hidden)]
pub struct Definition<P: Model, N: Model, K> {
    pub meta: Meta<P, N>,
    pub parent_key: fn(&P) -> Option<K>,
    pub related_key: fn(&N) -> Option<K>,
    /// Sets the foreign key field of a `belongs_to`; false if it can't be `None`.
    pub assign: Option<fn(&mut P, Option<K>) -> bool>,
    /// The foreign key value of a `belongs_to`, for a create.
    pub draft: Option<DraftKey<K, P::Db>>,
}

/// A relation of `P` to `N`, its key type erased. Not public API.
#[doc(hidden)]
pub trait AnyRelation<P: Model, N: Model>: Sync + 'static {
    /// What the relation is, apart from its key type.
    fn meta(&self) -> &Meta<P, N>;

    /// The query of `parent`'s related models.
    fn scoped(&self, parent: &P) -> Builder<N, N::Db>;

    /// The rows of `query` related to the row of `P`'s table (or alias) `parent`, as a select
    /// to correlate with it.
    fn correlated(&self, query: Builder<N, N::Db>, parent: &str) -> Select<Value<N::Db>>;

    /// Joins the related table to `select`, whose rows are `P`'s, named `parent`.
    fn join(
        &self,
        select: &mut Select<Value<N::Db>>,
        kind: JoinKind,
        alias: Option<&str>,
        constraint: Option<&Builder<N, N::Db>>,
        parent: &str,
    );

    /// Reads the models joined under `prefix` into `parents`, one row each.
    fn read_joined<'a>(
        &'a self,
        parents: &'a mut [P],
        rows: &'a [Row<N::Db>],
        prefix: &'a str,
        nested: &'a Builder<N, N::Db>,
    ) -> Boxed<'a, Result<()>>;

    /// Loads the related models of `parents` (only of those that lack them, when `missing`).
    fn load<'a>(&'a self, parents: &'a mut [P], query: &'a Builder<N, N::Db>, missing: bool) -> Boxed<'a, Result<()>>;

    /// The join-table columns the relation's filter compares with a value, for attaching.
    fn pivot_defaults(&self) -> Vec<(&'static str, ast::Expr<Value<N::Db>>)>;

    /// `parent`'s value of the column the relation matches.
    fn parent_value(&self, parent: &P) -> Option<ast::Expr<Value<N::Db>>>;

    /// Assigns `related` to a `belongs_to`: the foreign key column and value, and what sets the
    /// field and the relation in memory.
    fn assignment(&self, related: Option<N>) -> Assignment<P>;
}

impl<P, N, K> Definition<P, N, K>
where
    P: Model,
    N: Model,
    K: Clone + Eq + Hash + fmt::Debug + IntoExpr<N::Db> + for<'r> Decode<'r, N::Db> + Type<N::Db> + 'static,
{
    /// The column of the related rows (or of the join table) the parent's column matches.
    fn link(&self) -> (&'static str, &'static str) {
        match &self.meta.pivot {
            Some(pivot) => (pivot.binding, pivot.parent),
            None => (N::TABLE, self.meta.related_column),
        }
    }

    /// The filters on the related rows: the relation's, and a through relation's second
    /// relation's.
    fn related_filters(&self) -> Vec<ast::Condition<Value<N::Db>>> {
        let second = self
            .meta
            .pivot
            .as_ref()
            .and_then(|pivot| pivot.through.as_ref())
            .and_then(|through| through.related_filter);
        let mut filters: Vec<_> = self
            .meta
            .filter
            .into_iter()
            .chain(second)
            .map(|filter| filter().0)
            .collect();
        if let Some(morph) = self.meta.morph
            && !self.morph_on_pivot()
        {
            filters.push(morph_condition::<N::Db>(N::TABLE, morph));
        }
        filters
    }

    /// Whether the type condition is on the join table: a many-to-many relation's.
    fn morph_on_pivot(&self) -> bool {
        self.meta.pivot.as_ref().is_some_and(|pivot| pivot.through.is_none())
    }

    /// A through relation's conditions on its intermediate table, read under `binding`: the
    /// first relation's filter, and that soft-deleted rows don't count.
    fn intermediate(&self, pivot: &Pivot<N>, binding: &str) -> Vec<ast::Condition<Value<N::Db>>> {
        let Some(through) = &pivot.through else {
            return self
                .meta
                .morph
                .map(|morph| morph_condition::<N::Db>(binding, morph))
                .into_iter()
                .collect();
        };
        let mut conditions: Vec<_> = through
            .morph
            .map(|morph| morph_condition::<N::Db>(binding, morph))
            .into_iter()
            .collect();
        if let Some(filter) = through.filter {
            let mut filter = filter().0;
            filter.rename_table(pivot.table, binding);
            conditions.push(filter);
        }
        if let Some(deleted_at) = through.deleted_at {
            conditions.push(ast::Condition::Null {
                expr: column_in(binding, deleted_at),
                negated: false,
            });
        }
        conditions
    }

    /// `query` with the join table, the relation's filter and its one-of-many restriction.
    fn related(&self, mut query: Builder<N, N::Db>) -> Builder<N, N::Db> {
        if self.meta.with_trashed {
            remove_trashed_filter::<N, _>(&mut query.select.filter, false);
        }
        if let Some(pivot) = &self.meta.pivot {
            let mut on = vec![eq(
                column(pivot.binding, pivot.related),
                column(N::TABLE, self.meta.related_column),
            )];
            on.extend(self.intermediate(pivot, pivot.binding));
            query.select.joins.insert(
                0,
                ast::Join {
                    kind: JoinKind::Inner,
                    source: pivot.source(),
                    on: Some(all(on)),
                },
            );
        }
        query.select.filter.extend(self.related_filters());
        if let Some(of_many) = self.meta.of_many {
            query.select.filter.push(self.restriction(of_many));
        }
        query
    }

    /// `N.key = (SELECT x.key FROM N AS x WHERE x.fk = N.fk .. ORDER BY .. LIMIT 1)`: the row a
    /// one-of-many relation picks among its siblings.
    fn restriction(&self, of_many: OfMany) -> ast::Condition<Value<N::Db>> {
        let alias = format!("{}_of_many", N::TABLE);
        let mut inner = Select::from(ast::Source::Table(ast::Table::new(N::TABLE).alias(alias.clone())));
        inner.columns = vec![selection(column(N::TABLE, N::KEY), None)];
        inner.filter.extend(self.related_filters());
        if let Some(deleted_at) = N::__DELETED_AT
            && !self.meta.with_trashed
        {
            inner.filter.push(trashed_filter(N::TABLE, deleted_at, false));
        }
        if of_many.column != N::KEY {
            inner.filter.push(ast::Condition::Null {
                expr: column(N::TABLE, of_many.column),
                negated: true,
            });
            inner.order_by.push(ast::Order {
                expr: column(N::TABLE, of_many.column),
                descending: of_many.descending,
            });
        }
        inner.order_by.push(ast::Order {
            expr: column(N::TABLE, N::KEY),
            descending: of_many.descending,
        });
        inner.limit = Some(1);
        inner.rename_table(N::TABLE, &alias);
        match self.meta.pivot.as_ref().filter(|pivot| pivot.through.is_some()) {
            // Through relations pick among all of the parent's rows, across intermediate rows.
            Some(pivot) => {
                let hop = format!("{}_of_many", pivot.binding);
                let mut on = vec![eq(
                    column_in(&hop, pivot.related),
                    column_in(&alias, self.meta.related_column),
                )];
                on.extend(self.intermediate(pivot, &hop));
                inner.joins.push(ast::Join {
                    kind: JoinKind::Inner,
                    source: ast::Source::Table(ast::Table::new(pivot.table).alias(hop.clone())),
                    on: Some(all(on)),
                });
                inner
                    .filter
                    .push(eq(column_in(&hop, pivot.parent), column(pivot.binding, pivot.parent)));
            }
            None => inner.filter.push(eq(
                column_in(&alias, self.meta.related_column),
                column(N::TABLE, self.meta.related_column),
            )),
        }
        eq(
            column(N::TABLE, N::KEY),
            ast::Expr::Subquery(Box::new(ast::Query::Select(Box::new(inner)))),
        )
    }

    /// The error for a parent whose required related model is missing.
    fn missing(&self, parent: &P) -> Error {
        Error::ModelNotFound {
            model: N::NAME,
            key: (self.parent_key)(parent).map(|key| format!("{key:?}")),
        }
    }

    /// The related rows of the parents with `keys`, each with the key it matches.
    async fn fetch(&self, query: &Builder<N, N::Db>, keys: &[K]) -> Result<Vec<(K, Related<N>)>> {
        let mut query = self.related(query.clone());
        let (table, link) = self.link();
        let link = column(table, link);
        query.select.filter.push(keys_in(link.clone(), keys));
        if let Some(pivot) = &self.meta.pivot {
            query
                .select
                .columns
                .push(selection(link.clone(), Some("__parent".to_owned())));
            for join_column in pivot.columns {
                query.select.columns.push(selection(
                    column(pivot.binding, join_column),
                    Some(format!("__pivot_{join_column}")),
                ));
            }
        }
        if query.select.limit.is_some() || query.select.offset.is_some() {
            query.select = window::<N>(
                std::mem::replace(&mut query.select, Select::from(ast::Source::Table(ast::Table::new("")))),
                link,
            );
        }

        let Some(pivot) = &self.meta.pivot else {
            let models = get_models(&query).await?;
            return Ok(models
                .into_iter()
                .filter_map(|model| (self.related_key)(&model).map(|key| (key, Related::new(model))))
                .collect());
        };

        let nested = query.eager.clone();
        let mut plain = query;
        plain.eager = Vec::new();
        let rows = plain.rows().await?;
        let mut keys = Vec::with_capacity(rows.len());
        let mut models = Vec::with_capacity(rows.len());
        let mut joins = Vec::with_capacity(rows.len());
        for row in &rows {
            keys.push(N::Db::get::<K>(row, "__parent")?);
            models.push(N::__from_row(row)?);
            joins.push((pivot.decode)(row, "__pivot_")?);
        }
        run(&mut models, &nested, false).await?;
        Ok(keys
            .into_iter()
            .zip(models.into_iter().zip(joins))
            .map(|(key, (model, join))| (key, Related { model, join }))
            .collect())
    }
}

/// Wraps `inner` so a limit and an offset apply to each parent's rows: rows are numbered per
/// `partition`, in `inner`'s order (or by key), and read from a derived table named like `N`'s.
fn window<N: Model>(mut inner: Select<Value<N::Db>>, partition: ast::Expr<Value<N::Db>>) -> Select<Value<N::Db>> {
    let limit = inner.limit.take();
    let offset = inner.offset.take().unwrap_or(0);
    let order = if inner.order_by.is_empty() {
        vec![ast::Order {
            expr: column(N::TABLE, N::KEY),
            descending: false,
        }]
    } else {
        std::mem::take(&mut inner.order_by)
    };
    inner.columns.push(selection(
        ast::Expr::RowNumber {
            partition: vec![partition],
            order,
        },
        Some("__row".to_owned()),
    ));

    let mut outer = Select::from(ast::Source::Subquery(
        Box::new(ast::Query::Select(Box::new(inner))),
        name(N::TABLE),
    ));
    outer.columns = vec![selection(ast::Expr::All(Some(name(N::TABLE))), None)];
    let row = column(N::TABLE, "__row");
    let int = |n: u64| ast::Expr::Value(N::Db::int(i64::try_from(n).unwrap_or(i64::MAX)));
    outer
        .filter
        .push(ast::Condition::Compare(row.clone(), Compare::Gt, int(offset)));
    if let Some(limit) = limit {
        outer.filter.push(ast::Condition::Compare(
            row.clone(),
            Compare::Le,
            int(offset.saturating_add(limit)),
        ));
    }
    outer.order_by = vec![ast::Order {
        expr: row,
        descending: false,
    }];
    outer
}

impl<P, N, K> AnyRelation<P, N> for Definition<P, N, K>
where
    P: Model,
    N: Model,
    K: Clone + Eq + Hash + fmt::Debug + IntoExpr<N::Db> + for<'r> Decode<'r, N::Db> + Type<N::Db> + 'static,
{
    fn meta(&self) -> &Meta<P, N> {
        &self.meta
    }

    fn scoped(&self, parent: &P) -> Builder<N, N::Db> {
        let mut query = self.related(model_query::<N>());
        let (table, link) = self.link();
        let key = (self.parent_key)(parent);
        query.select.filter.push(match &key {
            Some(key) => eq(column(table, link), key.clone().into_expr().0),
            None => ast::Condition::Any(Vec::new()),
        });

        query.read_only = self.meta.read_only().map(|through| (self.meta.name, through));
        if matches!(self.meta.kind, Kind::HasOne | Kind::HasMany) {
            if let Some(key) = key {
                query.defaults.push((self.meta.related_column, key.into_expr().0));
            }
            if let Some(morph) = self.meta.morph {
                query
                    .defaults
                    .push((morph.column, ast::Expr::Value(N::Db::text(morph.name.to_owned()))));
            }
            if let Some(filter) = self.meta.filter {
                defaults_from(&filter().0, N::TABLE, &mut query.defaults);
            }
        }
        query
    }

    fn correlated(&self, query: Builder<N, N::Db>, parent: &str) -> Select<Value<N::Db>> {
        let mut select = self.related(query).select;
        let (table, link) = self.link();

        // A relation to the parent's own table reads it under an alias.
        let mut link_table = table.to_owned();
        if N::TABLE == parent && self.meta.pivot.as_ref().is_none_or(|pivot| pivot.through.is_some()) {
            let mut names = vec![parent.to_owned()];
            select.names(&mut names);
            let alias = (1..)
                .map(|i| format!("{}_{i}", N::TABLE))
                .find(|alias| !names.contains(alias))
                .expect("some alias is free");
            if let Some(ast::Source::Table(source)) = &mut select.from {
                source.alias = Some(alias.clone().into());
            }
            select.rename_table(N::TABLE, &alias);
            if self.meta.pivot.is_none() {
                link_table = alias;
            }
        }
        select.filter.push(eq(
            column_in(&link_table, link),
            column_in(parent, self.meta.parent_column),
        ));
        select.order_by.clear();
        select
    }

    fn join(
        &self,
        select: &mut Select<Value<N::Db>>,
        kind: JoinKind,
        alias: Option<&str>,
        constraint: Option<&Builder<N, N::Db>>,
        parent: &str,
    ) {
        if let Some(pivot) = &self.meta.pivot {
            let mut on = vec![eq(
                column(pivot.binding, pivot.parent),
                column_in(parent, self.meta.parent_column),
            )];
            on.extend(self.intermediate(pivot, pivot.binding));
            select.joins.push(ast::Join {
                kind,
                source: pivot.source(),
                on: Some(all(on)),
            });
            let mut on = vec![eq(
                column(N::TABLE, self.meta.related_column),
                column(pivot.binding, pivot.related),
            )];
            on.extend(self.related_filters());
            if let Some(of_many) = self.meta.of_many {
                on.push(self.restriction(of_many));
            }
            if let Some(constraint) = constraint {
                on.extend(constraint.select.filter.iter().cloned());
            }
            if self.meta.with_trashed {
                remove_trashed_filter::<N, _>(&mut on, false);
            }
            select.joins.push(ast::Join {
                kind,
                source: ast::Source::Table(ast::Table::new(N::TABLE)),
                on: Some(ast::Condition::All(on)),
            });
            return;
        }

        let mut on = self.related_filters();
        if let Some(of_many) = self.meta.of_many {
            on.push(self.restriction(of_many));
        }
        if let Some(constraint) = constraint {
            on.extend(constraint.select.filter.iter().cloned());
        }
        if self.meta.with_trashed {
            remove_trashed_filter::<N, _>(&mut on, false);
        }
        let mut on = ast::Condition::All(on);
        let mut source = ast::Table::new(N::TABLE);
        let related = match alias {
            Some(alias) => {
                on.rename_table(N::TABLE, alias);
                source = source.alias(alias.to_owned());
                alias
            }
            None => N::TABLE,
        };
        let link = eq(
            column_in(related, self.meta.related_column),
            column_in(parent, self.meta.parent_column),
        );
        select.joins.push(ast::Join {
            kind,
            source: ast::Source::Table(source),
            on: Some(ast::Condition::All(vec![link, on])),
        });
    }

    fn read_joined<'a>(
        &'a self,
        parents: &'a mut [P],
        rows: &'a [Row<N::Db>],
        prefix: &'a str,
        nested: &'a Builder<N, N::Db>,
    ) -> Boxed<'a, Result<()>> {
        Box::pin(async move {
            let key = format!("{prefix}{}", N::KEY);
            let mut found = Vec::with_capacity(rows.len());
            for row in rows {
                found.push(if N::Db::is_null(row, &key)? {
                    None
                } else {
                    Some(N::__from_prefixed(row, prefix)?)
                });
            }

            let nested = nested.eager.clone();
            if !nested.is_empty() {
                let mut models: Vec<N> = found.iter_mut().filter_map(Option::take).collect();
                run(&mut models, &nested, false).await?;
                let mut models = models.into_iter();
                for (slot, row) in found.iter_mut().zip(rows) {
                    if !N::Db::is_null(row, &key)? {
                        *slot = models.next();
                    }
                }
            }

            for (parent, model) in parents.iter_mut().zip(found) {
                let related = model.map(Related::new).into_iter().collect();
                if !(self.meta.slot)(parent).store(self.meta.name, related) {
                    return Err(self.missing(parent));
                }
            }
            Ok(())
        })
    }

    fn load<'a>(&'a self, parents: &'a mut [P], query: &'a Builder<N, N::Db>, missing: bool) -> Boxed<'a, Result<()>> {
        Box::pin(async move {
            let (targets, loaded): (Vec<usize>, Vec<usize>) =
                (0..parents.len()).partition(|&i| !missing || !(self.meta.slot_ref)(&parents[i]).is_loaded());

            // Models loaded before get the nested relations they lack.
            let nested = query.eager.clone();
            if missing && !nested.is_empty() && !loaded.is_empty() {
                let mut sizes = Vec::with_capacity(loaded.len());
                let mut models = Vec::new();
                let mut joins = Vec::new();
                for &i in &loaded {
                    let related = (self.meta.slot)(&mut parents[i]).take().unwrap_or_default();
                    sizes.push(related.len());
                    for item in related {
                        models.push(item.model);
                        joins.push(item.join);
                    }
                }
                run(&mut models, &nested, true).await?;
                let mut items = models
                    .into_iter()
                    .zip(joins)
                    .map(|(model, join)| Related { model, join });
                for (&i, size) in loaded.iter().zip(sizes) {
                    let related = items.by_ref().take(size).collect();
                    (self.meta.slot)(&mut parents[i]).store(self.meta.name, related);
                }
            }
            if targets.is_empty() {
                return Ok(());
            }

            let mut keys = Vec::new();
            let mut seen = HashSet::new();
            for &i in &targets {
                if let Some(key) = (self.parent_key)(&parents[i])
                    && seen.insert(key.clone())
                {
                    keys.push(key);
                }
            }

            let mut groups: HashMap<K, Vec<Related<N>>> = HashMap::new();
            for chunk in keys.chunks(N::Db::key_chunk()) {
                for (key, related) in self.fetch(query, chunk).await? {
                    groups.entry(key).or_default().push(related);
                }
            }

            for &i in &targets {
                let mut related = (self.parent_key)(&parents[i])
                    .and_then(|key| groups.get(&key))
                    .cloned()
                    .unwrap_or_default();
                if self.meta.kind.is_one() {
                    related.truncate(1);
                }
                if !(self.meta.slot)(&mut parents[i]).store(self.meta.name, related) {
                    return Err(self.missing(&parents[i]));
                }
            }
            Ok(())
        })
    }

    fn pivot_defaults(&self) -> Vec<(&'static str, ast::Expr<Value<N::Db>>)> {
        let mut defaults = Vec::new();
        if let (Some(pivot), Some(filter)) = (&self.meta.pivot, self.meta.filter) {
            defaults_from(&filter().0, pivot.table, &mut defaults);
        }
        if let Some(morph) = self.meta.morph
            && self.morph_on_pivot()
        {
            defaults.push((morph.column, ast::Expr::Value(N::Db::text(morph.name.to_owned()))));
        }
        defaults
    }

    fn parent_value(&self, parent: &P) -> Option<ast::Expr<Value<N::Db>>> {
        (self.parent_key)(parent).map(|key| key.into_expr().0)
    }

    fn assignment(&self, related: Option<N>) -> Assignment<P> {
        let (Some(assign), Some(draft)) = (self.assign, self.draft) else {
            panic!(
                "only a `belongs_to` relation can be assigned, and {} isn't one",
                self.meta.name
            );
        };
        let key = related.as_ref().and_then(|model| (self.related_key)(model));
        let Some(value) = draft(key.clone()) else {
            panic!(
                "{} can't be set to `None`: its foreign key isn't an `Option`",
                self.meta.name
            );
        };
        let slot = self.meta.slot;
        let name = self.meta.name;
        let apply = Box::new(move |parent: &mut P| {
            assign(parent, key);
            slot(parent).store(name, related.into_iter().map(Related::new).collect());
        });
        (self.meta.parent_column, value, apply)
    }
}

/// A relation a through relation can go through: a `has_one` or `has_many` without `of_many`.
/// Not public API.
#[doc(hidden)]
pub struct HasOneOrMany;

/// A relation a through relation can't go through. Not public API.
#[doc(hidden)]
pub struct NotHasOneOrMany;

/// Marks the relations a through relation can go through. Not public API.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "a through relation goes through `has_one` and `has_many` relations without `of_many`",
    label = "this relation is another kind",
    note = "put `latest_of_many`, `oldest_of_many` or `of_many` on the through relation itself"
)]
pub trait ThroughHop {}

impl ThroughHop for HasOneOrMany {}

/// A relation of `P` to `N`, as a through relation names it: `Project::environments`. Not
/// public API.
#[doc(hidden)]
pub struct Hop<P: Model, N: Model, K, E> {
    relation: &'static dyn AnyRelation<P, N>,
    parent_key: fn(&P) -> Option<K>,
    marker: PhantomData<fn() -> E>,
}

impl<P: Model, N: Model, K, E> Hop<P, N, K, E> {
    pub fn new(relation: &'static dyn AnyRelation<P, N>, parent_key: fn(&P) -> Option<K>) -> Self {
        Self {
            relation,
            parent_key,
            marker: PhantomData,
        }
    }
}

/// `hop`, if a through relation can go through it: the bound reports a relation of another kind
/// at its path. Not public API.
#[doc(hidden)]
pub fn check_hop<P: Model, N: Model, K, E: ThroughHop>(hop: Hop<P, N, K, E>) -> Hop<P, N, K, E> {
    hop
}

/// What `#[model]` declares for a through relation field. Not public API.
#[doc(hidden)]
pub struct ThroughSpec<P: Model, N: Model> {
    pub name: &'static str,
    pub kind: Kind,
    pub filter: Option<fn() -> Condition<N::Db>>,
    pub of_many: Option<OfMany>,
    pub slot: for<'a> fn(&'a mut P) -> &'a mut dyn Slot<N>,
    pub slot_ref: for<'a> fn(&'a P) -> &'a dyn Slot<N>,
}

/// The through relation from `P` to `N` through `first` (`P` to `I`) and `second` (`I` to `N`).
/// It is built once, on first use, and lives for the program. Not public API.
#[doc(hidden)]
pub fn through<P, I, N, K, K2, E1, E2>(
    spec: ThroughSpec<P, N>,
    first: Hop<P, I, K, E1>,
    second: Hop<I, N, K2, E2>,
) -> &'static dyn AnyRelation<P, N>
where
    P: Model,
    I: Model<Db = N::Db>,
    N: Model,
    K: Clone + Eq + Hash + fmt::Debug + IntoExpr<N::Db> + for<'r> Decode<'r, N::Db> + Type<N::Db> + 'static,
{
    fn none<N, K>(_: &N) -> Option<K> {
        None
    }
    let parent_key = first.parent_key;
    let (first, second) = (first.relation, second.relation);
    let binding = if I::TABLE == P::TABLE || I::TABLE == N::TABLE {
        "__through"
    } else {
        I::TABLE
    };
    let (first, second) = (first.meta(), second.meta());
    Box::leak(Box::new(Definition::<P, N, K> {
        meta: Meta {
            name: spec.name,
            kind: spec.kind,
            parent_column: first.parent_column,
            related_column: second.related_column,
            pivot: Some(Pivot {
                table: I::TABLE,
                binding,
                parent: first.related_column,
                related: second.parent_column,
                columns: &[],
                required: &[],
                stamps: <() as JoinItem<N>>::stamps,
                decode: <() as JoinItem<N>>::decode,
                through: Some(Through {
                    filter: first.filter,
                    deleted_at: I::__DELETED_AT.filter(|_| !first.with_trashed),
                    related_filter: second.filter,
                    second: second.name,
                    morph: first.morph,
                }),
            }),
            filter: spec.filter,
            of_many: spec.of_many,
            morph: second.morph,
            with_trashed: second.with_trashed,
            slot: spec.slot,
            slot_ref: spec.slot_ref,
        },
        parent_key,
        related_key: none::<N, K>,
        assign: None,
        draft: None,
    }))
}

/// The columns a filter compares with a value (`col = value`), as defaults for creates through
/// the relation.
fn defaults_from<V: Clone>(
    condition: &ast::Condition<V>,
    table: &str,
    defaults: &mut Vec<(&'static str, ast::Expr<V>)>,
) {
    match condition {
        ast::Condition::All(conditions) => {
            for condition in conditions {
                defaults_from(condition, table, defaults);
            }
        }
        ast::Condition::Compare(ast::Expr::Column(column), Compare::Eq, value @ ast::Expr::Value(_))
            if column.table.as_deref() == Some(table) =>
        {
            if let Name::Borrowed(name) = column.name {
                defaults.push((name, value.clone()));
            }
        }
        _ => {}
    }
}

// Looking relations up.

/// The `TypeId` of a relation method, which `#[model]` matches. Not public API.
#[doc(hidden)]
pub fn type_id_of<F: 'static>(_: &F) -> TypeId {
    TypeId::of::<F>()
}

/// The relation whose method has the type `F`.
#[track_caller]
pub(crate) fn relation_of<M: Model, N: Model, F: 'static>() -> &'static dyn AnyRelation<M, N> {
    M::__relation(TypeId::of::<F>())
        .and_then(|relation| relation.downcast_ref::<&'static dyn AnyRelation<M, N>>())
        .copied()
        .unwrap_or_else(|| {
            panic!(
                "`{}` isn't a relation of `{}`: pass a relation method that `#[model]` generates, such as `{}::posts`",
                type_name::<F>(),
                M::NAME,
                M::NAME,
            )
        })
}

/// The relation of the method `method`. Not public API.
#[doc(hidden)]
#[track_caller]
pub fn relation_for<M: Model, Q: RelationQuery, F: Fn(&M) -> Q + 'static>(
    _method: &F,
) -> &'static dyn AnyRelation<M, Q::Related> {
    relation_of::<M, Q::Related, F>()
}

/// What a relation method returns: a model query, or a [`ManyToMany`](super::ManyToMany).
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't the query of a relation to one model",
    note = "a `MorphTo` relation's rows are in several tables, so `with_count` and the other aggregates don't take it"
)]
pub trait RelationQuery {
    /// The related model.
    type Related: Model;

    /// The query of the related models, to add clauses to: the query itself, or a
    /// [`ManyToMany`](super::ManyToMany)'s [`query`](super::ManyToMany::query).
    fn into_query(self) -> Builder<Self::Related, <Self::Related as Model>::Db>;
}

impl<N: Model> RelationQuery for Builder<N, N::Db> {
    type Related = N;

    #[inline]
    fn into_query(self) -> Builder<N, N::Db> {
        self
    }
}

/// A relation, named by the method `#[model]` generates for a relation field: `User::posts`.
///
/// Pass it to [`with`](Builder::with), [`has`](Builder::has) and the other relation methods,
/// or call these methods on it: `User::posts.with(Post::comments)`,
/// `User::posts.count().ge(3)`.
///
/// Every function from `&M` to a model query implements the trait, so the compiler checks the
/// models; a function that `#[model]` didn't generate for a relation panics when used.
pub trait Relation<M: Model>: Copy + 'static {
    /// The related model.
    type Related: Model;

    #[doc(hidden)]
    fn __relation(self) -> &'static dyn AnyRelation<M, Self::Related>;

    /// Loads this relation, and `relations` into each related model:
    /// `Post::comments.with(Comment::author)`.
    #[track_caller]
    fn with(self, relations: impl IntoEager<Self::Related>) -> Eager<M, Self::Related> {
        Eager::new(self.__relation()).with(relations)
    }

    /// Loads this relation with clauses for its query: filters, an order, and a limit, which
    /// applies to each parent's models (with `ROW_NUMBER()`: SQLite 3.25, MySQL 8.0 or MariaDB
    /// 10.2 at least).
    #[track_caller]
    fn query(
        self,
        clauses: impl FnOnce(
            Builder<Self::Related, <Self::Related as Model>::Db>,
        ) -> Builder<Self::Related, <Self::Related as Model>::Db>,
    ) -> Eager<M, Self::Related> {
        Eager::new(self.__relation()).query(clauses)
    }

    /// The condition that a model has a related row, as a correlated `EXISTS`.
    #[track_caller]
    fn exists(self) -> Condition<M::Db>
    where
        Self::Related: Model<Db = M::Db>,
    {
        exists::<M, Self::Related>(self.__relation(), model_query::<Self::Related>(), false)
    }

    /// The condition that a model has a related row matching `condition`.
    #[track_caller]
    fn exists_where(self, condition: impl IntoCondition<M::Db>) -> Condition<M::Db>
    where
        Self::Related: Model<Db = M::Db>,
    {
        exists::<M, Self::Related>(
            self.__relation(),
            model_query::<Self::Related>().filter(condition),
            false,
        )
    }

    /// The number of a model's related rows, to compare (`User::posts.count().ge(3)`) or order
    /// by.
    #[track_caller]
    fn count(self) -> RelationCount<M::Db>
    where
        Self::Related: Model<Db = M::Db>,
    {
        RelationCount(count_expr::<M, Self::Related>(
            self.__relation(),
            model_query::<Self::Related>(),
        ))
    }

    /// The number of a model's related rows matching `condition`.
    #[track_caller]
    fn count_where(self, condition: impl IntoCondition<M::Db>) -> RelationCount<M::Db>
    where
        Self::Related: Model<Db = M::Db>,
    {
        RelationCount(count_expr::<M, Self::Related>(
            self.__relation(),
            model_query::<Self::Related>().filter(condition),
        ))
    }
}

impl<M: Model, Q: RelationQuery, F: Fn(&M) -> Q + Copy + 'static> Relation<M> for F {
    type Related = Q::Related;

    #[track_caller]
    fn __relation(self) -> &'static dyn AnyRelation<M, Q::Related> {
        relation_of::<M, Q::Related, F>()
    }
}

/// A relation with clauses for its query and the relations to load into its models, from
/// [`Relation::with`] and [`Relation::query`].
pub struct Eager<M: Model, N: Model> {
    relation: &'static dyn AnyRelation<M, N>,
    query: Builder<N, N::Db>,
}

impl<M: Model, N: Model> Eager<M, N> {
    fn new(relation: &'static dyn AnyRelation<M, N>) -> Self {
        Self {
            relation,
            query: model_query::<N>(),
        }
    }

    /// Also loads `relations` into each related model.
    pub fn with(mut self, relations: impl IntoEager<N>) -> Self {
        self.query = self.query.with(relations);
        self
    }

    /// Adds clauses to the relation's query.
    pub fn query(mut self, clauses: impl FnOnce(Builder<N, N::Db>) -> Builder<N, N::Db>) -> Self {
        self.query = clauses(self.query);
        self
    }
}

impl<M: Model, N: Model> Clone for Eager<M, N> {
    fn clone(&self) -> Self {
        Self {
            relation: self.relation,
            query: self.query.clone(),
        }
    }
}

impl<M: Model, N: Model> fmt::Debug for Eager<M, N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Eager")
            .field("relation", &self.relation.meta().name)
            .field("query", &self.query)
            .finish()
    }
}

/// One relation, with or without clauses: a relation method (`User::posts`) or an [`Eager`]
/// (`User::posts.query(..)`).
pub trait IntoRelation<M: Model> {
    /// The related model.
    type Related: Model;

    #[doc(hidden)]
    fn __into_relation(self) -> Parts<M, Self::Related>;
}

impl<M: Model, Q: RelationQuery, F: Fn(&M) -> Q + Copy + 'static> IntoRelation<M> for F {
    type Related = Q::Related;

    #[track_caller]
    fn __into_relation(self) -> Parts<M, Q::Related> {
        (relation_of::<M, Q::Related, F>(), model_query::<Q::Related>())
    }
}

impl<M: Model, N: Model> IntoRelation<M> for Eager<M, N> {
    type Related = N;

    fn __into_relation(self) -> Parts<M, N> {
        (self.relation, self.query)
    }
}

/// Relations to eager-load: one, or a tuple of them.
pub trait IntoEager<M: Model> {
    #[doc(hidden)]
    fn __into_eager(self, loaders: &mut Vec<Rc<dyn Loader<M>>>);
}

fn eager<M: Model, R: IntoRelation<M>>(relation: R, loaders: &mut Vec<Rc<dyn Loader<M>>>) {
    let (relation, query) = relation.__into_relation();
    loaders.push(Rc::new(Eager { relation, query }));
}

/// What a relation method returns, as eager loading reads it: a model query, a
/// [`ManyToMany`](super::ManyToMany), or a [`MorphQuery`](super::MorphQuery). Not public API.
#[doc(hidden)]
pub trait EagerMethod<M: Model> {
    /// Adds the loader of the relation method `F`.
    fn __eager<F: 'static>(loaders: &mut Vec<Rc<dyn Loader<M>>>);
}

impl<M: Model, Q: RelationQuery> EagerMethod<M> for Q {
    #[track_caller]
    fn __eager<F: 'static>(loaders: &mut Vec<Rc<dyn Loader<M>>>) {
        let relation = relation_of::<M, Q::Related, F>();
        loaders.push(Rc::new(Eager {
            relation,
            query: model_query::<Q::Related>(),
        }));
    }
}

impl<M: Model, E: Morph> EagerMethod<M> for MorphQuery<M, E> {
    #[track_caller]
    fn __eager<F: 'static>(loaders: &mut Vec<Rc<dyn Loader<M>>>) {
        super::morph::eager::<M, E, F>(loaders);
    }
}

impl<M: Model, Q: EagerMethod<M>, F: Fn(&M) -> Q + Copy + 'static> IntoEager<M> for F {
    #[track_caller]
    fn __into_eager(self, loaders: &mut Vec<Rc<dyn Loader<M>>>) {
        Q::__eager::<F>(loaders);
    }
}

impl<M: Model, N: Model> IntoEager<M> for Eager<M, N> {
    fn __into_eager(self, loaders: &mut Vec<Rc<dyn Loader<M>>>) {
        eager(self, loaders);
    }
}

/// A relation to check for related rows in [`has`](Builder::has) and the other conditions: a
/// relation method (`User::posts`), an [`Eager`] (`User::posts.query(..)`), or one type of a
/// `MorphTo` (`Comment::commentable.of::<Post>()`).
pub trait IntoExists<M: Model> {
    #[doc(hidden)]
    fn __exists(self, condition: Option<Condition<M::Db>>, negated: bool) -> Condition<M::Db>;
}

/// What a relation method returns, as conditions read it. Not public API.
#[doc(hidden)]
pub trait ExistsMethod<M: Model> {
    fn __exists<F: 'static>(condition: Option<Condition<M::Db>>, negated: bool) -> Condition<M::Db>;
}

impl<M: Model, Q: RelationQuery> ExistsMethod<M> for Q
where
    Q::Related: Model<Db = M::Db>,
{
    #[track_caller]
    fn __exists<F: 'static>(condition: Option<Condition<M::Db>>, negated: bool) -> Condition<M::Db> {
        let relation = relation_of::<M, Q::Related, F>();
        let mut query = model_query::<Q::Related>();
        if let Some(condition) = condition {
            query = query.filter(condition);
        }
        exists(relation, query, negated)
    }
}

impl<M: Model, E: Morph> ExistsMethod<M> for MorphQuery<M, E> {
    #[track_caller]
    fn __exists<F: 'static>(condition: Option<Condition<M::Db>>, negated: bool) -> Condition<M::Db> {
        super::morph::exists(super::morph::morph_of::<M, E, F>(), None, condition, negated)
    }
}

impl<M: Model, Q: ExistsMethod<M>, F: Fn(&M) -> Q + Copy + 'static> IntoExists<M> for F {
    #[track_caller]
    fn __exists(self, condition: Option<Condition<M::Db>>, negated: bool) -> Condition<M::Db> {
        Q::__exists::<F>(condition, negated)
    }
}

impl<M: Model, N: Model<Db = M::Db>> IntoExists<M> for Eager<M, N> {
    fn __exists(self, condition: Option<Condition<M::Db>>, negated: bool) -> Condition<M::Db> {
        let mut query = self.query;
        if let Some(condition) = condition {
            query = query.filter(condition);
        }
        exists(self.relation, query, negated)
    }
}

impl<M: Model, E: Morph, T: MorphOf<E>> IntoExists<M> for MorphOfType<M, E, T> {
    fn __exists(self, condition: Option<Condition<M::Db>>, negated: bool) -> Condition<M::Db> {
        let condition = match condition {
            Some(condition) => self.exists_where(condition),
            None => self.exists(),
        };
        if negated { !condition } else { condition }
    }
}

/// Relations to count or check: one, or a tuple of them.
pub trait IntoCount<M: Model> {
    #[doc(hidden)]
    fn __into_counts(self, tally: Tally, loaders: &mut Vec<Rc<dyn Loader<M>>>);
}

/// What a relation aggregate reads: the number of related rows, or whether there are any. Not
/// public API.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tally {
    Count,
    Exists,
}

impl<M: Model, Q: RelationQuery, F: Fn(&M) -> Q + Copy + 'static> IntoCount<M> for F
where
    Q::Related: Model<Db = M::Db>,
{
    #[track_caller]
    fn __into_counts(self, tally: Tally, loaders: &mut Vec<Rc<dyn Loader<M>>>) {
        counts(self, tally, loaders);
    }
}

impl<M: Model, N: Model<Db = M::Db>> IntoCount<M> for Eager<M, N> {
    fn __into_counts(self, tally: Tally, loaders: &mut Vec<Rc<dyn Loader<M>>>) {
        counts(self, tally, loaders);
    }
}

#[track_caller]
fn counts<M: Model, R: IntoRelation<M>>(relation: R, tally: Tally, loaders: &mut Vec<Rc<dyn Loader<M>>>)
where
    R::Related: Model<Db = M::Db>,
{
    let (relation, query) = relation.__into_relation();
    let loader: Aggregated<M, R::Related> = match tally {
        Tally::Exists => Aggregated {
            relation,
            expr: exists_value::<M, R::Related>(relation, query),
            key: Rc::from("exists"),
            decode: decode_exists::<M::Db>,
        },
        Tally::Count => Aggregated {
            relation,
            expr: count_expr::<M, R::Related>(relation, query),
            key: Rc::from("count"),
            decode: decode_count::<M::Db>,
        },
    };
    loaders.push(Rc::new(loader));
}

macro_rules! tuples {
    ($($name:ident)+) => {
        impl<M: Model, $($name: IntoEager<M>),+> IntoEager<M> for ($($name,)+) {
            #[allow(non_snake_case, reason = "the bindings are named after their types")]
            #[track_caller]
            fn __into_eager(self, loaders: &mut Vec<Rc<dyn Loader<M>>>) {
                let ($($name,)+) = self;
                $($name.__into_eager(loaders);)+
            }
        }

        impl<M: Model, $($name: IntoCount<M>),+> IntoCount<M> for ($($name,)+) {
            #[allow(non_snake_case, reason = "the bindings are named after their types")]
            #[track_caller]
            fn __into_counts(self, tally: Tally, loaders: &mut Vec<Rc<dyn Loader<M>>>) {
                let ($($name,)+) = self;
                $($name.__into_counts(tally, loaders);)+
            }
        }
    };
}

tuples!(A);
tuples!(A B);
tuples!(A B C);
tuples!(A B C D);
tuples!(A B C D E);
tuples!(A B C D E F);
tuples!(A B C D E F G);
tuples!(A B C D E F G H);

// Conditions and aggregates over relations.

fn subquery<V>(select: Select<V>) -> ast::Expr<V> {
    ast::Expr::Subquery(Box::new(ast::Query::Select(Box::new(select))))
}

fn exists<M: Model, N: Model<Db = M::Db>>(
    relation: &'static dyn AnyRelation<M, N>,
    query: Builder<N, N::Db>,
    negated: bool,
) -> Condition<M::Db> {
    let mut select = relation.correlated(query, M::TABLE);
    select.limit = None;
    select.offset = None;
    Condition(ast::Condition::Exists {
        query: Box::new(ast::Query::Select(Box::new(select))),
        negated,
    })
}

fn exists_value<M: Model, N: Model<Db = M::Db>>(
    relation: &'static dyn AnyRelation<M, N>,
    query: Builder<N, N::Db>,
) -> ast::Expr<Value<M::Db>> {
    ast::Expr::Case(
        vec![(exists(relation, query, false).0, ast::Expr::Value(M::Db::int(1)))],
        Some(Box::new(ast::Expr::Value(M::Db::int(0)))),
    )
}

fn aggregate_expr<M: Model, N: Model<Db = M::Db>>(
    relation: &'static dyn AnyRelation<M, N>,
    query: Builder<N, N::Db>,
    expr: ast::Expr<Value<M::Db>>,
) -> ast::Expr<Value<M::Db>> {
    let mut select = relation.correlated(query, M::TABLE);
    let selected = select.from.as_ref().map(|source| source.binding().to_owned());
    let mut expr = expr;
    if let Some(selected) = selected
        && selected != N::TABLE
    {
        expr.rename_table(N::TABLE, &selected);
    }
    select.columns = vec![selection(expr, None)];
    select.limit = None;
    select.offset = None;
    subquery(select)
}

fn count_expr<M: Model, N: Model<Db = M::Db>>(
    relation: &'static dyn AnyRelation<M, N>,
    query: Builder<N, N::Db>,
) -> ast::Expr<Value<M::Db>> {
    aggregate_expr(
        relation,
        query,
        ast::Expr::Cast(
            Box::new(ast::Expr::Aggregate(Aggregate::Count, Box::new(ast::Expr::All(None)))),
            Cast::BigInt,
        ),
    )
}

fn decode_count<DB: Backend>(
    row: &Row<DB>,
    name: &str,
) -> std::result::Result<Rc<dyn AggregateValue>, samavaya_db::Error> {
    let count = DB::get_i64(row, name)?;
    Ok(Rc::new(u64::try_from(count).unwrap_or(0)))
}

fn decode_exists<DB: Backend>(
    row: &Row<DB>,
    name: &str,
) -> std::result::Result<Rc<dyn AggregateValue>, samavaya_db::Error> {
    let exists = DB::get_i64(row, name)?;
    Ok(Rc::new(exists == 1))
}

fn decode_value<DB: Backend, T>(
    row: &Row<DB>,
    name: &str,
) -> std::result::Result<Rc<dyn AggregateValue>, samavaya_db::Error>
where
    T: for<'r> Decode<'r, DB> + Type<DB> + AggregateValue,
{
    let value: T = DB::get(row, name)?;
    Ok(Rc::new(value))
}

/// The number of related rows, as a correlated subquery: compare it with a number, or order
/// by it.
pub struct RelationCount<DB: Backend>(ast::Expr<Value<DB>>);

impl<DB: Backend> fmt::Debug for RelationCount<DB> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("RelationCount").field(&self.0).finish()
    }
}

impl<DB: Backend> RelationCount<DB> {
    fn compare(self, op: Compare, count: i64) -> Condition<DB> {
        Condition(ast::Condition::Compare(self.0, op, ast::Expr::Value(DB::int(count))))
    }

    /// `count = n`.
    pub fn eq(self, count: i64) -> Condition<DB> {
        self.compare(Compare::Eq, count)
    }

    /// `count <> n`.
    pub fn ne(self, count: i64) -> Condition<DB> {
        self.compare(Compare::Ne, count)
    }

    /// `count < n`.
    pub fn lt(self, count: i64) -> Condition<DB> {
        self.compare(Compare::Lt, count)
    }

    /// `count <= n`.
    pub fn le(self, count: i64) -> Condition<DB> {
        self.compare(Compare::Le, count)
    }

    /// `count > n`.
    pub fn gt(self, count: i64) -> Condition<DB> {
        self.compare(Compare::Gt, count)
    }

    /// `count >= n`.
    pub fn ge(self, count: i64) -> Condition<DB> {
        self.compare(Compare::Ge, count)
    }

    /// `count BETWEEN low AND high`, inclusive.
    pub fn between(self, low: i64, high: i64) -> Condition<DB> {
        Condition(ast::Condition::Between {
            expr: self.0,
            low: ast::Expr::Value(DB::int(low)),
            high: ast::Expr::Value(DB::int(high)),
            negated: false,
        })
    }

    /// Orders by the count, ascending.
    pub fn asc(self) -> Order<DB> {
        Expr(self.0).asc()
    }

    /// Orders by the count, descending.
    pub fn desc(self) -> Order<DB> {
        Expr(self.0).desc()
    }

    /// The count as an untyped expression, for selections.
    pub fn expr(self) -> Expr<DB> {
        Expr(self.0)
    }
}

impl<DB: Backend> IntoOrder<DB> for RelationCount<DB> {
    fn into_order(self) -> Order<DB> {
        self.asc()
    }
}

// Loading.

/// Loads relations or aggregates into models. Not public API.
#[doc(hidden)]
pub trait Loader<M> {
    /// Adds what this loader reads from the query's own rows to `select`; false if it loads
    /// with separate queries instead.
    fn prepare(&self, select: &mut Select<Value<M::Db>>, index: usize) -> bool
    where
        M: Model;

    /// Reads what [`prepare`](Self::prepare) added from the query's rows.
    #[allow(
        clippy::ptr_arg,
        reason = "the rows are downcast to the related backend's, which needs a sized type"
    )]
    fn read<'a>(&'a self, models: &'a mut [M], rows: &'a Vec<Row<M::Db>>, index: usize) -> Boxed<'a, Result<()>>
    where
        M: Model;

    /// Loads with separate queries (into the models that lack it, when `missing`).
    fn load<'a>(&'a self, models: &'a mut [M], missing: bool) -> Boxed<'a, Result<()>>
    where
        M: Model;
}

/// Runs `loaders` on `models` with separate queries.
async fn run<M: Model>(models: &mut [M], loaders: &[Rc<dyn Loader<M>>], missing: bool) -> Result<()> {
    if models.is_empty() {
        return Ok(());
    }
    for loader in loaders {
        loader.load(models, missing).await?;
    }
    Ok(())
}

impl<M: Model, N: Model> Loader<M> for Eager<M, N> {
    fn prepare(&self, select: &mut Select<Value<M::Db>>, index: usize) -> bool {
        // One-to-one relations on the same connection and backend load through a join.
        let joinable = self.relation.meta().kind.is_one()
            && self.relation.meta().pivot.as_ref().is_none()
            && TypeId::of::<N::Db>() == TypeId::of::<M::Db>()
            && N::CONNECTION == M::CONNECTION
            && select.group_by.is_empty()
            && matches!(select.distinct, Distinct::No)
            && self.query.select.joins.is_empty();
        if !joinable {
            return false;
        }
        let Some(parent) = select.from.as_ref().map(|source| source.binding().to_owned()) else {
            return false;
        };
        let Some(select) = (select as &mut dyn Any).downcast_mut::<Select<Value<N::Db>>>() else {
            return false;
        };

        let alias = format!("__e{index}");
        self.relation
            .join(select, JoinKind::Left, Some(&alias), Some(&self.query), &parent);
        for column in N::__COLUMNS {
            select
                .columns
                .push(selection(column_in(&alias, column), Some(format!("{alias}_{column}"))));
        }
        true
    }

    fn read<'a>(&'a self, models: &'a mut [M], rows: &'a Vec<Row<M::Db>>, index: usize) -> Boxed<'a, Result<()>> {
        Box::pin(async move {
            let rows = (rows as &dyn Any)
                .downcast_ref::<Vec<Row<N::Db>>>()
                .expect("a joined relation shares the parent's backend");
            let prefix = format!("__e{index}_");
            self.relation.read_joined(models, rows, &prefix, &self.query).await
        })
    }

    fn load<'a>(&'a self, models: &'a mut [M], missing: bool) -> Boxed<'a, Result<()>> {
        self.relation.load(models, &self.query, missing)
    }
}

/// An aggregate of a relation, read as a correlated subquery.
struct Aggregated<M: Model, N: Model> {
    relation: &'static dyn AnyRelation<M, N>,
    /// The subquery, correlated with `M`'s table.
    expr: ast::Expr<Value<M::Db>>,
    key: Rc<str>,
    decode: DecodeValue<M::Db>,
}

impl<M: Model, N: Model> Loader<M> for Aggregated<M, N> {
    fn prepare(&self, select: &mut Select<Value<M::Db>>, index: usize) -> bool {
        if select.from.as_ref().map(ast::Source::binding) != Some(M::TABLE) {
            return false;
        }
        select
            .columns
            .push(selection(self.expr.clone(), Some(format!("__a{index}"))));
        true
    }

    fn read<'a>(&'a self, models: &'a mut [M], rows: &'a Vec<Row<M::Db>>, index: usize) -> Boxed<'a, Result<()>> {
        Box::pin(async move {
            let alias = format!("__a{index}");
            for (model, row) in models.iter_mut().zip(rows) {
                let value = (self.decode)(row, &alias)?;
                self.relation
                    .meta()
                    .slot(model)
                    .set_aggregate(self.relation.meta().name, self.key.clone(), value);
            }
            Ok(())
        })
    }

    fn load<'a>(&'a self, models: &'a mut [M], _missing: bool) -> Boxed<'a, Result<()>> {
        Box::pin(async move {
            let mut keys = Vec::new();
            let mut seen = HashSet::new();
            for model in models.iter() {
                let key = model.key();
                if seen.insert(key.clone()) {
                    keys.push(key);
                }
            }

            let mut values = HashMap::new();
            for chunk in keys.chunks(M::Db::key_chunk()) {
                let mut query = with_trashed::<M>();
                query
                    .select
                    .filter
                    .push(keys_in(M::key_column().expr::<M::Db>().0, chunk));
                query
                    .select
                    .columns
                    .push(selection(self.expr.clone(), Some("__a".to_owned())));
                for row in query.rows().await? {
                    let model = M::__from_row(&row)?;
                    values.insert(model.key(), (self.decode)(&row, "__a")?);
                }
            }

            for model in models.iter_mut() {
                if let Some(value) = values.get(&model.key()) {
                    self.relation.meta().slot(model).set_aggregate(
                        self.relation.meta().name,
                        self.key.clone(),
                        value.clone(),
                    );
                }
            }
            Ok(())
        })
    }
}

/// What a model query's reader plans to load.
struct Plan<M: Model> {
    loaders: Vec<(Rc<dyn Loader<M>>, Option<usize>)>,
}

fn prepare<M: Model, DB: Backend>(query: &Builder<M, DB>, select: Option<&mut Select<Value<DB>>>) -> Rc<dyn Any> {
    let mut select = select.and_then(|select| (select as &mut dyn Any).downcast_mut::<Select<Value<M::Db>>>());
    let loaders = query
        .eager
        .clone()
        .into_iter()
        .enumerate()
        .map(|(index, loader)| {
            let reads_rows = select
                .as_deref_mut()
                .is_some_and(|select| loader.prepare(select, index));
            (loader, reads_rows.then_some(index))
        })
        .collect();
    Rc::new(Plan::<M> { loaders })
}

#[allow(
    clippy::ptr_arg,
    reason = "the rows are downcast to the model backend's, which needs a sized type"
)]
fn finish<'a, M: Model, DB: Backend>(
    plan: &'a dyn Any,
    models: &'a mut [M],
    rows: &'a Vec<Row<DB>>,
) -> Boxed<'a, Result<()>> {
    Box::pin(async move {
        let plan = plan
            .downcast_ref::<Plan<M>>()
            .expect("a model query's plan comes from its reader");
        if models.is_empty() {
            return Ok(());
        }
        let rows = (rows as &dyn Any).downcast_ref::<Vec<Row<M::Db>>>();
        for (loader, index) in &plan.loaders {
            match (index, rows) {
                (Some(index), Some(rows)) => loader.read(models, rows, *index).await?,
                _ => loader.load(models, false).await?,
            }
        }
        Ok(())
    })
}

/// The reader of `M`'s queries. Not public API.
#[doc(hidden)]
pub fn reader<M: Model, DB: Backend>() -> crate::db::__private::Reader<M, DB> {
    crate::db::__private::Reader {
        prepare: prepare::<M, DB>,
        finish: finish::<M, DB>,
        key: (M::TABLE, M::KEY),
    }
}

/// The models a model query returns, with the relations it loads.
pub(crate) async fn get_models<M: Model>(query: &Builder<M, M::Db>) -> Result<Vec<M>> {
    query
        .read_records(query.select.clone(), Some(reader::<M, M::Db>()), M::__from_row)
        .await
}

// Relation methods on model queries.

impl<M: Model> Builder<M, M::Db> {
    fn push_loaders(mut self, loaders: Vec<Rc<dyn Loader<M>>>) -> Self {
        self.eager.extend(loaders);
        self
    }

    /// Eager-loads relations into the models the query returns: one, such as `Post::user`, a
    /// constrained or nested one (`User::posts.with(Post::comments)`), or a tuple of them.
    ///
    /// One-to-one relations load through a `LEFT JOIN` in this query; the others with one
    /// batched query each, after it.
    #[track_caller]
    pub fn with(self, relations: impl IntoEager<M>) -> Self {
        let mut loaders = Vec::new();
        relations.__into_eager(&mut loaders);
        self.push_loaders(loaders)
    }

    /// Counts each model's related rows, read with `count()` on the relation field.
    #[track_caller]
    pub fn with_count(self, relations: impl IntoCount<M>) -> Self {
        let mut loaders = Vec::new();
        relations.__into_counts(Tally::Count, &mut loaders);
        self.push_loaders(loaders)
    }

    /// Checks whether each model has related rows, read with `exists()` on the relation field.
    #[track_caller]
    pub fn with_exists(self, relations: impl IntoCount<M>) -> Self {
        let mut loaders = Vec::new();
        relations.__into_counts(Tally::Exists, &mut loaders);
        self.push_loaders(loaders)
    }

    fn with_aggregate<R: IntoRelation<M>>(
        self,
        relation: R,
        expr: ast::Expr<Value<M::Db>>,
        key: String,
        decode: DecodeValue<M::Db>,
    ) -> Self
    where
        R::Related: Model<Db = M::Db>,
    {
        let (relation, query) = relation.__into_relation();
        let loader = Aggregated {
            relation,
            expr: aggregate_expr::<M, R::Related>(relation, query, expr),
            key: Rc::from(key),
            decode,
        };
        self.push_loaders(vec![Rc::new(loader)])
    }

    /// Sums `column` over each model's related rows, read with `sum(column)` on the relation
    /// field: zero when there are none. The sum widens as [`Typed::sum`](crate::db::Typed::sum)
    /// does: an `i64` for an integer column, an `f64` for a float column and the decimal type
    /// itself for a decimal column.
    #[track_caller]
    pub fn with_sum<R, C, T>(self, relation: R, column: Column<C, T>) -> Self
    where
        R: IntoRelation<M>,
        R::Related: Model<Db = M::Db>,
        T: Nullable,
        T::Inner: Numeric,
        <T::Inner as Numeric>::Sum: for<'r> Decode<'r, M::Db> + Type<M::Db> + AggregateValue,
    {
        let mut sum = ast::Expr::Function(
            ast::Function::Coalesce,
            vec![
                ast::Expr::Aggregate(Aggregate::Sum, Box::new(column.expr::<M::Db>().0)),
                ast::Expr::Value(M::Db::int(0)),
            ],
        );
        if let Some(cast) = sum_cast::<T::Inner>() {
            sum = ast::Expr::Cast(Box::new(sum), cast);
        }
        self.with_aggregate(
            relation,
            sum,
            aggregate_key("sum", column),
            decode_value::<M::Db, <T::Inner as Numeric>::Sum>,
        )
    }

    /// Averages `column` over each model's related rows, read with `avg(column)` on the
    /// relation field.
    #[track_caller]
    pub fn with_avg<R, C, T>(self, relation: R, column: Column<C, T>) -> Self
    where
        R: IntoRelation<M>,
        R::Related: Model<Db = M::Db>,
        Option<f64>: for<'r> Decode<'r, M::Db> + Type<M::Db>,
    {
        let avg = ast::Expr::Cast(
            Box::new(ast::Expr::Aggregate(Aggregate::Avg, Box::new(column.expr::<M::Db>().0))),
            Cast::Double,
        );
        self.with_aggregate(
            relation,
            avg,
            aggregate_key("avg", column),
            decode_value::<M::Db, Option<f64>>,
        )
    }

    /// The largest value of `column` among each model's related rows, read with `max(column)`
    /// on the relation field.
    #[track_caller]
    pub fn with_max<R, C, T>(self, relation: R, column: Column<C, T>) -> Self
    where
        R: IntoRelation<M>,
        R::Related: Model<Db = M::Db>,
        T: Extreme,
        Option<T::Value>: for<'r> Decode<'r, M::Db> + Type<M::Db> + AggregateValue,
    {
        let max = ast::Expr::Aggregate(Aggregate::Max, Box::new(column.expr::<M::Db>().0));
        self.with_aggregate(
            relation,
            max,
            aggregate_key("max", column),
            decode_value::<M::Db, Option<T::Value>>,
        )
    }

    /// The smallest value of `column` among each model's related rows, read with `min(column)`
    /// on the relation field.
    #[track_caller]
    pub fn with_min<R, C, T>(self, relation: R, column: Column<C, T>) -> Self
    where
        R: IntoRelation<M>,
        R::Related: Model<Db = M::Db>,
        T: Extreme,
        Option<T::Value>: for<'r> Decode<'r, M::Db> + Type<M::Db> + AggregateValue,
    {
        let min = ast::Expr::Aggregate(Aggregate::Min, Box::new(column.expr::<M::Db>().0));
        self.with_aggregate(
            relation,
            min,
            aggregate_key("min", column),
            decode_value::<M::Db, Option<T::Value>>,
        )
    }

    /// Keeps the models that have a related row: `User::query().has(User::posts)`. A
    /// constrained relation (`User::posts.query(..)`) counts only the rows its filters match.
    #[track_caller]
    pub fn has<R: IntoExists<M>>(self, relation: R) -> Self {
        self.filter(relation.__exists(None, false))
    }

    /// Keeps the models that have a related row matching `condition`.
    #[track_caller]
    pub fn has_where<R: IntoExists<M>>(self, relation: R, condition: impl IntoCondition<M::Db>) -> Self {
        self.filter(relation.__exists(Some(condition.into_condition()), false))
    }

    /// Keeps the models that have a related row, and eager-loads the relation:
    /// `User::query().with_required(User::published_posts)`. A relation's `filter`, and the
    /// clauses of a constrained relation (`User::posts.query(..)`), apply to both.
    #[track_caller]
    pub fn with_required<R: IntoRelation<M>>(self, relation: R) -> Self
    where
        R::Related: Model<Db = M::Db>,
    {
        let (relation, query) = relation.__into_relation();
        let eager = Eager { relation, query };
        self.has(eager.clone()).with(eager)
    }

    /// Keeps the models that have a related row matching `condition`, and eager-loads only the
    /// related rows that match it.
    #[track_caller]
    pub fn with_required_where<R: IntoRelation<M>>(self, relation: R, condition: impl IntoCondition<M::Db>) -> Self
    where
        R::Related: Model<Db = M::Db>,
    {
        let (relation, query) = relation.__into_relation();
        let eager = Eager {
            relation,
            query: query.filter(condition),
        };
        self.has(eager.clone()).with(eager)
    }

    /// Keeps the models that have no related row.
    #[track_caller]
    pub fn doesnt_have<R: IntoExists<M>>(self, relation: R) -> Self {
        self.filter(relation.__exists(None, true))
    }

    /// Keeps the models that have no related row matching `condition`.
    #[track_caller]
    pub fn doesnt_have_where<R: IntoExists<M>>(self, relation: R, condition: impl IntoCondition<M::Db>) -> Self {
        self.filter(relation.__exists(Some(condition.into_condition()), true))
    }

    fn join_related_with<R: IntoRelation<M>>(mut self, relation: R, kind: JoinKind) -> Self
    where
        R::Related: Model<Db = M::Db>,
    {
        let (relation, query) = relation.__into_relation();
        let parent = self
            .select
            .from
            .as_ref()
            .map_or_else(|| M::TABLE.to_owned(), |source| source.binding().to_owned());
        let constraint = (!query.select.filter.is_empty()).then_some(&query);
        relation.join(&mut self.select, kind, None, constraint, &parent);
        self
    }

    /// Joins the related table through the relation, so its columns can be filtered on, sorted
    /// by and selected: `Post::query().join_relation(Post::user).filter(User::active.eq(true))`.
    /// A many-to-many relation joins its join table too.
    #[track_caller]
    pub fn join_relation<R: IntoRelation<M>>(self, relation: R) -> Self
    where
        R::Related: Model<Db = M::Db>,
    {
        self.join_related_with(relation, JoinKind::Inner)
    }

    /// Like [`join_relation`](Self::join_relation), keeping the models without a related row.
    #[track_caller]
    pub fn left_join_relation<R: IntoRelation<M>>(self, relation: R) -> Self
    where
        R::Related: Model<Db = M::Db>,
    {
        self.join_related_with(relation, JoinKind::Left)
    }
}

// Loading into models already fetched.

/// Loads relations and aggregates into models already fetched: a model, a slice or a `Vec`
/// of them, or the loaded models of a relation field (`user.posts.load(..)`).
#[allow(async_fn_in_trait, reason = "futures are not `Send` on karmaio")]
pub trait Load<M: Model> {
    /// The models to load into.
    #[doc(hidden)]
    fn __models(&mut self) -> &mut [M];

    /// Loads `relations`, replacing what was loaded before.
    ///
    /// # Errors
    ///
    /// Returns an error if a query fails, or a required related model is missing.
    async fn load(&mut self, relations: impl IntoEager<M>) -> Result<()> {
        let mut loaders = Vec::new();
        relations.__into_eager(&mut loaders);
        run(self.__models(), &loaders, false).await
    }

    /// Loads `relations` into the models that don't have them loaded, and nested relations
    /// into the related models that lack them.
    ///
    /// # Errors
    ///
    /// Returns an error if a query fails, or a required related model is missing.
    async fn load_missing(&mut self, relations: impl IntoEager<M>) -> Result<()> {
        let mut loaders = Vec::new();
        relations.__into_eager(&mut loaders);
        run(self.__models(), &loaders, true).await
    }

    /// Counts the related rows, as [`with_count`](Builder::with_count) does.
    ///
    /// # Errors
    ///
    /// Returns an error if a query fails.
    async fn load_count(&mut self, relations: impl IntoCount<M>) -> Result<()> {
        let mut loaders = Vec::new();
        relations.__into_counts(Tally::Count, &mut loaders);
        run(self.__models(), &loaders, false).await
    }

    /// Checks for related rows, as [`with_exists`](Builder::with_exists) does.
    ///
    /// # Errors
    ///
    /// Returns an error if a query fails.
    async fn load_exists(&mut self, relations: impl IntoCount<M>) -> Result<()> {
        let mut loaders = Vec::new();
        relations.__into_counts(Tally::Exists, &mut loaders);
        run(self.__models(), &loaders, false).await
    }

    /// Sums a column of the related rows, as [`with_sum`](Builder::with_sum) does.
    ///
    /// # Errors
    ///
    /// Returns an error if a query fails.
    async fn load_sum<R, C, T>(&mut self, relation: R, column: Column<C, T>) -> Result<()>
    where
        R: IntoRelation<M>,
        R::Related: Model<Db = M::Db>,
        T: Nullable,
        T::Inner: Numeric,
        <T::Inner as Numeric>::Sum: for<'r> Decode<'r, M::Db> + Type<M::Db> + AggregateValue,
    {
        let query = with_trashed::<M>().with_sum(relation, column);
        run(self.__models(), &query.eager, false).await
    }

    /// Averages a column of the related rows, as [`with_avg`](Builder::with_avg) does.
    ///
    /// # Errors
    ///
    /// Returns an error if a query fails.
    async fn load_avg<R, C, T>(&mut self, relation: R, column: Column<C, T>) -> Result<()>
    where
        R: IntoRelation<M>,
        R::Related: Model<Db = M::Db>,
        Option<f64>: for<'r> Decode<'r, M::Db> + Type<M::Db>,
    {
        let query = with_trashed::<M>().with_avg(relation, column);
        run(self.__models(), &query.eager, false).await
    }

    /// The largest value of a column of the related rows, as [`with_max`](Builder::with_max)
    /// reads it.
    ///
    /// # Errors
    ///
    /// Returns an error if a query fails.
    async fn load_max<R, C, T>(&mut self, relation: R, column: Column<C, T>) -> Result<()>
    where
        R: IntoRelation<M>,
        R::Related: Model<Db = M::Db>,
        T: Extreme,
        Option<T::Value>: for<'r> Decode<'r, M::Db> + Type<M::Db> + AggregateValue,
    {
        let query = with_trashed::<M>().with_max(relation, column);
        run(self.__models(), &query.eager, false).await
    }

    /// The smallest value of a column of the related rows, as [`with_min`](Builder::with_min)
    /// reads it.
    ///
    /// # Errors
    ///
    /// Returns an error if a query fails.
    async fn load_min<R, C, T>(&mut self, relation: R, column: Column<C, T>) -> Result<()>
    where
        R: IntoRelation<M>,
        R::Related: Model<Db = M::Db>,
        T: Extreme,
        Option<T::Value>: for<'r> Decode<'r, M::Db> + Type<M::Db> + AggregateValue,
    {
        let query = with_trashed::<M>().with_min(relation, column);
        run(self.__models(), &query.eager, false).await
    }
}

impl<M: Model> Load<M> for M {
    fn __models(&mut self) -> &mut [M] {
        std::slice::from_mut(self)
    }
}

impl<M: Model> Load<M> for [M] {
    fn __models(&mut self) -> &mut [M] {
        self
    }
}

impl<M: Model> Load<M> for Vec<M> {
    fn __models(&mut self) -> &mut [M] {
        self
    }
}

impl<M: Model> Load<M> for HasMany<M> {
    #[track_caller]
    fn __models(&mut self) -> &mut [M] {
        self
    }
}

// Assigning a `belongs_to`.

/// A `belongs_to` relation field in [`update!`](super::update) and [`create!`](super::create).
/// Not public API.
#[doc(hidden)]
pub struct Parent<M: Model, N: Model> {
    relation: fn() -> &'static dyn AnyRelation<M, N>,
}

impl<M: Model, N: Model> Parent<M, N> {
    pub const fn new(relation: fn() -> &'static dyn AnyRelation<M, N>) -> Self {
        Self { relation }
    }

    pub(crate) fn relation(&self) -> &'static dyn AnyRelation<M, N> {
        (self.relation)()
    }
}

impl<M: Model, N: Model> Clone for Parent<M, N> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<M: Model, N: Model> Copy for Parent<M, N> {}

/// A value assigned to a `belongs_to`: `&user`, or `None` (`Option<&User>`) when its foreign key
/// is nullable.
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a `{N}` that exists",
    label = "expected a `&{N}`",
    note = "only a create makes its parents; in an update, create the `{N}` first and pass a `&` to it"
)]
pub trait ParentValue<N: Model>: NewParent<N> {
    #[doc(hidden)]
    fn __parent(self) -> Option<N>;
}

/// What a create sets a `belongs_to` to: a [`ParentValue`], or something that creates the
/// parent first. Not public API.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be the `{N}` this relation refers to",
    label = "expected a `&{N}`, a create of one, or a factory of one",
    note = "to create several related models with a builder, use `children(relation, creates)`"
)]
pub trait NewParent<N: Model> {
    fn __assign_parent<M: Model>(self, relation: &'static dyn AnyRelation<M, N>) -> super::write::Assigned<M>;
}

impl<N: Model> NewParent<N> for &N {
    fn __assign_parent<M: Model>(self, relation: &'static dyn AnyRelation<M, N>) -> super::write::Assigned<M> {
        super::write::parent(relation, self.__parent())
    }
}

impl<N: Model> NewParent<N> for Option<&N> {
    fn __assign_parent<M: Model>(self, relation: &'static dyn AnyRelation<M, N>) -> super::write::Assigned<M> {
        super::write::parent(relation, self.__parent())
    }
}

impl<N: Model, J> NewParent<N> for &Joined<N, J> {
    fn __assign_parent<M: Model>(self, relation: &'static dyn AnyRelation<M, N>) -> super::write::Assigned<M> {
        super::write::parent(relation, self.__parent())
    }
}

impl<N: Model> ParentValue<N> for &N {
    fn __parent(self) -> Option<N> {
        Some(self.clone())
    }
}

impl<N: Model> ParentValue<N> for Option<&N> {
    fn __parent(self) -> Option<N> {
        self.cloned()
    }
}

impl<N: Model, J> ParentValue<N> for &Joined<N, J> {
    fn __parent(self) -> Option<N> {
        Some(self.model.clone())
    }
}
