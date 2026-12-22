//! Polymorphic relations: the `#[derive(Morph)]` enum of the models a `MorphTo`
//! relation can point to, the `MorphType` column naming one of them, and `MorphTo` itself.

use std::any::{Any, TypeId};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::hash::Hash;
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};
use std::rc::Rc;

use samavaya_db::encode::IsNull;
use samavaya_db::error::BoxDynError;
use samavaya_db::{Database, Decode, Encode, Type};

use super::relation::{IntoEager, Loader, Row, get_models, keys_in};
use super::write::{Assigned, DraftValue};
use super::{Model, query as model_query, remove_trashed_filter};
use crate::backend::Backend;
use crate::backend::sealed::Sealed;
use crate::db::Builder;
use crate::error::{Error, Result};
use crate::query::{Boxed, Condition, Expr, IntoCondition, IntoExpr};
use crate::sql::Value;
use crate::sql::ast::{self, Select};

/// The models a [`MorphTo`] relation can point to: an enum with one variant per model, each
/// holding it, from `#[derive(Morph)]`.
///
/// ```rust,ignore
/// #[derive(Morph)]
/// pub enum Commentable {
///     Post(Post),
///     Video(Video),
/// }
/// ```
///
/// The models share a key type, and each has its own morph name: the snake_case struct name
/// (`blog_post`), or the one `#[model(morph = "..")]` gives. Both are checked at compile time.
/// The derive also implements `Clone`, `Debug`, `PartialEq` and `From` each model.
pub trait Morph: Clone + fmt::Debug + PartialEq + Sized + 'static {
    /// The models' key type.
    type Key: Clone + fmt::Debug + Eq + Hash + 'static;

    /// The models' morph names, in variant order.
    const NAMES: &'static [&'static str];

    /// The morph name of the variant's model.
    fn morph_name(&self) -> &'static str;

    /// The key of the variant's model.
    fn key(&self) -> Self::Key;

    /// Calls `visitor` with each variant's model type.
    #[doc(hidden)]
    fn __each<V: MorphVisitor<Self>>(visitor: &mut V);
}

/// A model that is a variant of the [`Morph`] enum `E`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't one of the models of `{E}`",
    label = "not a variant of `{E}`",
    note = "add a variant holding `{Self}` to `{E}`"
)]
pub trait MorphOf<E: Morph>: Model<Key = E::Key> {
    #[doc(hidden)]
    fn __into_morph(self) -> E;
}

/// Visits a [`Morph`] enum's model types. Not public API.
#[doc(hidden)]
pub trait MorphVisitor<E: Morph> {
    fn visit<T: MorphOf<E>>(&mut self);
}

// The type column.

/// The column naming which model a [`MorphTo`] relation points to: a `commentable_type` field,
/// stored as the model's morph name.
///
/// It decodes only the names of `E`'s models; another name is a decode error.
pub struct MorphType<E> {
    name: &'static str,
    marker: PhantomData<fn() -> E>,
}

impl<E: Morph> MorphType<E> {
    /// The type of the model `T`: `MorphType::<Commentable>::of::<Post>()`.
    pub fn of<T: MorphOf<E>>() -> Self {
        Self::__named(T::MORPH)
    }

    /// Whether this is the type of `T`.
    pub fn is<T: MorphOf<E>>(&self) -> bool {
        self.name == T::MORPH
    }

    /// The morph name.
    pub fn name(&self) -> &'static str {
        self.name
    }

    #[doc(hidden)]
    pub fn __named(name: &'static str) -> Self {
        Self {
            name,
            marker: PhantomData,
        }
    }

    fn parse(text: &str) -> Option<Self> {
        E::NAMES
            .iter()
            .find(|name| **name == text)
            .map(|name| Self::__named(name))
    }
}

impl<E> Clone for MorphType<E> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<E> Copy for MorphType<E> {}

impl<E> PartialEq for MorphType<E> {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}

impl<E> Eq for MorphType<E> {}

impl<E> Hash for MorphType<E> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.name.hash(state);
    }
}

impl<E> fmt::Debug for MorphType<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("MorphType").field(&self.name).finish()
    }
}

impl<E> fmt::Display for MorphType<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name)
    }
}

impl<E, DB: Database> Type<DB> for MorphType<E>
where
    str: Type<DB>,
{
    fn type_info() -> DB::TypeInfo {
        <str as Type<DB>>::type_info()
    }

    fn compatible(ty: &DB::TypeInfo) -> bool {
        <str as Type<DB>>::compatible(ty)
    }
}

