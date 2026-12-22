//! Model factories: default columns for a model, so tests and seeders set only the columns they
//! care about.

use std::cell::RefCell;
use std::fmt;
use std::future::Future;
use std::rc::Rc;

use super::faker::Faker;
use super::many_to_many::{JoinValues, ManyToMany};
use super::morph::{Morph, MorphDef, MorphOf, NewMorphParent};
use super::relation::{AnyRelation, Kind, NewParent, RelationQuery, relation_of};
use super::write::{
    After, Assigned, CreateBuilder, CreateMany, IntoCreate, PendingParent, Recycle, parent, store_children,
};
use super::{Hooks, Model};
use crate::db::{Builder, Values};
use crate::error::{Error, Result};
use crate::query::Boxed;

/// A change to a create, with fake data at hand: a factory's state.
type State<M> = Rc<dyn Fn(CreateBuilder<M>, &mut Faker) -> CreateBuilder<M>>;
/// A change to the create of the row at an index: a sequence.
type Sequence<M> = Rc<dyn Fn(CreateBuilder<M>, &mut Faker, usize) -> CreateBuilder<M>>;
/// Work on each model once created, in the create's transaction.
type Callback<M> = Rc<dyn Fn(M) -> Boxed<'static, Result<()>>>;

/// A model's factory: its default columns, from the definition `#[factory]` names, and the states,
/// relations and recycled models chained onto it.
///
/// `#[factory(User)]` on `pub struct UserFactory;` wraps one, and adds `User::factory()`. The
/// struct's `definition` returns the default columns as a `create!`, which must give every
/// required column, so a new column fails to compile until its factory sets it. Its methods
/// return the factory, so a factory's own states chain with them:
///
/// ```no_run
/// use samavaya::model::{BelongsTo, CreateBuilder, Faker, HasMany, create, factory, model};
///
/// #[model]
/// pub struct User {
///     pub id: i64,
///     pub name: String,
///     pub email: String,
///     pub admin: bool,
///
///     pub posts: HasMany<Post>,
/// }
///
/// #[factory(User)]
/// pub struct UserFactory;
///
/// impl UserFactory {
///     fn definition(fake: &mut Faker) -> CreateBuilder<User> {
///         create!(User { name: fake.name(), email: fake.unique().email(), admin: false })
///     }
///
///     pub fn admin(self) -> Self {
///         self.state(|user, _| user.set(User::admin, true))
///     }
/// }
///
/// #[model]
/// pub struct Post {
///     pub id: i64,
///     pub user_id: i64,
///     pub title: String,
///
///     pub user: BelongsTo<User>,
/// }
///
/// #[factory(Post)]
/// pub struct PostFactory;
///
/// impl PostFactory {
///     fn definition(fake: &mut Faker) -> CreateBuilder<Post> {
///         // Each post gets a user of its own, unless one is given.
///         create!(Post { user: User::factory(), title: fake.sentence() })
///     }
/// }
///
/// async fn example() -> samavaya::Result<()> {
///     let admin = User::factory().admin().create().await?;
///     let taylor = create!(User::factory() { name: "Taylor" }).await?;
///     let posts = Post::factory().count(3).for_(Post::user, &admin).create().await?;
///     let user = User::factory().has(User::posts, Post::factory().count(2)).create().await?;
///     Ok(())
/// }
/// ```
///
/// Model hooks and events run for each model, and each `create()` runs in one transaction, its
/// parents and related models included. A factory for another model than the relation's fails
/// to compile:
///
/// ```compile_fail
/// # use samavaya::model::{BelongsTo, CreateBuilder, Faker, HasMany, create, factory, model};
/// # #[model] pub struct User { pub id: i64, pub posts: HasMany<Post> }
/// # #[factory(User)] pub struct UserFactory;
/// # impl UserFactory { fn definition(_: &mut Faker) -> CreateBuilder<User> { create!(User {}) } }
/// # #[model] pub struct Post { pub id: i64, pub user_id: i64, pub user: BelongsTo<User> }
/// # #[model] pub struct Tag { pub id: i64 }
/// # #[factory(Tag)] pub struct TagFactory;
/// # impl TagFactory { fn definition(_: &mut Faker) -> CreateBuilder<Tag> { create!(Tag {}) } }
/// let user = User::factory().has(User::posts, Tag::factory().count(3));
/// ```
///
/// A factory in a relation field creates the parent, so it works in a create but not in an
/// update, which takes a model that exists:
///
/// ```compile_fail
/// # use samavaya::model::{BelongsTo, CreateBuilder, Faker, create, factory, model, update};
/// # #[model] pub struct User { pub id: i64 }
/// # #[factory(User)] pub struct UserFactory;
/// # impl UserFactory { fn definition(_: &mut Faker) -> CreateBuilder<User> { create!(User {}) } }
/// # #[model] pub struct Post { pub id: i64, pub user_id: i64, pub user: BelongsTo<User> }
/// async fn example(mut post: Post) -> samavaya::Result<()> {
///     update!(post { user: User::factory() }).await
/// }
/// ```
///
/// ```
/// # use samavaya::model::{BelongsTo, CreateBuilder, Faker, create, factory, model, update};
/// # #[model] pub struct User { pub id: i64 }
/// # #[factory(User)] pub struct UserFactory;
/// # impl UserFactory { fn definition(_: &mut Faker) -> CreateBuilder<User> { create!(User {}) } }
/// # #[model] pub struct Post { pub id: i64, pub user_id: i64, pub user: BelongsTo<User> }
/// async fn example(mut post: Post) -> samavaya::Result<()> {
///     let user = User::factory().create().await?;
///     update!(post { user: &user }).await?;
///     create!(Post { user: User::factory() }).await?;
///     Ok(())
/// }
/// ```
pub struct Factory<M: Model> {
    definition: fn(&mut Faker) -> CreateBuilder<M>,
    states: Vec<State<M>>,
    callbacks: Vec<Callback<M>>,
    recycle: Recycle,
}

impl<M: Model + Hooks> Factory<M> {
    /// A factory with `definition`'s columns. `#[factory]` calls it.
    #[doc(hidden)]
    pub fn __new(definition: fn(&mut Faker) -> CreateBuilder<M>) -> Self {
        Self {
            definition,
            states: Vec::new(),
            callbacks: Vec::new(),
            recycle: Recycle::default(),
        }
    }

    /// Changes each create after the definition, and after the states chained before: a state
    /// such as `self.state(|post, _| post.set(Post::published_at, Timestamp::now()))`. It runs
    /// once per row, so capture what it sets by value.
    pub fn state(mut self, state: impl Fn(CreateBuilder<M>, &mut Faker) -> CreateBuilder<M> + 'static) -> Self {
        self.states.push(Rc::new(state));
        self
    }

    /// Creates related models with each model, in its transaction, through a `has_one`,
    /// `has_many`, morph or many-to-many relation: `has(User::posts, Post::factory().count(3))`.
    ///
    /// A many-to-many relation also attaches existing models, `has(Post::tags, &tags)`, with join
    /// columns given as `(children, db::values! { .. })`, `(children, joined!(..))`, or
    /// `(children, |index| db::values! { .. })`. The models come back with the relation loaded.
    pub fn has<F, Q, C>(self, relation: F, children: C) -> Self
    where
        F: Fn(&M) -> Q + Copy + 'static,
        Q: HasQuery<M>,
        C: IntoChildren<M, Q>,
    {
        let children = children.__children();
        self.state(move |create, _| {
            let children = children.clone();
            create.after_children(Box::new(move |model: M, recycle: Recycle| {
                let query = relation(&model);
                query.__create(model, relation_of::<M, Q::Related, F>(), children, recycle)
            }))
        })
    }