impl<E, DB: Database> Encode<DB> for MorphType<E>
where
    for<'a> &'a str: Encode<DB>,
{
    fn encode_by_ref(&self, buf: &mut DB::ArgumentBuffer) -> std::result::Result<IsNull, BoxDynError> {
        <&str as Encode<DB>>::encode(self.name, buf)
    }
}

impl<'r, E: Morph, DB: Database> Decode<'r, DB> for MorphType<E>
where
    &'r str: Decode<'r, DB>,
{
    fn decode(value: DB::ValueRef<'r>) -> std::result::Result<Self, BoxDynError> {
        let text = <&'r str as Decode<'r, DB>>::decode(value)?;
        Self::parse(text).ok_or_else(|| {
            format!(
                "`{text}` is not the morph name of a model of `{}`",
                std::any::type_name::<E>()
            )
            .into()
        })
    }
}

/// Bound as text, like a `String`.
impl<E: 'static, DB: Backend> IntoExpr<DB> for MorphType<E>
where
    String: IntoExpr<DB>,
{
    fn into_expr(self) -> Expr<DB> {
        self.name.to_owned().into_expr()
    }
}

// The relation field.

/// The model a type column and a key column on this model point to, which can be one of
/// several models: a comment's `commentable`, through `commentable_type` and `commentable_id`.
///
/// `E` is a [`Morph`] enum of the models, and the relation reads the fields `{field}_type`, a
/// [`MorphType<E>`], and `{field}_id`. `MorphTo<Option<E>>` takes `Option`s of both, for a
/// relation that may point nowhere. It reads as the enum once loaded, and panics with the call
/// that loads it otherwise.
///
/// Loading runs one batched query per model type present. `with` takes
/// `Comment::commentable.morph_with(Post::author)` for relations to load into one model type,
/// and `Comment::commentable.query::<Post>(|q| ..)` for clauses on its query. Conditions take
/// the relation (`has(Comment::commentable)`), one type
/// (`has_where(Comment::commentable.of::<Post>(), ..)`), or a model
/// (`filter(Comment::commentable.is(&post))`). Assigning a model (`create!(Comment { commentable:
/// &post, .. })`) sets both columns.
///
/// ```
/// # use samavaya::model::{Morph, MorphMany, MorphTo, MorphType, model};
/// # #[derive(Morph)] pub enum Commentable { Post(Post) }
/// # #[model] pub struct Post { pub id: i64, #[samavaya(morph = Comment::commentable)] pub comments: MorphMany<Comment> }
/// # #[model]
/// # pub struct Comment {
/// #     pub id: i64,
/// #     pub commentable_type: MorphType<Commentable>,
/// #     pub commentable_id: i64,
/// #     pub commentable: MorphTo<Commentable>,
/// # }
/// use samavaya::model::MorphRelation;
///
/// async fn example() -> samavaya::Result<()> {
///     let comments = Comment::query().with(Comment::commentable).get().await?;
///     let on_posts = Comment::query().has(Comment::commentable.of::<Post>()).count().await?;
///     Ok(())
/// }
/// ```
///
/// Its rows are in several tables, so it can't be counted or aggregated:
///
/// ```compile_fail
/// # use samavaya::model::{Morph, MorphMany, MorphTo, MorphType, model};
/// # #[derive(Morph)] pub enum Commentable { Post(Post) }
/// # #[model] pub struct Post { pub id: i64, #[samavaya(morph = Comment::commentable)] pub comments: MorphMany<Comment> }
/// # #[model]
/// # pub struct Comment {
/// #     pub id: i64,
/// #     pub commentable_type: MorphType<Commentable>,
/// #     pub commentable_id: i64,
/// #     pub commentable: MorphTo<Commentable>,
/// # }
/// let query = Comment::query().with_count(Comment::commentable);
/// ```
///
/// A `MorphOne` or `MorphMany` on a model its enum doesn't list fails to compile:
///
/// ```compile_fail
/// # use samavaya::model::{Morph, MorphMany, MorphTo, MorphType, model};
/// # #[derive(Morph)] pub enum Commentable { Post(Post) }
/// # #[model] pub struct Post { pub id: i64, #[samavaya(morph = Comment::commentable)] pub comments: MorphMany<Comment> }
/// # #[model]
/// # pub struct Comment {
/// #     pub id: i64,
/// #     pub commentable_type: MorphType<Commentable>,
/// #     pub commentable_id: i64,
/// #     pub commentable: MorphTo<Commentable>,
/// # }
/// #[model]
/// pub struct Video {
///     pub id: i64,
///     #[samavaya(morph = Comment::commentable)]
///     pub comments: MorphMany<Comment>,
/// }
/// ```
///
/// So does a `#[derive(Morph)]` enum whose models have different key types, or one morph name:
///
/// ```compile_fail
/// # use samavaya::model::{Morph, MorphMany, MorphTo, MorphType, model};
/// # #[derive(Morph)] pub enum Commentable { Post(Post) }
/// # #[model] pub struct Post { pub id: i64, #[samavaya(morph = Comment::commentable)] pub comments: MorphMany<Comment> }
/// # #[model]
/// # pub struct Comment {
/// #     pub id: i64,
/// #     pub commentable_type: MorphType<Commentable>,
/// #     pub commentable_id: i64,
/// #     pub commentable: MorphTo<Commentable>,
/// # }
/// #[model]
/// pub struct Song { pub id: String }
///
/// #[derive(Morph)]
/// pub enum Playable { Post(Post), Song(Song) }
/// ```
///
/// ```compile_fail
/// # use samavaya::model::{Morph, MorphMany, MorphTo, MorphType, model};
/// # #[derive(Morph)] pub enum Commentable { Post(Post) }
/// # #[model] pub struct Post { pub id: i64, #[samavaya(morph = Comment::commentable)] pub comments: MorphMany<Comment> }
/// # #[model]
/// # pub struct Comment {
/// #     pub id: i64,
/// #     pub commentable_type: MorphType<Commentable>,
/// #     pub commentable_id: i64,
/// #     pub commentable: MorphTo<Commentable>,
/// # }
/// #[model(morph = "post")]
/// pub struct Clip { pub id: i64 }
///
/// #[derive(Morph)]
/// pub enum Watchable { Post(Post), Clip(Clip) }
/// ```
#[derive(Clone)]
pub struct MorphTo<T> {
    name: &'static str,
    value: Option<Box<T>>,
}