    /// Sets a `belongs_to` or `morph_to` relation of every model: to a model,
    /// `for_(Post::user, &user)`, or to one model a factory creates for them all,
    /// `for_(Post::user, User::factory())`. The definition's parent isn't created.
    pub fn for_<F, N, P>(self, relation: F, parent: P) -> Self
    where
        F: super::write::Field<M, Shared<N>> + Copy + 'static,
        N: Model,
        P: ForParent<N>,
    {
        let shared = parent.__shared();
        self.state(move |create, _| create.set(relation, shared.clone()))
    }

    /// Uses `models` wherever the creates would create a model of their type, the related models'
    /// parents included: `recycle(&user)`, or `recycle(&users)` to pick one at random each time.
    pub fn recycle<N: Model>(mut self, models: impl IntoModels<N>) -> Self {
        self.recycle = self.recycle.with(models.__models());
        self
    }

    /// Runs `callback` with each model once created, its related models created, in the create's
    /// transaction; an error rolls the create back.
    pub fn after_creating<C, Fut>(mut self, callback: C) -> Self
    where
        C: Fn(M) -> Fut + 'static,
        Fut: Future<Output = Result<()>> + 'static,
    {
        self.callbacks.push(Rc::new(move |model| Box::pin(callback(model))));
        self
    }

    /// `count` models: their states, sequences and relations chain on [`Many`].
    pub fn count(self, count: usize) -> Many<M> {
        Many {
            factory: self,
            count,
            sequences: Vec::new(),
        }
    }

    /// The create of one model, which column setters such as `.set(User::name, "Abigail")`
    /// override. `create!(User::factory() { name: "Abigail" })` is shorter.
    pub fn create(self) -> CreateBuilder<M> {
        self.build(0, &[], &Recycle::default())
    }

    /// The create of the row at `index`, recycling `outer`'s models too.
    fn build(&self, index: usize, sequences: &[Sequence<M>], outer: &Recycle) -> CreateBuilder<M> {
        let mut fake = Faker::new();
        let mut create = (self.definition)(&mut fake);
        for state in &self.states {
            create = state(create, &mut fake);
        }
        for sequence in sequences {
            create = sequence(create, &mut fake, index);
        }
        for callback in &self.callbacks {
            let callback = callback.clone();
            create = create.after(Box::new(move |model: M, _| {
                Box::pin(async move {
                    callback(model.clone()).await?;
                    Ok(model)
                })
            }));
        }
        create.recycling(&self.recycle.over(outer))
    }
}

impl<M: Model> Clone for Factory<M> {
    fn clone(&self) -> Self {
        Self {
            definition: self.definition,
            states: self.states.clone(),
            callbacks: self.callbacks.clone(),
            recycle: self.recycle.clone(),
        }
    }
}

impl<M: Model> fmt::Debug for Factory<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Factory")
            .field("model", &M::NAME)
            .field("states", &self.states.len())
            .finish_non_exhaustive()
    }
}

impl<M: Model + Hooks> IntoCreate for Factory<M> {
    type Model = M;

    fn into_create(self) -> CreateBuilder<M> {
        self.create()
    }
}

/// Several models from a factory, from [`Factory::count`]. Await [`create`](Self::create) for
/// them, or [`insert`](Self::insert) to write many rows without reading them back.
pub struct Many<M: Model> {
    factory: Factory<M>,
    count: usize,
    sequences: Vec<Sequence<M>>,
}

impl<M: Model + Hooks> Many<M> {
    /// Changes each create, as [`Factory::state`] does.
    pub fn state(mut self, state: impl Fn(CreateBuilder<M>, &mut Faker) -> CreateBuilder<M> + 'static) -> Self {
        self.factory = self.factory.state(state);
        self
    }

    /// Changes each create by its zero-based index, after the states:
    /// `sequence(|user, _, index| user.set(User::admin, index == 0))`.
    pub fn sequence(
        mut self,
        sequence: impl Fn(CreateBuilder<M>, &mut Faker, usize) -> CreateBuilder<M> + 'static,
    ) -> Self {
        self.sequences.push(Rc::new(sequence));
        self
    }

    /// Creates related models with each model, as [`Factory::has`] does.
    pub fn has<F, Q, C>(mut self, relation: F, children: C) -> Self
    where
        F: Fn(&M) -> Q + Copy + 'static,
        Q: HasQuery<M>,
        C: IntoChildren<M, Q>,
    {
        self.factory = self.factory.has(relation, children);
        self
    }

    /// Sets a parent of every model, as [`Factory::for_`] does: a factory creates one for them all.
    pub fn for_<F, N, P>(mut self, relation: F, parent: P) -> Self
    where
        F: super::write::Field<M, Shared<N>> + Copy + 'static,
        N: Model,
        P: ForParent<N>,
    {
        self.factory = self.factory.for_(relation, parent);
        self
    }

    /// Recycles `models`, as [`Factory::recycle`] does.
    pub fn recycle<N: Model>(mut self, models: impl IntoModels<N>) -> Self {
        self.factory = self.factory.recycle(models);
        self
    }

    /// Runs `callback` with each model once created, as [`Factory::after_creating`] does.
    pub fn after_creating<C, Fut>(mut self, callback: C) -> Self
    where
        C: Fn(M) -> Fut + 'static,
        Fut: Future<Output = Result<()>> + 'static,
    {
        self.factory = self.factory.after_creating(callback);
        self
    }

    /// Creates the models in one transaction, with their hooks and events, and returns them.
    pub fn create(self) -> CreateMany<M> {
        CreateMany::new(self.builds(&Recycle::default()))
    }

    /// Inserts the rows in multi-row statements, in one transaction, and returns how many it
    /// inserted. It sets timestamps and generated keys, but runs no hooks, events or
    /// `after_creating` callbacks, and returns no models.
    ///
    /// # Errors
    ///
    /// Fails before inserting anything if a row would need a parent or a related model created:
    /// give it parents with [`recycle`](Self::recycle), [`for_`](Self::for_) with a model, or a
    /// foreign key.
    pub async fn insert(self) -> Result<u64> {
        let rows = self
            .builds(&Recycle::default())
            .into_iter()
            .map(CreateBuilder::into_row)
            .collect::<Result<Vec<_>>>()?;
        super::write::insert_rows(rows).await
    }

    /// The creates, recycling `outer`'s models too.
    fn builds(&self, outer: &Recycle) -> Vec<CreateBuilder<M>> {
        (0..self.count)
            .map(|index| self.factory.build(index, &self.sequences, outer))
            .collect()
    }
}

impl<M: Model> Clone for Many<M> {
    fn clone(&self) -> Self {
        Self {
            factory: self.factory.clone(),
            count: self.count,
            sequences: self.sequences.clone(),
        }
    }
}

impl<M: Model> fmt::Debug for Many<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Many")
            .field("factory", &self.factory)
            .field("count", &self.count)
            .finish_non_exhaustive()
    }
}

// Parents.

/// A parent a factory creates before the insert, or picks from the recycled models.
struct FactoryParent<M: Model, N: Model> {
    source: Source<N>,
    assign: Rc<dyn Fn(N) -> Assigned<M>>,
}

/// Where a factory parent comes from: a new model for each create, or one shared by them all.
enum Source<N: Model> {
    Each(Factory<N>),
    Shared(Rc<RefCell<Option<N>>>, Factory<N>),
}

impl<N: Model> Clone for Source<N> {
    fn clone(&self) -> Self {
        match self {
            Self::Each(factory) => Self::Each(factory.clone()),
            Self::Shared(created, factory) => Self::Shared(created.clone(), factory.clone()),
        }
    }
}