impl<T> MorphTo<T> {
    #[doc(hidden)]
    pub const fn __unloaded(name: &'static str) -> Self {
        Self { name, value: None }
    }

    /// Whether the relation is loaded.
    pub fn is_loaded(&self) -> bool {
        self.value.is_some()
    }

    /// The related model, if the relation is loaded.
    pub fn try_loaded(&self) -> Option<&T> {
        self.value.as_deref()
    }

    #[track_caller]
    fn unloaded(&self) -> ! {
        if self.name.is_empty() {
            panic!("the relation isn't loaded; eager-load it with `.with(..)`, or call `load`")
        }
        panic!(
            "{} isn't loaded; add `.with({})` to the query, or call `load({})`",
            self.name, self.name, self.name
        )
    }
}

impl<T> Deref for MorphTo<T> {
    type Target = T;

    /// # Panics
    ///
    /// Panics if the relation isn't loaded.
    #[track_caller]
    fn deref(&self) -> &T {
        match &self.value {
            Some(value) => value,
            None => self.unloaded(),
        }
    }
}

impl<T> DerefMut for MorphTo<T> {
    #[track_caller]
    fn deref_mut(&mut self) -> &mut T {
        if self.value.is_none() {
            self.unloaded();
        }
        self.value.as_mut().expect("checked above")
    }
}

impl<T> Default for MorphTo<T> {
    fn default() -> Self {
        Self::__unloaded("")
    }
}

impl<T: fmt::Debug> fmt::Debug for MorphTo<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.value {
            Some(value) => value.fmt(f),
            None => f.write_str("<not loaded>"),
        }
    }
}

impl<T: PartialEq> PartialEq for MorphTo<T> {
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value
    }
}

/// A `MorphTo` field, as loading fills it. Not public API.
#[doc(hidden)]
pub trait MorphSlot<E> {
    fn is_loaded(&self) -> bool;

    /// Stores the related model; false if there is none and the relation requires one.
    fn store(&mut self, name: &'static str, related: Option<E>) -> bool;
}

impl<E: Morph> MorphSlot<E> for MorphTo<E> {
    fn is_loaded(&self) -> bool {
        self.value.is_some()
    }

    fn store(&mut self, name: &'static str, related: Option<E>) -> bool {
        self.name = name;
        match related {
            Some(related) => {
                self.value = Some(Box::new(related));
                true
            }
            None => false,
        }
    }
}

impl<E: Morph> MorphSlot<E> for MorphTo<Option<E>> {
    fn is_loaded(&self) -> bool {
        self.value.is_some()
    }