impl<N: Model> Source<N> {
    /// A model there's no need to create: the shared one once created, or a recycled one.
    fn existing(&self, recycle: &Recycle) -> Option<N> {
        if let Self::Shared(created, _) = self
            && let Some(model) = created.borrow().clone()
        {
            return Some(model);
        }
        let models = recycle.models::<N>()?;
        Some(models[Faker::new().index(models.len())].clone())
    }
}

impl<M: Model, N: Model + Hooks> PendingParent<M> for FactoryParent<M, N> {
    fn recycled(&self, recycle: &Recycle) -> Option<Assigned<M>> {
        self.source.existing(recycle).map(|model| (self.assign)(model))
    }

    fn create(self: Box<Self>, recycle: Recycle) -> Boxed<'static, Result<Assigned<M>>> {
        Box::pin(async move {
            if let Some(model) = self.source.existing(&recycle) {
                return Ok((self.assign)(model));
            }
            let model = match &self.source {
                Source::Each(factory) => factory.build(0, &[], &recycle).await?,
                Source::Shared(created, factory) => {
                    let model = factory.build(0, &[], &recycle).await?;
                    *created.borrow_mut() = Some(model.clone());
                    model
                }
            };
            Ok((self.assign)(model))
        })
    }
}

#[track_caller]
fn pending_parent<M: Model, N: Model + Hooks>(
    relation: &'static dyn AnyRelation<M, N>,
    source: Source<N>,
) -> Assigned<M> {
    super::write::check_parent(relation);
    let assign = Rc::new(move |model: N| parent(relation, Some(model)));
    Assigned::pending(
        relation.meta().parent_column,
        Box::new(FactoryParent { source, assign }),
    )
}

fn pending_morph<M: Model, E: Morph, N: MorphOf<E> + Hooks>(
    definition: &'static MorphDef<M, E>,
    source: Source<N>,
) -> Assigned<M> {
    let assign = Rc::new(move |model: N| definition.assignment(Some(model.__into_morph())));
    Assigned::pending(definition.type_column, Box::new(FactoryParent { source, assign }))
}

/// A factory in a `belongs_to` field creates the parent first, in the create's transaction.
impl<N: Model + Hooks> NewParent<N> for Factory<N> {
    #[track_caller]
    fn __assign_parent<M: Model>(self, relation: &'static dyn AnyRelation<M, N>) -> Assigned<M> {
        pending_parent(relation, Source::Each(self))
    }
}

/// A factory in a `morph_to` field creates the parent first, in the create's transaction.
impl<E: Morph, N: MorphOf<E> + Hooks> NewMorphParent<E> for Factory<N> {
    fn __assign_morph<M: Model>(self, definition: &'static MorphDef<M, E>) -> Assigned<M> {
        pending_morph(definition, Source::Each(self))
    }
}

/// The parent [`Factory::for_`] gives every model: a model, or one a factory creates once.
#[doc(hidden)]
pub struct Shared<N: Model>(SharedParent<N>);

enum SharedParent<N: Model> {
    Model(N),
    Factory(Source<N>),
}

impl<N: Model> Clone for Shared<N> {
    fn clone(&self) -> Self {
        Self(match &self.0 {
            SharedParent::Model(model) => SharedParent::Model(model.clone()),
            SharedParent::Factory(source) => SharedParent::Factory(source.clone()),
        })
    }
}

impl<N: Model + Hooks> NewParent<N> for Shared<N> {
    fn __assign_parent<M: Model>(self, relation: &'static dyn AnyRelation<M, N>) -> Assigned<M> {
        match self.0 {
            SharedParent::Model(model) => parent(relation, Some(model)),
            SharedParent::Factory(source) => pending_parent(relation, source),
        }
    }
}

impl<E: Morph, N: MorphOf<E> + Hooks> NewMorphParent<E> for Shared<N> {
    fn __assign_morph<M: Model>(self, definition: &'static MorphDef<M, E>) -> Assigned<M> {
        match self.0 {
            SharedParent::Model(model) => definition.assignment(Some(model.__into_morph())),
            SharedParent::Factory(source) => pending_morph(definition, source),
        }
    }
}

/// A parent for [`Factory::for_`]: a model, `&user`, or a factory, which creates one parent for
/// every model.
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be the parent `for_` gives every model",
    label = "expected a model, a `&` to one, or a factory",
    note = "to create a related model inside the create, use the definition, a state or `create!`"
)]
pub trait ForParent<N: Model> {
    #[doc(hidden)]
    fn __shared(self) -> Shared<N>;
}

impl<N: Model> ForParent<N> for N {
    fn __shared(self) -> Shared<N> {
        Shared(SharedParent::Model(self))
    }
}

impl<N: Model> ForParent<N> for &N {
    fn __shared(self) -> Shared<N> {
        Shared(SharedParent::Model(self.clone()))
    }
}

impl<N: Model + Hooks> ForParent<N> for Factory<N> {
    fn __shared(self) -> Shared<N> {
        Shared(SharedParent::Factory(Source::Shared(Rc::default(), self)))
    }
}

/// Models for [`Factory::recycle`]: one, by value or `&`, or a list.
pub trait IntoModels<N: Model> {
    #[doc(hidden)]
    fn __models(self) -> Vec<N>;
}

impl<N: Model> IntoModels<N> for N {
    fn __models(self) -> Vec<N> {
        vec![self]
    }
}

impl<N: Model> IntoModels<N> for &N {
    fn __models(self) -> Vec<N> {
        vec![self.clone()]
    }
}

impl<N: Model> IntoModels<N> for Vec<N> {
    fn __models(self) -> Vec<N> {
        self
    }
}

impl<N: Model> IntoModels<N> for &Vec<N> {
    fn __models(self) -> Vec<N> {
        self.clone()
    }
}

impl<N: Model> IntoModels<N> for &[N] {
    fn __models(self) -> Vec<N> {
        self.to_vec()
    }
}

impl<N: Model, const K: usize> IntoModels<N> for [N; K] {
    fn __models(self) -> Vec<N> {
        self.into()
    }
}

// Children.

/// The related models [`Factory::has`] creates or attaches for each model. Not public API.
#[doc(hidden)]
pub struct ChildRows<N: Model> {
    source: ChildSource<N>,
    join: Join<N::Db>,
}

enum ChildSource<N: Model> {
    /// Models a factory creates; `one` for a factory without `count`.
    Factory { many: Many<N>, one: bool },
    /// Existing models, which a many-to-many relation attaches.
    Models(Rc<Vec<N>>),
}

/// The join-table columns of the rows a many-to-many relation attaches.
enum Join<DB: crate::Backend> {
    None,
    Same(Values<DB>),
    Each(Rc<dyn Fn(usize) -> Values<DB>>),
}

impl<DB: crate::Backend> Join<DB> {
    fn at(&self, index: usize) -> Values<DB> {
        match self {
            Self::None => Values::new(),
            Self::Same(values) => values.clone(),
            Self::Each(values) => values(index),
        }
    }
}

impl<N: Model> Clone for ChildRows<N> {
    fn clone(&self) -> Self {
        Self {
            source: match &self.source {
                ChildSource::Factory { many, one } => ChildSource::Factory {
                    many: many.clone(),
                    one: *one,
                },
                ChildSource::Models(models) => ChildSource::Models(models.clone()),
            },
            join: match &self.join {
                Join::None => Join::None,
                Join::Same(values) => Join::Same(values.clone()),
                Join::Each(values) => Join::Each(values.clone()),
            },
        }
    }
}

impl<N: Model + Hooks> ChildRows<N> {
    fn factory(many: Many<N>, one: bool) -> Self {
        Self {
            source: ChildSource::Factory { many, one },
            join: Join::None,
        }
    }

    fn models(models: Vec<N>) -> Self {
        Self {
            source: ChildSource::Models(Rc::new(models)),
            join: Join::None,
        }
    }
}