    fn store(&mut self, name: &'static str, related: Option<E>) -> bool {
        self.name = name;
        self.value = Some(Box::new(related));
        true
    }
}

/// The type and key a `MorphTo` points to.
pub(crate) type Target<K> = (&'static str, K);

/// A `MorphTo` relation, as `#[model]` declares it. Not public API.
#[doc(hidden)]
pub struct MorphDef<P: Model, E: Morph> {
    /// `Comment::commentable`.
    pub name: &'static str,
    pub type_column: &'static str,
    pub id_column: &'static str,
    /// The type and key `parent` points to, if both are set.
    pub target: fn(&P) -> Option<Target<E::Key>>,
    pub slot: for<'a> fn(&'a mut P) -> &'a mut dyn MorphSlot<E>,
    pub slot_ref: for<'a> fn(&'a P) -> &'a dyn MorphSlot<E>,
    /// Sets both fields; false if they can't be `None`.
    pub assign: fn(&mut P, Option<Target<E::Key>>) -> bool,
    /// Both fields' values, for a create; `None` if they can't be `None`.
    #[allow(clippy::type_complexity, reason = "a pair of boxed values")]
    pub draft: fn(Option<Target<E::Key>>) -> Option<(Box<dyn DraftValue<P::Db>>, Box<dyn DraftValue<P::Db>>)>,
    /// Whether the relation includes soft-deleted models.
    pub with_trashed: bool,
}

impl<P: Model, E: Morph> MorphDef<P, E> {
    fn missing(&self, parent: &P) -> Error {
        match (self.target)(parent) {
            Some((name, key)) => Error::ModelNotFound {
                model: name,
                key: Some(format!("{key:?}")),
            },
            None => Error::ModelNotFound {
                model: self.name,
                key: None,
            },
        }
    }

    /// Assigns `related` to the relation: both columns and their values, and what sets the
    /// fields and the relation in memory.
    pub(crate) fn assignment(&'static self, related: Option<E>) -> Assigned<P> {
        let target = related.as_ref().map(|model| (model.morph_name(), model.key()));
        let Some((type_value, id_value)) = (self.draft)(target.clone()) else {
            panic!("{} can't be set to `None`: its columns aren't `Option`s", self.name);
        };
        let apply = Box::new(move |parent: &mut P| {
            (self.assign)(parent, target);
            (self.slot)(parent).store(self.name, related);
        });
        Assigned::morph((self.type_column, type_value), (self.id_column, id_value), apply)
    }
}

/// The models of `E` as a builder holds their queries: clauses and eager loads per type.
#[derive(Clone, Default)]
pub(crate) struct Queries {
    queries: Vec<(TypeId, Rc<dyn Any>)>,
}

impl Queries {
    fn get<T: Model>(&self) -> Builder<T, T::Db> {
        self.queries
            .iter()
            .find(|(id, _)| *id == TypeId::of::<T>())
            .and_then(|(_, query)| query.downcast_ref::<Builder<T, T::Db>>())
            .cloned()
            .unwrap_or_else(model_query::<T>)
    }

    fn update<T: Model>(&mut self, clauses: impl FnOnce(Builder<T, T::Db>) -> Builder<T, T::Db>) {
        let query = clauses(self.get::<T>());
        self.queries.retain(|(id, _)| *id != TypeId::of::<T>());
        self.queries.push((TypeId::of::<T>(), Rc::new(query)));
    }
}

/// Loads the models of one morph name with `keys`.
struct Load<'a, E: Morph> {
    name: &'a str,
    keys: &'a [E::Key],
    queries: &'a Queries,
    with_trashed: bool,
    found: Option<Boxed<'a, Result<Vec<E>>>>,
}

impl<'a, E: Morph> MorphVisitor<E> for Load<'a, E> {
    fn visit<T: MorphOf<E>>(&mut self) {
        if self.name != T::MORPH {
            return;
        }
        let (keys, mut query) = (self.keys, self.queries.get::<T>());
        if self.with_trashed {
            remove_trashed_filter::<T, _>(&mut query.select.filter, false);
        }
        self.found = Some(Box::pin(async move {
            let mut models = Vec::with_capacity(keys.len());
            for chunk in keys.chunks(T::Db::key_chunk()) {
                let mut query = query.clone();
                query.select.filter.push(key_filter::<T>(chunk));
                models.extend(get_models(&query).await?.into_iter().map(T::__into_morph));
            }
            Ok(models)
        }));
    }
}

/// `T`'s key among `keys`.
fn key_filter<T: Model>(keys: &[T::Key]) -> ast::Condition<Value<T::Db>> {
    keys_in(
        ast::Expr::Column(ast::ColumnRef::new(Some(T::TABLE.into()), T::KEY)),
        keys,
    )
}