/// What a relation method returns, for [`Factory::has`]: a relation query (`has_one`,
/// `has_many` and their morph forms) or a many-to-many relation. Not public API.
#[doc(hidden)]
pub trait HasQuery<M: Model>: RelationQuery<Related: Hooks> + 'static {
    fn __create(
        self,
        model: M,
        relation: &'static dyn AnyRelation<M, Self::Related>,
        children: ChildRows<Self::Related>,
        recycle: Recycle,
    ) -> Boxed<'static, Result<M>>;
}

impl<M: Model, N: Model + Hooks> HasQuery<M> for Builder<N, N::Db> {
    fn __create(
        self,
        mut model: M,
        relation: &'static dyn AnyRelation<M, N>,
        children: ChildRows<N>,
        recycle: Recycle,
    ) -> Boxed<'static, Result<M>> {
        Box::pin(async move {
            let ChildSource::Factory { many, one } = children.source else {
                unreachable!("a one-or-many relation takes only factories")
            };
            let meta = relation.meta();
            if meta.kind == Kind::HasOne && !(one || many.count == 1) {
                return Err(Error::InvalidQuery(
                    "`has` on a `has_one` relation takes one factory, without `count`",
                ));
            }
            let created = self.create_many(many.builds(&recycle)).await?;
            store_children(relation, &mut model, created);
            Ok(model)
        })
    }
}

impl<M: Model, N: Model + Hooks, J: 'static> HasQuery<M> for ManyToMany<M, N, J> {
    fn __create(
        self,
        mut model: M,
        relation: &'static dyn AnyRelation<M, N>,
        children: ChildRows<N>,
        recycle: Recycle,
    ) -> Boxed<'static, Result<M>> {
        Box::pin(async move {
            let related: Vec<N> = match &children.source {
                ChildSource::Factory { many, .. } => {
                    let mut created = Vec::with_capacity(many.count);
                    for create in many.builds(&recycle) {
                        created.push(create.await?);
                    }
                    created
                }
                ChildSource::Models(models) => models.to_vec(),
            };
            let items: Vec<(&N, Values<N::Db>)> = related
                .iter()
                .enumerate()
                .map(|(index, related)| (related, children.join.at(index)))
                .collect();
            self.attach(items).await?;
            relation
                .load(std::slice::from_mut(&mut model), &super::query::<N>(), false)
                .await?;
            Ok(model)
        })
    }
}

/// Related models for [`Factory::has`] through the relation method returning `Q`: a factory, one
/// with `count`, and for a many-to-many relation also existing models, alone or with join
/// columns.
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be the related models `has` creates through this relation",
    label = "expected a factory of the related model",
    note = "a `has_one` or `has_many` relation takes a factory; a many-to-many relation also takes models, or \
            `(models, db::values! {{ .. }})`, `(models, joined!(..))` or `(models, |index| db::values! {{ .. }})`"
)]
pub trait IntoChildren<M: Model, Q: RelationQuery> {
    #[doc(hidden)]
    fn __children(self) -> ChildRows<Q::Related>;
}

impl<M: Model, N: Model + Hooks> IntoChildren<M, Builder<N, N::Db>> for Factory<N> {
    fn __children(self) -> ChildRows<N> {
        ChildRows::factory(self.count(1), true)
    }
}

impl<M: Model, N: Model + Hooks> IntoChildren<M, Builder<N, N::Db>> for Many<N> {
    fn __children(self) -> ChildRows<N> {
        ChildRows::factory(self, false)
    }
}

impl<M: Model, N: Model + Hooks, J> IntoChildren<M, ManyToMany<M, N, J>> for Factory<N> {
    fn __children(self) -> ChildRows<N> {
        ChildRows::factory(self.count(1), true)
    }
}

impl<M: Model, N: Model + Hooks, J> IntoChildren<M, ManyToMany<M, N, J>> for Many<N> {
    fn __children(self) -> ChildRows<N> {
        ChildRows::factory(self, false)
    }
}

impl<M: Model, N: Model + Hooks, J> IntoChildren<M, ManyToMany<M, N, J>> for &N {
    fn __children(self) -> ChildRows<N> {
        ChildRows::models(vec![self.clone()])
    }
}

impl<M: Model, N: Model + Hooks, J> IntoChildren<M, ManyToMany<M, N, J>> for Vec<N> {
    fn __children(self) -> ChildRows<N> {
        ChildRows::models(self)
    }
}

impl<M: Model, N: Model + Hooks, J> IntoChildren<M, ManyToMany<M, N, J>> for &Vec<N> {
    fn __children(self) -> ChildRows<N> {
        ChildRows::models(self.clone())
    }
}

impl<M: Model, N: Model + Hooks, J> IntoChildren<M, ManyToMany<M, N, J>> for &[N] {
    fn __children(self) -> ChildRows<N> {
        ChildRows::models(self.to_vec())
    }
}

impl<M: Model, N: Model + Hooks, J, const K: usize> IntoChildren<M, ManyToMany<M, N, J>> for [N; K] {
    fn __children(self) -> ChildRows<N> {
        ChildRows::models(self.into())
    }
}

impl<M: Model, N: Model + Hooks, J, const K: usize> IntoChildren<M, ManyToMany<M, N, J>> for &[N; K] {
    fn __children(self) -> ChildRows<N> {
        ChildRows::models(self.to_vec())
    }
}

/// Related models, and the join-table columns for each.
impl<M, N, J, C> IntoChildren<M, ManyToMany<M, N, J>> for (C, Values<N::Db>)
where
    M: Model,
    N: Model + Hooks,
    C: IntoChildren<M, ManyToMany<M, N, J>>,
{
    fn __children(self) -> ChildRows<N> {
        ChildRows {
            join: Join::Same(self.1),
            ..self.0.__children()
        }
    }
}

/// Related models, and the typed join row's columns for each, from `joined!`.
impl<M, N, J, C> IntoChildren<M, ManyToMany<M, N, J>> for (C, JoinValues<J, N::Db>)
where
    M: Model,
    N: Model + Hooks,
    C: IntoChildren<M, ManyToMany<M, N, J>>,
{
    fn __children(self) -> ChildRows<N> {
        ChildRows {
            join: Join::Same(self.1.into_values()),
            ..self.0.__children()
        }
    }
}

/// Related models, and the join-table columns of each by its zero-based index.
impl<M, N, J, C, F> IntoChildren<M, ManyToMany<M, N, J>> for (C, F)
where
    M: Model,
    N: Model + Hooks,
    C: IntoChildren<M, ManyToMany<M, N, J>>,
    F: Fn(usize) -> Values<N::Db> + 'static,
{
    fn __children(self) -> ChildRows<N> {
        ChildRows {
            join: Join::Each(Rc::new(self.1)),
            ..self.0.__children()
        }
    }
}

// Creates made elsewhere.

impl<M: Model + Hooks> CreateBuilder<M> {
    /// Creates related models with this one, as [`Factory::has`] does:
    /// `create!(User::factory() { name: "Taylor" }).has(User::posts, Post::factory().count(3))`.
    pub fn has<F, Q, C>(self, relation: F, children: C) -> Self
    where
        F: Fn(&M) -> Q + Copy + 'static,
        Q: HasQuery<M>,
        C: IntoChildren<M, Q>,
    {
        let children = children.__children();
        let after: After<M> = Box::new(move |model: M, recycle: Recycle| {
            let query = relation(&model);
            query.__create(model, relation_of::<M, Q::Related, F>(), children, recycle)
        });
        self.after_children(after)
    }

    /// Recycles `models` in this create and the factories it uses, as [`Factory::recycle`] does.
    pub fn recycle<N: Model>(self, models: impl IntoModels<N>) -> Self {
        self.recycling(&Recycle::default().with(models.__models()))
    }
}