/// The models of `E` named `name` with `keys`; none for a name `E` doesn't have.
async fn load<E: Morph>(name: &str, keys: &[E::Key], queries: &Queries, with_trashed: bool) -> Result<Vec<E>> {
    let mut load = Load {
        name,
        keys,
        queries,
        with_trashed,
        found: None,
    };
    E::__each(&mut load);
    match load.found {
        Some(found) => found.await,
        None => Ok(Vec::new()),
    }
}

/// What a `MorphTo` relation method returns: `comment.commentable()`.
pub struct MorphQuery<P: Model, E: Morph> {
    definition: &'static MorphDef<P, E>,
    target: Option<Target<E::Key>>,
}

impl<P: Model, E: Morph> MorphQuery<P, E> {
    #[doc(hidden)]
    pub fn __new(definition: &'static MorphDef<P, E>, parent: &P) -> Self {
        Self {
            definition,
            target: (definition.target)(parent),
        }
    }

    /// The model the relation points to, if its row exists.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails.
    pub async fn first(&self) -> Result<Option<E>> {
        let Some((name, key)) = &self.target else {
            return Ok(None);
        };
        let found = load::<E>(
            name,
            std::slice::from_ref(key),
            &Queries::default(),
            self.definition.with_trashed,
        )
        .await?;
        Ok(found.into_iter().next())
    }

    /// The model the relation points to.
    ///
    /// # Errors
    ///
    /// Returns [`Error::ModelNotFound`] if it doesn't exist, or an error if the query fails.
    pub async fn first_or_fail(&self) -> Result<E> {
        match self.first().await? {
            Some(model) => Ok(model),
            None => Err(match &self.target {
                Some((name, key)) => Error::ModelNotFound {
                    model: name,
                    key: Some(format!("{key:?}")),
                },
                None => Error::ModelNotFound {
                    model: self.definition.name,
                    key: None,
                },
            }),
        }
    }
}

impl<P: Model, E: Morph> fmt::Debug for MorphQuery<P, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MorphQuery")
            .field("relation", &self.definition.name)
            .field("target", &self.target)
            .finish()
    }
}

/// The `MorphTo` relation whose method has the type `F`.
#[track_caller]
pub(crate) fn morph_of<M: Model, E: Morph, F: 'static>() -> &'static MorphDef<M, E> {
    M::__relation(TypeId::of::<F>())
        .and_then(|relation| relation.downcast_ref::<MorphDef<M, E>>())
        .unwrap_or_else(|| {
            panic!(
                "`{}` isn't a relation of `{}`: pass a relation method that `#[model]` generates",
                std::any::type_name::<F>(),
                M::NAME,
            )
        })
}

/// A `MorphTo` relation, named by its method: `Comment::commentable`.
///
/// It goes wherever a relation does in `with`, `load`, `has` and `doesnt_have`, and in
/// `create!` and `update!`, where it takes a `&` to one of its models. `with_count` and the
/// other aggregates don't take it.
pub trait MorphRelation<M: Model>: Copy + 'static {
    /// The enum of the models it can point to.
    type Morph: Morph;

    #[doc(hidden)]
    fn __morph(self) -> &'static MorphDef<M, Self::Morph>;

    /// Loads this relation, and `relations` into the models of type `T`:
    /// `Comment::commentable.morph_with(Post::author)`. Call it once per type.
    #[track_caller]
    fn morph_with<T: MorphOf<Self::Morph>>(self, relations: impl IntoEager<T>) -> MorphEager<M, Self::Morph> {
        MorphEager::new(self.__morph()).morph_with(relations)
    }

    /// Loads this relation with clauses for the query of the models of type `T`.
    #[track_caller]
    fn query<T: MorphOf<Self::Morph>>(
        self,
        clauses: impl FnOnce(Builder<T, T::Db>) -> Builder<T, T::Db>,
    ) -> MorphEager<M, Self::Morph> {
        MorphEager::new(self.__morph()).query(clauses)
    }

    /// The relation restricted to models of type `T`, for `has` and `has_where`, or for
    /// [`exists_where`](MorphOfType::exists_where).
    #[track_caller]
    fn of<T: MorphOf<Self::Morph>>(self) -> MorphOfType<M, Self::Morph, T> {
        MorphOfType {
            definition: self.__morph(),
            marker: PhantomData,
        }
    }

    /// The condition that the relation points to `model`: both columns match.
    #[track_caller]
    fn is<T: MorphOf<Self::Morph>>(self, model: &T) -> Condition<M::Db>
    where
        <Self::Morph as Morph>::Key: IntoExpr<M::Db>,
    {
        let definition = self.__morph();
        let column = |name: &'static str| ast::Expr::Column(ast::ColumnRef::new(Some(M::TABLE.into()), name));
        Condition(ast::Condition::All(vec![
            ast::Condition::Compare(
                column(definition.type_column),
                ast::Compare::Eq,
                ast::Expr::Value(M::Db::text(T::MORPH.to_owned())),
            ),
            ast::Condition::Compare(
                column(definition.id_column),
                ast::Compare::Eq,
                model.key().into_expr().0,
            ),
        ]))
    }
}

impl<M: Model, E: Morph, F: Fn(&M) -> MorphQuery<M, E> + Copy + 'static> MorphRelation<M> for F {
    type Morph = E;

    #[track_caller]
    fn __morph(self) -> &'static MorphDef<M, E> {
        morph_of::<M, E, F>()
    }
}

/// A `MorphTo` relation with clauses and eager loads for its models' queries, from
/// [`MorphRelation::morph_with`] and [`MorphRelation::query`].
pub struct MorphEager<M: Model, E: Morph> {
    definition: &'static MorphDef<M, E>,
    queries: Queries,
}

impl<M: Model, E: Morph> MorphEager<M, E> {
    pub(crate) fn new(definition: &'static MorphDef<M, E>) -> Self {
        Self {
            definition,
            queries: Queries::default(),
        }
    }

    /// Also loads `relations` into the models of type `T`.
    pub fn morph_with<T: MorphOf<E>>(mut self, relations: impl IntoEager<T>) -> Self {
        self.queries.update::<T>(|query| query.with(relations));
        self
    }

    /// Adds clauses to the query of the models of type `T`.
    pub fn query<T: MorphOf<E>>(mut self, clauses: impl FnOnce(Builder<T, T::Db>) -> Builder<T, T::Db>) -> Self {
        self.queries.update::<T>(clauses);
        self
    }
}

impl<M: Model, E: Morph> fmt::Debug for MorphEager<M, E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MorphEager")
            .field("relation", &self.definition.name)
            .finish_non_exhaustive()
    }
}

impl<M: Model, E: Morph> IntoEager<M> for MorphEager<M, E> {
    fn __into_eager(self, loaders: &mut Vec<Rc<dyn Loader<M>>>) {
        loaders.push(Rc::new(self));
    }
}

impl<M: Model, E: Morph> Loader<M> for MorphEager<M, E> {
    fn prepare(&self, _: &mut Select<Value<M::Db>>, _: usize) -> bool {
        // A join can't pick its table per row.
        false
    }

    fn read<'a>(&'a self, _: &'a mut [M], _: &'a Vec<Row<M::Db>>, _: usize) -> Boxed<'a, Result<()>> {
        Box::pin(async { Ok(()) })
    }

    fn load<'a>(&'a self, models: &'a mut [M], missing: bool) -> Boxed<'a, Result<()>> {
        Box::pin(async move {
            let definition = self.definition;
            let targets: Vec<usize> = (0..models.len())
                .filter(|&i| !missing || !(definition.slot_ref)(&models[i]).is_loaded())
                .collect();

            // The keys of each type, in order of first appearance.
            let mut keys: Vec<(&'static str, Vec<E::Key>)> = Vec::new();
            let mut seen = HashSet::new();
            for &i in &targets {
                if let Some((name, key)) = (definition.target)(&models[i])
                    && seen.insert((name, key.clone()))
                {
                    match keys.iter_mut().find(|(n, _)| *n == name) {
                        Some((_, list)) => list.push(key),
                        None => keys.push((name, vec![key])),
                    }
                }
            }

            let mut found: HashMap<(&'static str, E::Key), E> = HashMap::new();
            for (name, keys) in &keys {
                for model in load::<E>(name, keys, &self.queries, definition.with_trashed).await? {
                    found.insert((model.morph_name(), model.key()), model);
                }
            }

            for &i in &targets {
                let related = (definition.target)(&models[i]).and_then(|target| found.get(&target).cloned());
                if !(definition.slot)(&mut models[i]).store(definition.name, related) {
                    return Err(definition.missing(&models[i]));
                }
            }
            Ok(())
        })
    }
}

/// Eager-loads a `MorphTo` relation method.
pub(crate) fn eager<M: Model, E: Morph, F: 'static>(loaders: &mut Vec<Rc<dyn Loader<M>>>) {
    loaders.push(Rc::new(MorphEager::new(morph_of::<M, E, F>())));
}

// Conditions.

/// `value` as `B`, when `A` and `B` are the same type: a query of a model, as one of its
/// parent's backend.
fn same<A: 'static, B: 'static>(value: A) -> Option<B> {
    (Box::new(value) as Box<dyn Any>)
        .downcast::<B>()
        .ok()
        .map(|value| *value)
}

/// Builds the condition that the parent of `M` points to a row of each type visited.
struct Exists<'a, M: Model, E: Morph> {
    definition: &'static MorphDef<M, E>,
    /// Only this type, if set.
    only: Option<TypeId>,
    condition: Option<&'a Condition<M::Db>>,
    any: Vec<ast::Condition<Value<M::Db>>>,
}

impl<M: Model, E: Morph> MorphVisitor<E> for Exists<'_, M, E> {
    fn visit<T: MorphOf<E>>(&mut self) {
        if self.only.is_some_and(|only| only != TypeId::of::<T>()) {
            return;
        }
        let mut query = model_query::<T>();
        if self.definition.with_trashed {
            remove_trashed_filter::<T, _>(&mut query.select.filter, false);
        }
        if let Some(condition) = self.condition {
            let Some(condition) = same::<Condition<M::Db>, Condition<T::Db>>(condition.clone()) else {
                panic!(
                    "`{}` and `{}` are on different backends, so `{}` can't be checked in SQL",
                    M::NAME,
                    T::NAME,
                    self.definition.name
                );
            };
            query = query.filter(condition);
        }
        let Some(mut select) = same::<Select<Value<T::Db>>, Select<Value<M::Db>>>(query.select) else {
            panic!(
                "`{}` and `{}` are on different backends, so `{}` can't be checked in SQL",
                M::NAME,
                T::NAME,
                self.definition.name
            );
        };
        // A model of the parent's own table is read under an alias.
        let mut table = T::TABLE.to_owned();
        if T::TABLE == M::TABLE {
            table = format!("{}_morph", T::TABLE);
            if let Some(ast::Source::Table(source)) = &mut select.from {
                source.alias = Some(table.clone().into());
            }
            select.rename_table(T::TABLE, &table);
        }
        let column = |table: &str, name: &'static str| {
            ast::Expr::Column(ast::ColumnRef::new(Some(table.to_owned().into()), name))
        };
        select.filter.push(ast::Condition::Compare(
            column(&table, T::KEY),
            ast::Compare::Eq,
            column(M::TABLE, self.definition.id_column),
        ));
        select.order_by.clear();
        self.any.push(ast::Condition::All(vec![
            ast::Condition::Compare(
                column(M::TABLE, self.definition.type_column),
                ast::Compare::Eq,
                ast::Expr::Value(M::Db::text(T::MORPH.to_owned())),
            ),
            ast::Condition::Exists {
                query: Box::new(ast::Query::Select(Box::new(select))),
                negated: false,
            },
        ]));
    }
}

/// The condition that the relation points to an existing row (of type `only`, if set) that
/// matches `condition`; with `negated`, that it doesn't.
pub(crate) fn exists<M: Model, E: Morph>(
    definition: &'static MorphDef<M, E>,
    only: Option<TypeId>,
    condition: Option<Condition<M::Db>>,
    negated: bool,
) -> Condition<M::Db> {
    let mut exists = Exists {
        definition,
        only,
        condition: condition.as_ref(),
        any: Vec::new(),
    };
    E::__each(&mut exists);
    let condition = Condition(ast::Condition::Any(exists.any));
    if negated { !condition } else { condition }
}

/// A `MorphTo` relation restricted to the models of type `T`: `Comment::commentable.of::<Post>()`.
pub struct MorphOfType<M: Model, E: Morph, T> {
    definition: &'static MorphDef<M, E>,
    marker: PhantomData<fn() -> T>,
}

impl<M: Model, E: Morph, T: MorphOf<E>> MorphOfType<M, E, T> {
    /// The condition that the relation points to a `T` row.
    pub fn exists(self) -> Condition<M::Db> {
        exists(self.definition, Some(TypeId::of::<T>()), None, false)
    }

    /// The condition that the relation points to a `T` row matching `condition`.
    pub fn exists_where(self, condition: impl IntoCondition<M::Db>) -> Condition<M::Db> {
        exists(
            self.definition,
            Some(TypeId::of::<T>()),
            Some(condition.into_condition()),
            false,
        )
    }
}

impl<M: Model, E: Morph, T> Clone for MorphOfType<M, E, T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<M: Model, E: Morph, T> Copy for MorphOfType<M, E, T> {}

impl<M: Model, E: Morph, T> fmt::Debug for MorphOfType<M, E, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MorphOfType")
            .field("relation", &self.definition.name)
            .field("type", &std::any::type_name::<T>())
            .finish()
    }
}

// Writes.

/// A model assigned to a `MorphTo`: `&post`, or `None` (`Option<&Post>`) when its columns are
/// nullable.
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't one of `{E}`'s models that exists",
    label = "expected a `&` to one of `{E}`'s models",
    note = "only a create makes its parents; in an update, create the model first and pass a `&` to it"
)]
pub trait MorphValue<E: Morph>: NewMorphParent<E> {
    #[doc(hidden)]
    fn __morph(self) -> Option<E>;
}

/// What a create sets a `MorphTo` to: a [`MorphValue`], or something that creates the parent
/// first. Not public API.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be the model of `{E}` this relation refers to",
    label = "expected a `&` to one of `{E}`'s models, or a create or factory of one"
)]
pub trait NewMorphParent<E: Morph> {
    fn __assign_morph<M: Model>(self, definition: &'static MorphDef<M, E>) -> super::write::Assigned<M>;
}

impl<E: Morph, T: MorphOf<E>> NewMorphParent<E> for &T {
    fn __assign_morph<M: Model>(self, definition: &'static MorphDef<M, E>) -> super::write::Assigned<M> {
        definition.assignment(self.__morph())
    }
}

impl<E: Morph, T: MorphOf<E>> NewMorphParent<E> for Option<&T> {
    fn __assign_morph<M: Model>(self, definition: &'static MorphDef<M, E>) -> super::write::Assigned<M> {
        definition.assignment(self.__morph())
    }
}

impl<E: Morph, T: MorphOf<E>> MorphValue<E> for &T {
    fn __morph(self) -> Option<E> {
        Some(self.clone().__into_morph())
    }
}

impl<E: Morph, T: MorphOf<E>> MorphValue<E> for Option<&T> {
    fn __morph(self) -> Option<E> {
        self.map(|model| model.clone().__into_morph())
    }
}

/// A `MorphTo` relation field in [`update!`](super::update) and [`create!`](super::create).
/// Not public API.
#[doc(hidden)]
pub struct MorphParent<M: Model, E: Morph> {
    definition: fn() -> &'static MorphDef<M, E>,
}

impl<M: Model, E: Morph> MorphParent<M, E> {
    pub const fn new(definition: fn() -> &'static MorphDef<M, E>) -> Self {
        Self { definition }
    }

    pub(crate) fn definition(&self) -> &'static MorphDef<M, E> {
        (self.definition)()
    }
}

impl<M: Model, E: Morph> Clone for MorphParent<M, E> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<M: Model, E: Morph> Copy for MorphParent<M, E> {}

// Polymorphic join rows.

/// The type and key columns of a polymorphic join row, which a `MorphToMany` relation's join
/// row holds: a `taggable` field reads `taggable_type` and `taggable_id`.
///
/// ```rust,ignore
/// #[derive(Table, Clone, Debug, PartialEq)]
/// #[samavaya(table = "taggables")]
/// pub struct Tagging {
///     pub tag_id: i64,
///     pub taggable: MorphKey<Taggable>,
/// }
/// ```
pub struct MorphKey<E: Morph> {
    /// The type column's value.
    pub morph_type: MorphType<E>,
    /// The key column's value.
    pub id: E::Key,
}

impl<E: Morph> MorphKey<E> {
    /// The type and key of `model`.
    pub fn of<T: MorphOf<E>>(model: &T) -> Self {
        Self {
            morph_type: MorphType::of::<T>(),
            id: model.key(),
        }
    }

    /// Whether this names a model of type `T`.
    pub fn is<T: MorphOf<E>>(&self) -> bool {
        self.morph_type.is::<T>()
    }
}

impl<E: Morph> Clone for MorphKey<E> {
    fn clone(&self) -> Self {
        Self {
            morph_type: self.morph_type,
            id: self.id.clone(),
        }
    }
}

impl<E: Morph> fmt::Debug for MorphKey<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MorphKey")
            .field("morph_type", &self.morph_type.name())
            .field("id", &self.id)
            .finish()
    }
}

impl<E: Morph> PartialEq for MorphKey<E> {
    fn eq(&self, other: &Self) -> bool {
        self.morph_type == other.morph_type && self.id == other.id
    }
}

impl<'r, R: samavaya_db::Row, E: Morph> crate::query::Prefixed<'r, R> for MorphKey<E>
where
    MorphType<E>: Decode<'r, R::Database> + Type<R::Database>,
    E::Key: Decode<'r, R::Database> + Type<R::Database>,
    for<'a> &'a str: samavaya_db::ColumnIndex<R>,
{
    fn __from_prefixed(row: &'r R, prefix: &str) -> std::result::Result<Self, samavaya_db::Error> {
        Ok(Self {
            morph_type: row.try_get(format!("{prefix}type").as_str())?,
            id: row.try_get(format!("{prefix}id").as_str())?,
        })
    }
}
