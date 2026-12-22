//! Creating and updating models.

use std::any::{Any, TypeId};
use std::fmt;
use std::future::{Future, IntoFuture};
use std::ops::{Add, Sub};
use std::pin::Pin;
use std::rc::Rc;

use samavaya_db::query_result::QueryResult;

use super::__private::spread;
use super::many_to_many::ManyToMany;
use super::morph::{Morph, MorphDef, MorphOf, MorphParent, MorphQuery, MorphValue, MorphVisitor, NewMorphParent};
use super::relation::{AnyRelation, Kind, NewParent, Parent, ParentValue, Related, RelationQuery};
use super::{Hooks, Model, connection_of, events, key_of, target, with_trashed};
use crate::backend::Dialect;
use crate::backend::sealed::Sealed;
use crate::db::{Builder, Column, Values};
use crate::error::{Error, Result};
use crate::query::{Boxed, Expr, IntoExpr, Operand, compile_for, execute};
use crate::sql::ast::{self, Arithmetic, Assignment, Insert, InsertSource, Selection, Statement, Table, Update};

/// A value for a field of type `T`: a `T`, a `&T` (cloned), a `&str` for a `String` field, and a
/// `T` or `&T` for an `Option<T>` field.
#[diagnostic::on_unimplemented(
    message = "a `{Self}` can't be written to a field of type `{T}`",
    label = "expected a `{T}` or a `&{T}`"
)]
pub trait FieldValue<T> {
    /// Converts `self` into the field's type.
    fn into_field(self) -> T;
}

impl<T> FieldValue<T> for T {
    fn into_field(self) -> T {
        self
    }
}

impl<T: Clone> FieldValue<T> for &T {
    fn into_field(self) -> T {
        self.clone()
    }
}

impl<T> FieldValue<Option<T>> for T {
    fn into_field(self) -> Option<T> {
        Some(self)
    }
}

impl<T: Clone> FieldValue<Option<T>> for &T {
    fn into_field(self) -> Option<T> {
        Some(self.clone())
    }
}

impl FieldValue<String> for &str {
    fn into_field(self) -> String {
        self.to_owned()
    }
}

impl FieldValue<Option<String>> for &str {
    fn into_field(self) -> Option<String> {
        Some(self.to_owned())
    }
}

/// A field value of a type erased for drafts and updates. Not public API.
#[doc(hidden)]
pub trait DraftValue<DB: crate::Backend> {
    fn as_any(&self) -> &dyn Any;

    fn as_any_mut(&mut self) -> &mut dyn Any;

    fn expr(&self) -> Expr<DB>;

    /// Writes the value into `field`, if it has the value's type.
    fn assign_to(&self, field: &mut dyn Any) -> bool;
}

impl<DB: crate::Backend, T: IntoExpr<DB> + Clone + 'static> DraftValue<DB> for T {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn expr(&self) -> Expr<DB> {
        self.clone().into_expr()
    }

    fn assign_to(&self, field: &mut dyn Any) -> bool {
        match field.downcast_mut::<T>() {
            Some(field) => {
                *field = self.clone();
                true
            }
            None => false,
        }
    }
}

/// A column and its value, type-erased.
type Entry<M> = (&'static str, Box<dyn DraftValue<<M as Model>::Db>>);

/// The columns an insert is about to write, which a `creating` hook can read and change.
pub struct Draft<M: Model> {
    entries: Vec<Entry<M>>,
}

impl<M: Model> Draft<M> {
    fn new() -> Self {
        Self { entries: Vec::new() }
    }

    /// Sets `column` to `value`, replacing a value set before.
    pub fn set<T, V>(&mut self, column: Column<M, T>, value: V)
    where
        T: IntoExpr<M::Db> + Clone + 'static,
        V: FieldValue<T>,
    {
        self.insert(column.name(), Box::new(value.into_field()));
    }

    /// The value set for `column`, if any.
    pub fn get<T: 'static>(&self, column: Column<M, T>) -> Option<&T> {
        self.entries
            .iter()
            .find(|(name, _)| *name == column.name())
            .and_then(|(_, value)| value.as_any().downcast_ref())
    }

    /// The value set for `column`, to change in place.
    pub fn get_mut<T: 'static>(&mut self, column: Column<M, T>) -> Option<&mut T> {
        self.entries
            .iter_mut()
            .find(|(name, _)| *name == column.name())
            .and_then(|(_, value)| value.as_any_mut().downcast_mut())
    }

    /// Whether `column` is set.
    pub fn has<T>(&self, column: Column<M, T>) -> bool {
        self.contains(column.name())
    }

    /// Unsets `column`, so the insert leaves it to its default.
    pub fn remove<T>(&mut self, column: Column<M, T>) {
        self.entries.retain(|(name, _)| *name != column.name());
    }

    #[doc(hidden)]
    pub fn contains(&self, column: &str) -> bool {
        self.entries.iter().any(|(name, _)| *name == column)
    }

    #[doc(hidden)]
    pub fn insert(&mut self, column: &'static str, value: Box<dyn DraftValue<M::Db>>) {
        match self.entries.iter_mut().find(|(name, _)| *name == column) {
            Some(entry) => entry.1 = value,
            None => self.entries.push((column, value)),
        }
    }
}

impl<M: Model> fmt::Debug for Draft<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Draft")
            .field("model", &M::NAME)
            .field(
                "columns",
                &self.entries.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
            )
            .finish()
    }
}

/// What an update changes: the model before and after, and the columns that differ.
pub struct Changes<M: Model> {
    pub(super) before: M,
    pub(super) after: M,
    pub(super) columns: Vec<&'static str>,
}

impl<M: Model> Changes<M> {
    /// Whether `column` changed: for an embedded field, any of its columns.
    pub fn has<T>(&self, column: Column<M, T>) -> bool {
        self.columns.contains(&column.name())
            || M::__embedded(column.name()).is_some_and(|columns| columns.iter().any(|c| self.columns.contains(c)))
    }

    /// The columns that changed. Incremented columns are among them.
    pub fn columns(&self) -> &[&'static str] {
        &self.columns
    }

    /// The value of `column` before the update.
    ///
    /// # Panics
    ///
    /// Panics if `column` isn't one of the model's columns, which `#[model]` rules out.
    pub fn old<T: 'static>(&self, column: Column<M, T>) -> &T {
        field(&self.before, column)
    }

    /// The value of `column` after the update. An incremented column's new value is known only
    /// after the write: here it is still the old one.
    ///
    /// # Panics
    ///
    /// Panics if `column` isn't one of the model's columns.
    #[allow(clippy::new_ret_no_self, reason = "`new` is the new value, beside `old`")]
    pub fn new<T: 'static>(&self, column: Column<M, T>) -> &T {
        field(&self.after, column)
    }

    /// The model before the update.
    pub fn before(&self) -> &M {
        &self.before
    }
}

fn field<M: Model, T: 'static>(model: &M, column: Column<M, T>) -> &T {
    model
        .__field(column.name())
        .and_then(|field| field.downcast_ref())
        .unwrap_or_else(|| panic!("`{}` has no column `{}`", M::NAME, column.name()))
}

impl<M: Model> Clone for Changes<M> {
    fn clone(&self) -> Self {
        Self {
            before: self.before.clone(),
            after: self.after.clone(),
            columns: self.columns.clone(),
        }
    }
}

impl<M: Model + fmt::Debug> fmt::Debug for Changes<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Changes")
            .field("columns", &self.columns)
            .field("before", &self.before)
            .field("after", &self.after)
            .finish()
    }
}

/// What a create writes a field through: a column, or a `belongs_to` or `morph_to` relation,
/// which sets the foreign key and the loaded relation. Not public API.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "a `{V}` can't be written to this field",
    label = "expected a value of the field's type",
    note = "a `belongs_to` or `morph_to` field takes a `&` to its model or a create of one, and other relation fields a \
            create or an array or `Vec` of them"
)]
pub trait Field<M: Model, V> {
    fn __assign(self, value: V) -> Assigned<M>;
}

/// A [`Field`] an update writes too. It leaves out the values that create a parent first, such
/// as a factory, which only a create runs. Not public API.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "an update can't write a `{V}` to this field",
    label = "expected a value of the field's type, or for a `belongs_to` or `morph_to` field, a `&` to its model",
    note = "only a create makes related models: in an update, create a parent first and pass a `&` to it, and create \
            children through their relation, such as `create!(post.comments() {{ .. }})`"
)]
pub trait UpdateField<M: Model, V>: Field<M, V> {}

/// What sets an assigned relation on a model in memory.
pub(crate) type Apply<M> = Box<dyn FnOnce(&mut M)>;

/// A column and the value a write sets it to.
pub(crate) type ColumnValue<M> = (&'static str, Box<dyn DraftValue<<M as Model>::Db>>);

/// A field assignment: a column and its value, and for a relation, what sets it in memory.
#[doc(hidden)]
pub struct Assigned<M: Model> {
    column: &'static str,
    /// The column's value; none for a parent created before the insert.
    value: Option<Box<dyn DraftValue<M::Db>>>,
    /// A second column a `MorphTo` sets: its key column.
    extra: Option<ColumnValue<M>>,
    apply: Option<Apply<M>>,
    /// A parent a factory creates before the insert, which sets `column`.
    pending: Option<Box<dyn PendingParent<M>>>,
    /// Children to create after the insert, through a child relation; no column is set then.
    children: Option<After<M>>,
}

impl<M: Model> Assigned<M> {
    /// Children `after` creates, once the model is inserted.
    fn children(after: After<M>) -> Self {
        Self {
            column: "",
            value: None,
            extra: None,
            apply: None,
            pending: None,
            children: Some(after),
        }
    }

    /// A `MorphTo` assignment: both columns, and what sets the fields and the relation.
    pub(crate) fn morph(first: ColumnValue<M>, second: ColumnValue<M>, apply: Apply<M>) -> Self {
        Self {
            column: first.0,
            value: Some(first.1),
            extra: Some(second),
            apply: Some(apply),
            pending: None,
            children: None,
        }
    }

    /// A relation whose parent is created, or found among recycled models, before the insert.
    pub(crate) fn pending(column: &'static str, pending: Box<dyn PendingParent<M>>) -> Self {
        Self {
            column,
            value: None,
            extra: None,
            apply: None,
            pending: Some(pending),
            children: None,
        }
    }
}

/// A parent a create makes before its insert, in its transaction: a nested `create!`, or a
/// factory's. It sets the relation's columns. Not public API.
pub(crate) trait PendingParent<M: Model> {
    /// The assignment from a recycled model, without creating one: what a bulk insert uses.
    #[cfg_attr(not(feature = "factory"), allow(dead_code))]
    fn recycled(&self, recycle: &Recycle) -> Option<Assigned<M>>;

    /// Creates the parent, or picks a recycled one, and assigns it.
    fn create(self: Box<Self>, recycle: Recycle) -> Boxed<'static, Result<Assigned<M>>>;
}

/// Models a factory reuses wherever its create tree would create a model of their type, by type.
/// Not public API.
#[doc(hidden)]
#[derive(Clone, Default)]
pub struct Recycle(Option<Rc<Vec<Recycled>>>);

/// Models of one type: a `Vec` of them, and its type.
type Recycled = (TypeId, Rc<dyn Any>);

#[cfg_attr(not(feature = "factory"), allow(dead_code))]
impl Recycle {
    /// These models with `models` added, which replace earlier models of their type.
    pub(crate) fn with<N: 'static>(&self, models: Vec<N>) -> Self {
        let mut all: Vec<Recycled> = self.0.as_deref().cloned().unwrap_or_default();
        all.retain(|(id, _)| *id != TypeId::of::<N>());
        all.push((TypeId::of::<N>(), Rc::new(models)));
        Self(Some(Rc::new(all)))
    }

    /// These models and `outer`'s, these winning for a type both have.
    pub(crate) fn over(&self, outer: &Self) -> Self {
        match (&self.0, &outer.0) {
            (None, _) => outer.clone(),
            (_, None) => self.clone(),
            (Some(inner), Some(outer)) => {
                let mut all: Vec<Recycled> = outer
                    .iter()
                    .filter(|(id, _)| inner.iter().all(|(inner, _)| inner != id))
                    .cloned()
                    .collect();
                all.extend(inner.iter().cloned());
                Self(Some(Rc::new(all)))
            }
        }
    }

    /// The models of type `N`, if any.
    pub(crate) fn models<N: 'static>(&self) -> Option<&[N]> {
        let (_, models) = self.0.as_deref()?.iter().find(|(id, _)| *id == TypeId::of::<N>())?;
        models
            .downcast_ref::<Vec<N>>()
            .map(Vec::as_slice)
            .filter(|models| !models.is_empty())
    }
}

impl<M: Model, T, V> Field<M, V> for Column<M, T>
where
    T: IntoExpr<M::Db> + Clone + 'static,
    V: FieldValue<T>,
{
    fn __assign(self, value: V) -> Assigned<M> {
        Assigned {
            column: self.name(),
            value: Some(Box::new(value.into_field())),
            extra: None,
            apply: None,
            pending: None,
            children: None,
        }
    }
}

impl<M: Model, T, V> UpdateField<M, V> for Column<M, T>
where
    T: IntoExpr<M::Db> + Clone + 'static,
    V: FieldValue<T>,
{
}

/// The assignment of `value` to a `belongs_to` relation.
pub(crate) fn parent<M: Model, N: Model>(relation: &'static dyn AnyRelation<M, N>, value: Option<N>) -> Assigned<M> {
    let (column, value, apply) = relation.assignment(value);
    Assigned {
        column,
        value: Some(value),
        extra: None,
        apply: Some(apply),
        pending: None,
        children: None,
    }
}

impl<M: Model, N: Model, V: NewParent<N>> Field<M, V> for Parent<M, N> {
    fn __assign(self, value: V) -> Assigned<M> {
        value.__assign_parent(self.relation())
    }
}

impl<M: Model, N: Model, V: ParentValue<N>> UpdateField<M, V> for Parent<M, N> {}

impl<M: Model, E: Morph, V: NewMorphParent<E>> Field<M, V> for MorphParent<M, E> {
    fn __assign(self, value: V) -> Assigned<M> {
        value.__assign_morph(self.definition())
    }
}

impl<M: Model, E: Morph, V: MorphValue<E>> UpdateField<M, V> for MorphParent<M, E> {}

/// What a relation method returns, as an assignment reads it. Not public API.
#[doc(hidden)]
pub trait AssignMethod<M: Model, V> {
    fn __assign<F: 'static>(value: V) -> Assigned<M>;
}

/// An [`AssignMethod`] an update takes too, as an [`UpdateField`]. Not public API.
#[doc(hidden)]
pub trait UpdateMethod<M: Model, V>: AssignMethod<M, V> {}

impl<M: Model, Q: RelationQuery, V: NewParent<Q::Related>> AssignMethod<M, V> for Q {
    #[track_caller]
    fn __assign<F: 'static>(value: V) -> Assigned<M> {
        value.__assign_parent(super::relation::relation_of::<M, Q::Related, F>())
    }
}

impl<M: Model, Q: RelationQuery, V: ParentValue<Q::Related>> UpdateMethod<M, V> for Q {}

impl<M: Model, E: Morph, V: MorphValue<E>> UpdateMethod<M, V> for MorphQuery<M, E> {}

impl<M: Model, E: Morph, V: NewMorphParent<E>> AssignMethod<M, V> for MorphQuery<M, E> {
    #[track_caller]
    fn __assign<F: 'static>(value: V) -> Assigned<M> {
        value.__assign_morph(super::morph::morph_of::<M, E, F>())
    }
}

/// A `belongs_to` relation method, `Post::user`, set to a model, or a `MorphTo` method,
/// `Comment::commentable`.
impl<M, Q, F, V> Field<M, V> for F
where
    M: Model,
    Q: AssignMethod<M, V>,
    F: Fn(&M) -> Q + Copy + 'static,
{
    #[track_caller]
    fn __assign(self, value: V) -> Assigned<M> {
        Q::__assign::<F>(value)
    }
}

impl<M, Q, F, V> UpdateField<M, V> for F
where
    M: Model,
    Q: UpdateMethod<M, V>,
    F: Fn(&M) -> Q + Copy + 'static,
{
}

/// Something columns can be set on: a create, a model update, or a query update. Fill structs
/// write through it.
pub trait Setter<M: Model>: Sized {
    /// Sets `column` to `value`.
    fn set<T, V>(self, column: Column<M, T>, value: V) -> Self
    where
        T: IntoExpr<M::Db> + Clone + 'static,
        V: FieldValue<T>;

    /// Whether `column` (a column's name, or an embedded field's) is set already.
    #[doc(hidden)]
    fn __has(&self, column: &'static str) -> bool;
}

/// A struct whose fields a create or update writes, from `#[derive(Fill)]`: only the columns it
/// lists, so request input can't set others.
///
/// ```rust,ignore
/// #[derive(Fill)]
/// #[samavaya(fills = Post)]
/// struct NewPost {
///     title: String,
///     #[samavaya(skip)]
///     tag_ids: Vec<i64>,
/// }
///
/// let post = create!(Post { user_id: user.id, ..input }).await?;
/// update!(post { ..&input }).await?;
/// ```
///
/// Fields named beside `..input` win over the struct's, as in a struct literal, so `user_id`
/// above is the user's even if the struct has one too.
///
/// Each field writes the model's field of the same name, or the one `#[samavaya(rename = "..")]`
/// names; `#[samavaya(skip)]` fields write nothing. A reference fills by cloning.
///
/// An `Option` field writes `NULL` when it is `None`. For a form that sends only what changed,
/// `#[samavaya(sometimes)]` makes a field write its column only when it holds a value; its type
/// is an [`OptionalValue`], such as an `Option`:
///
/// ```rust,ignore
/// #[derive(Fill)]
/// #[samavaya(fills = User)]
/// struct EditProfile {
///     #[samavaya(sometimes)]
///     name: Option<String>,
///     // `None` leaves the bio alone, and `Some(None)` clears it.
///     #[samavaya(sometimes)]
///     bio: Option<Option<String>>,
/// }
///
/// update!(user { ..input }).await?;
/// ```
///
/// An update whose fields are all left out writes nothing. A create checks its required columns
/// when it runs, so a required one left out is an error.
///
/// A type that always holds a value fails to compile:
///
/// ```compile_fail
/// # use samavaya::model::{Fill, model};
/// # #[model] pub struct Tag { pub id: i64, pub name: String }
/// #[derive(Fill)]
/// #[samavaya(fills = Tag)]
/// struct EditTag { #[samavaya(sometimes)] name: String }
/// ```
///
/// ```
/// # use samavaya::model::{Fill, model};
/// # #[model] pub struct Tag { pub id: i64, pub name: String }
/// #[derive(Fill)]
/// #[samavaya(fills = Tag)]
/// struct EditTag { #[samavaya(sometimes)] name: Option<String> }
/// ```
pub trait Fill<M: Model> {
    /// Sets the struct's columns on `setter`.
    fn fill<S: Setter<M>>(self, setter: S) -> S;
}

/// A value that may be left out, for a `#[samavaya(sometimes)]` field of a [`Fill`] struct: an
/// `Option`, or a type of your own that tells a value left out from one sent empty.
///
/// Implement it for the type and for a reference to it, as filling from `&input` borrows the
/// fields:
///
/// ```
/// use samavaya::model::OptionalValue;
///
/// /// A form field the request may leave out.
/// pub enum Sometimes<T> {
///     Missing,
///     Present(T),
/// }
///
/// impl<T> OptionalValue for Sometimes<T> {
///     type Value = T;
///
///     fn into_optional(self) -> Option<T> {
///         match self {
///             Self::Missing => None,
///             Self::Present(value) => Some(value),
///         }
///     }
/// }
///
/// impl<'a, T> OptionalValue for &'a Sometimes<T> {
///     type Value = &'a T;
///
///     fn into_optional(self) -> Option<&'a T> {
///         match self {
///             Sometimes::Missing => None,
///             Sometimes::Present(value) => Some(value),
///         }
///     }
/// }
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be left out of a fill",
    label = "expected an `Option`, or a type that implements `OptionalValue`",
    note = "without `#[samavaya(sometimes)]`, the field always writes its column"
)]
pub trait OptionalValue {
    /// The value, when there is one.
    type Value;

    /// The value, or `None` to leave the column alone.
    fn into_optional(self) -> Option<Self::Value>;
}

impl<T> OptionalValue for Option<T> {
    type Value = T;

    #[inline]
    fn into_optional(self) -> Option<T> {
        self
    }
}

impl<'a, T> OptionalValue for &'a Option<T> {
    type Value = &'a T;

    #[inline]
    fn into_optional(self) -> Option<&'a T> {
        self.as_ref()
    }
}

/// The columns of a model to copy into a new one, which the model's `replicate` returns.
///
/// A replica holds every column but the key and the timestamps, which the create sets as for
/// any model. It fills a create, `create!(Address { kind: "billing", ..shipping.replicate() })`,
/// where the fields named replace the copied values; through a builder, fill it last, or it
/// fills only the columns not set yet. The new model holds none of the relations the original
/// loaded, since rows such as its children still belong to the original.
///
/// ```rust,ignore
/// let copy = create!(Flight {
///     ..flight.replicate().except((Flight::last_flown_at, Flight::pilot_id))
/// })
/// .await?;
/// ```
#[must_use = "a replica fills a create, such as `create!(Post { ..post.replicate() })`"]
pub struct Replica<'a, M: Model> {
    model: &'a M,
    except: Vec<&'static str>,
}

impl<'a, M: Model> Replica<'a, M> {
    #[doc(hidden)]
    pub fn __new(model: &'a M) -> Self {
        Self {
            model,
            except: Vec::new(),
        }
    }

    /// Leaves out `columns`, so the new row gets their database defaults, or `NULL`: a column,
    /// an array of columns of one type, or a tuple of columns of several.
    pub fn except(mut self, columns: impl ColumnList<M>) -> Self {
        columns.__names(&mut self.except);
        self
    }
}

impl<M: Model> Fill<M> for Replica<'_, M> {
    fn fill<S: Setter<M>>(self, setter: S) -> S {
        self.model.__replicate(setter, &self.except)
    }
}

impl<M: Model> fmt::Debug for Replica<'_, M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Replica")
            .field("model", &M::NAME)
            .field("except", &self.except)
            .finish()
    }
}

/// Columns of a model: a column, an embedded field, an array of either, or a tuple of them.
pub trait ColumnList<M: Model> {
    #[doc(hidden)]
    fn __names(self, names: &mut Vec<&'static str>);
}

impl<M: Model, T> ColumnList<M> for Column<M, T> {
    #[inline]
    fn __names(self, names: &mut Vec<&'static str>) {
        names.push(self.name());
    }
}

impl<M: Model, C: ColumnList<M>, const N: usize> ColumnList<M> for [C; N] {
    fn __names(self, names: &mut Vec<&'static str>) {
        for columns in self {
            columns.__names(names);
        }
    }
}

macro_rules! column_list_tuples {
    ($($name:ident)+) => {
        impl<M: Model, $($name: ColumnList<M>),+> ColumnList<M> for ($($name,)+) {
            #[allow(non_snake_case)]
            fn __names(self, names: &mut Vec<&'static str>) {
                let ($($name,)+) = self;
                $($name.__names(names);)+
            }
        }
    };
}

column_list_tuples!(A);
column_list_tuples!(A B);
column_list_tuples!(A B C);
column_list_tuples!(A B C D);
column_list_tuples!(A B C D E);
column_list_tuples!(A B C D E F);
column_list_tuples!(A B C D E F G);
column_list_tuples!(A B C D E F G H);

// Creating.

/// An insert of one model, from [`create!`](super::create) or `Model::create()`. Await it for
/// the model as stored.
#[must_use = "a create does nothing until awaited"]
pub struct CreateBuilder<M: Model> {
    draft: Draft<M>,
    quiet: bool,
    /// Sets relations assigned to the model, once inserted.
    hydrate: Vec<Apply<M>>,
    /// Create parents before the insert, in its transaction: nested `belongs_to` creates and
    /// factories, by the column each sets.
    parents: Vec<(&'static str, Box<dyn PendingParent<M>>)>,
    /// Models factories reuse rather than create.
    recycle: Recycle,
    /// Run after the insert, in its transaction: a many-to-many create's join row, and nested
    /// creates of children.
    after: Vec<After<M>>,
    /// Whether `after` creates or attaches related models, which an update can't.
    has_children: bool,
    /// Set through a through relation, which can't create: its name, and the relation that can.
    refused: Option<(&'static str, &'static str)>,
}

/// What runs after an insert, in its transaction, given the models factories recycle.
pub(crate) type After<M> = Box<dyn FnOnce(M, Recycle) -> Boxed<'static, Result<M>>>;

impl<M: Model> CreateBuilder<M> {
    #[doc(hidden)]
    pub fn new() -> Self {
        Self {
            draft: Draft::new(),
            quiet: false,
            hydrate: Vec::new(),
            parents: Vec::new(),
            recycle: Recycle::default(),
            after: Vec::new(),
            has_children: false,
            refused: None,
        }
    }

    /// Recycles `recycle`'s models in this create and the creates it makes.
    #[cfg_attr(not(feature = "factory"), allow(dead_code))]
    pub(crate) fn recycling(mut self, recycle: &Recycle) -> Self {
        self.recycle = self.recycle.over(recycle);
        self
    }

    /// Runs `after` once inserted, in the insert's transaction.
    pub(crate) fn after(mut self, after: After<M>) -> Self {
        self.after.push(after);
        self
    }

    /// Creates or attaches related models with `after`, once inserted.
    #[cfg(feature = "factory")]
    pub(crate) fn after_children(mut self, after: After<M>) -> Self {
        self.has_children = true;
        self.after(after)
    }

    /// Sets `field` to `value`: a column (`Post::title`, `"Hello"`), or a `belongs_to` or
    /// `morph_to` relation (`Post::user`, `&user`), which sets its foreign key and loads it. A
    /// create of the related model, `create!(User { .. })`, runs first, in this one's
    /// transaction. [`children`](Self::children) creates the models of the other relations.
    ///
    /// # Panics
    ///
    /// If `field` is a relation other than a `belongs_to` or `morph_to`.
    #[track_caller]
    pub fn set<F: Field<M, V>, V>(mut self, field: F, value: V) -> Self {
        self.assign(field.__assign(value));
        self
    }

    fn assign(&mut self, assigned: Assigned<M>) {
        if let Some(children) = assigned.children {
            self.has_children = true;
            self.after.push(children);
            return;
        }
        // A later value for a column replaces a parent that would have set it.
        self.parents.retain(|(column, _)| *column != assigned.column);
        if let Some(pending) = assigned.pending {
            self.draft.entries.retain(|(column, _)| *column != assigned.column);
            self.parents.push((assigned.column, pending));
            return;
        }
        if let Some(value) = assigned.value {
            self.draft.insert(assigned.column, value);
        }
        if let Some((column, value)) = assigned.extra {
            self.draft.insert(column, value);
        }
        if let Some(apply) = assigned.apply {
            self.hydrate.push(apply);
        }
    }

    /// Creates each of `creates` through `relation`, a `has_one`, `has_many`, morph or
    /// many-to-many relation, after this model and in its transaction, and loads the relation
    /// with them. Calling it again for a relation adds more.
    ///
    /// ```rust,ignore
    /// let post = Post::create()
    ///     .set(Post::title, "Hello")
    ///     .children(Post::comments, bodies.iter().map(|body| create!(Comment { body, .. })))
    ///     .await?;
    /// ```
    ///
    /// In `create!`, the field takes an array or a `Vec`: `create!(Post { title, comments })`.
    ///
    /// # Panics
    ///
    /// If `relation` is a `belongs_to`, whose model is created first: give it to
    /// [`set`](Self::set) instead.
    #[track_caller]
    pub fn children<F, Q>(mut self, relation: F, creates: impl IntoIterator<Item = CreateBuilder<Q::Related>>) -> Self
    where
        F: Fn(&M) -> Q + Copy + 'static,
        Q: ChildQuery,
    {
        let definition = super::relation::relation_of::<M, Q::Related, F>();
        assert!(
            definition.meta().kind != Kind::BelongsTo,
            "{} is a `belongs_to`, whose model is created first: use `set` instead of `children`",
            definition.meta().name
        );
        let creates = creates.into_iter().collect();
        self.assign(Assigned::children(create_children(relation, definition, creates)));
        self
    }

    /// Creates related models with this one, in its transaction: what `create!` does with a
    /// struct literal in a relation field.
    #[doc(hidden)]
    pub fn __nest<F: Nest<M, V>, V>(mut self, field: impl FnOnce(&M::Columns) -> F, value: V) -> Self {
        field(M::__columns()).__nest(&mut self, value);
        self
    }

    #[doc(hidden)]
    pub fn __set<F: Field<M, V>, V>(self, field: impl FnOnce(&M::Columns) -> F, value: V) -> Self {
        self.set(field(M::__columns()), value)
    }

    /// Sets the columns of a fill struct.
    pub fn fill(self, input: impl Fill<M>) -> Self {
        input.fill(self)
    }

    /// Reports no `Created` event, nor events of writes its hooks make, as
    /// [`without_events`](crate::model::without_events) does.
    pub fn quietly(mut self) -> Self {
        self.quiet = true;
        self
    }

    /// The same values as an update of `model`. An error if this creates related models too,
    /// which the update would leave out.
    pub(crate) fn into_update(self, model: &mut M) -> Result<UpdateBuilder<'_, M>> {
        if !self.parents.is_empty() || self.has_children {
            return Err(Error::InvalidQuery(
                "`update_or_create` found a model to update, and an update can't create related models",
            ));
        }
        Ok(UpdateBuilder {
            model,
            sets: self.draft.entries,
            increments: Vec::new(),
            assigns: self.hydrate,
            quiet: self.quiet,
        })
    }

    /// Inserts the model and returns it as stored, with the relations assigned to it.
    pub(crate) async fn run(self) -> Result<M>
    where
        M: Hooks,
    {
        if self.quiet {
            events::without_events(self.write()).await
        } else {
            self.write().await
        }
    }

    async fn write(mut self) -> Result<M>
    where
        M: Hooks,
    {
        if let Some((relation, through)) = self.refused {
            return Err(Error::ReadOnlyRelation { relation, through });
        }
        if self.parents.is_empty() && self.after.is_empty() {
            return self.insert().await;
        }
        let parents = std::mem::take(&mut self.parents);
        let after = std::mem::take(&mut self.after);
        let recycle = self.recycle.clone();
        let connection = connection_of::<M>()?;
        connection
            .transaction(async |_| {
                for (_, parent) in parents {
                    self.assign(parent.create(recycle.clone()).await?);
                }
                // Boxed, to keep this future small.
                let mut model = Box::pin(self.insert()).await?;
                for after in after {
                    model = after(model, recycle.clone()).await?;
                }
                Ok(model)
            })
            .await
    }

    async fn insert(self) -> Result<M>
    where
        M: Hooks,
    {
        let Self {
            mut draft,
            quiet: _,
            hydrate,
            parents: _,
            recycle: _,
            after: _,
            has_children: _,
            refused: _,
        } = self;
        M::__prepare(&mut draft);
        M::creating(&mut draft).await?;
        check_required(&draft)?;

        let key = draft
            .entries
            .iter()
            .find(|(name, _)| *name == M::KEY)
            .map(|(_, value)| value.expr());
        let (columns, values): (Vec<_>, Vec<_>) = draft
            .entries
            .iter()
            .flat_map(|(name, value)| spread::<M>(name, value.expr()))
            .map(|(column, value)| (column.into(), value.0))
            .unzip();
        let mut insert = Insert {
            table: Table::new(M::TABLE),
            columns,
            source: if values.is_empty() {
                InsertSource::Defaults
            } else {
                InsertSource::Values(vec![values])
            },
            conflict: None,
            returning: Vec::new(),
        };

        let row = target::<M>()
            .run(async |conn| {
                if M::Db::dialect(conn) != Dialect::MySql {
                    insert.returning = vec![Selection {
                        expr: ast::Expr::All(None),
                        alias: None,
                    }];
                    let compiled = compile_for::<M::Db>(conn, &Statement::Insert(insert))?;
                    return M::Db::fetch_optional(conn, compiled)
                        .await?
                        .ok_or_else(|| samavaya_db::Error::RowNotFound.into());
                }

                // MySQL has no `RETURNING`: read the row back by its key.
                let compiled = compile_for::<M::Db>(conn, &Statement::Insert(insert))?;
                let result = M::Db::execute(conn, compiled).await?;
                let key = match key {
                    Some(key) => key,
                    None => {
                        let id = result
                            .last_insert_id()
                            .ok_or(Error::InvalidQuery("the insert generated no key"))?;
                        Expr(ast::Expr::Value(M::Db::int(id)))
                    }
                };
                let select = with_trashed::<M>().filter(Column::<M, M::Key>::new(M::TABLE, M::KEY).expr().eq(key));
                let compiled =
                    compile_for::<M::Db>(conn, &Statement::Query(ast::Query::Select(Box::new(select.select))))?;
                M::Db::fetch_optional(conn, compiled)
                    .await?
                    .ok_or_else(|| samavaya_db::Error::RowNotFound.into())
            })
            .await?;

        let mut model = M::__from_row(&row)?;
        for apply in hydrate {
            apply(&mut model);
        }
        events::created(&model);
        Ok(model)
    }
}

/// Fails if `draft` leaves out a required column.
fn check_required<M: Model>(draft: &Draft<M>) -> Result<()> {
    let missing: Vec<&'static str> = M::__required()
        .iter()
        // A key the database assigns may be left out; a generated one was filled in already.
        .filter(|(_, column)| *column != M::KEY || super::__private::key_required::<M::Key>())
        .filter(|(_, column)| !draft.contains(column))
        .map(|(field, _)| *field)
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(Error::MissingColumns {
            model: M::NAME,
            fields: missing,
        })
    }
}

#[cfg(feature = "factory")]
impl<M: Model> CreateBuilder<M> {
    /// The row this create inserts, for a bulk insert: its parents must be recycled models, and
    /// it may create no related models.
    pub(crate) fn into_row(mut self) -> Result<Draft<M>> {
        if let Some((relation, through)) = self.refused {
            return Err(Error::ReadOnlyRelation { relation, through });
        }
        if !self.after.is_empty() {
            return Err(Error::InvalidQuery(
                "a factory's `insert` can't create related models or run `after_creating`; use `create`",
            ));
        }
        for (_, parent) in std::mem::take(&mut self.parents) {
            match parent.recycled(&self.recycle) {
                Some(assigned) => self.assign(assigned),
                None => {
                    return Err(Error::InvalidQuery(
                        "a factory's `insert` can't create parents; give it them with `recycle`, `for_` or a \
                         foreign key",
                    ));
                }
            }
        }
        let mut draft = self.draft;
        M::__prepare(&mut draft);
        check_required(&draft)?;
        Ok(draft)
    }
}

/// Inserts `rows` in multi-row statements, in one transaction, without hooks or events, and
/// returns how many rows were inserted.
#[cfg(feature = "factory")]
pub(crate) async fn insert_rows<M: Model>(rows: Vec<Draft<M>>) -> Result<u64> {
    // Rows that set the same columns share statements.
    /// Rows that set the same columns: the columns, and each row's values.
    type Group<DB> = (Vec<&'static str>, Vec<Vec<ast::Expr<crate::sql::Value<DB>>>>);
    let mut groups: Vec<Group<M::Db>> = Vec::new();
    for row in rows {
        let (columns, values): (Vec<_>, Vec<_>) = row
            .entries
            .iter()
            .flat_map(|(name, value)| spread::<M>(name, value.expr()))
            .map(|(column, value)| (column, value.0))
            .unzip();
        match groups.iter_mut().find(|(set, _)| *set == columns) {
            Some((_, group)) => group.push(values),
            None => groups.push((columns, vec![values])),
        }
    }
    connection_of::<M>()?
        .transaction(async |_| {
            let mut inserted = 0;
            for (columns, rows) in groups {
                // Within every backend's limit on bound values.
                let per_statement = (30_000 / columns.len().max(1)).max(1);
                let mut rows = rows.into_iter().peekable();
                while rows.peek().is_some() {
                    let batch: Vec<_> = rows
                        .by_ref()
                        .take(if columns.is_empty() { 1 } else { per_statement })
                        .collect();
                    let insert = Insert {
                        table: Table::new(M::TABLE),
                        columns: columns.iter().map(|&column| column.into()).collect(),
                        source: if columns.is_empty() {
                            InsertSource::Defaults
                        } else {
                            InsertSource::Values(batch)
                        },
                        conflict: None,
                        returning: Vec::new(),
                    };
                    inserted += target::<M>()
                        .run(async |conn| {
                            let compiled = compile_for::<M::Db>(conn, &Statement::Insert(insert))?;
                            Ok(M::Db::execute(conn, compiled).await?.rows_affected())
                        })
                        .await?;
                }
            }
            Ok(inserted)
        })
        .await
}

impl<M: Model> Setter<M> for CreateBuilder<M> {
    fn set<T, V>(self, column: Column<M, T>, value: V) -> Self
    where
        T: IntoExpr<M::Db> + Clone + 'static,
        V: FieldValue<T>,
    {
        CreateBuilder::set(self, column, value)
    }

    fn __has(&self, column: &'static str) -> bool {
        self.draft.contains(column)
    }
}

// Nested creates.

/// A relation field `create!` creates related models in. Not public API.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`create!` can't create a related model in this field",
    label = "a struct literal here creates a related model",
    note = "a `belongs_to` or `morph_to` field takes one model, `user: User {{ .. }}`, and a `has_one`, `has_many` or \
            many-to-many field one or a list, `comments: [Comment {{ .. }}, ..]`; to write a struct to a column, wrap it \
            in parentheses: `field: (Value {{ .. }})`"
)]
pub trait Nest<M: Model, V> {
    fn __nest(self, create: &mut CreateBuilder<M>, value: V);
}

impl<M: Model, N: Model + Hooks> Nest<M, CreateBuilder<N>> for Parent<M, N> {
    fn __nest(self, create: &mut CreateBuilder<M>, value: CreateBuilder<N>) {
        create.assign(value.__assign_parent(self.relation()));
    }
}

impl<M: Model, E: Morph, N: MorphOf<E> + Hooks> Nest<M, CreateBuilder<N>> for MorphParent<M, E> {
    fn __nest(self, create: &mut CreateBuilder<M>, value: CreateBuilder<N>) {
        create.assign(value.__assign_morph(self.definition()));
    }
}

/// Panics unless `relation` is a `belongs_to`, before a create of its model runs. A relation
/// method's type doesn't tell a parent from children, so this can't fail to compile.
#[track_caller]
pub(crate) fn check_parent<M: Model, N: Model>(relation: &'static dyn AnyRelation<M, N>) {
    let meta = relation.meta();
    assert!(
        meta.kind == Kind::BelongsTo,
        "`set` creates only the model of a `belongs_to`, and {0} isn't one: use `children({0}, ..)`",
        meta.name
    );
}

/// A create in a `belongs_to` field creates the parent first, in the outer create's transaction.
impl<N: Model + Hooks> NewParent<N> for CreateBuilder<N> {
    #[track_caller]
    fn __assign_parent<M: Model>(self, relation: &'static dyn AnyRelation<M, N>) -> Assigned<M> {
        check_parent(relation);
        let assign = move |created: N| parent(relation, Some(created));
        Assigned::pending(relation.meta().parent_column, Box::new(Nested { create: self, assign }))
    }
}

/// A create in a `morph_to` field creates the parent first, in the outer create's transaction.
impl<E: Morph, N: MorphOf<E> + Hooks> NewMorphParent<E> for CreateBuilder<N> {
    fn __assign_morph<M: Model>(self, definition: &'static MorphDef<M, E>) -> Assigned<M> {
        let assign = move |created: N| definition.assignment(Some(created.__into_morph()));
        Assigned::pending(definition.type_column, Box::new(Nested { create: self, assign }))
    }
}

/// A parent created with the model that refers to it, by a struct literal in a `create!`
/// relation field or a create given as the field's value.
struct Nested<N: Model, F> {
    create: CreateBuilder<N>,
    assign: F,
}

impl<M: Model, N: Model + Hooks, F: FnOnce(N) -> Assigned<M> + 'static> PendingParent<M> for Nested<N, F> {
    fn recycled(&self, _: &Recycle) -> Option<Assigned<M>> {
        None
    }

    fn create(self: Box<Self>, recycle: Recycle) -> Boxed<'static, Result<Assigned<M>>> {
        Box::pin(async move {
            let created = self.create.recycling(&recycle).await?;
            Ok((self.assign)(created))
        })
    }
}

/// A `has_one`, `has_many`, morph or many-to-many relation field, in `create!`. Not public API.
#[doc(hidden)]
pub struct Children<M: Model, Q: ChildQuery> {
    method: fn(&M) -> Q,
    relation: fn() -> &'static dyn AnyRelation<M, Q::Related>,
}

impl<M: Model, Q: ChildQuery> Children<M, Q> {
    pub const fn new(method: fn(&M) -> Q, relation: fn() -> &'static dyn AnyRelation<M, Q::Related>) -> Self {
        Self { method, relation }
    }
}

impl<M: Model, Q: ChildQuery> Clone for Children<M, Q> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<M: Model, Q: ChildQuery> Copy for Children<M, Q> {}

/// What a child relation's method returns: a relation query, or a many-to-many relation. Not
/// public API.
#[doc(hidden)]
pub trait ChildQuery: 'static {
    type Related: Model + Hooks;

    /// Whether the relation reads join rows, so the models created are read back with theirs.
    const JOINED: bool;

    fn __create_many(&self, creates: Vec<CreateBuilder<Self::Related>>) -> CreateMany<Self::Related>;
}

impl<N: Model + Hooks> ChildQuery for Builder<N, N::Db> {
    type Related = N;
    const JOINED: bool = false;

    fn __create_many(&self, creates: Vec<CreateBuilder<N>>) -> CreateMany<N> {
        self.create_many(creates)
    }
}

impl<P: Model, N: Model + Hooks, J: 'static> ChildQuery for ManyToMany<P, N, J> {
    type Related = N;
    const JOINED: bool = true;

    fn __create_many(&self, creates: Vec<CreateBuilder<N>>) -> CreateMany<N> {
        self.create_many(creates)
    }
}

/// The creates of a child relation: one, an array or a `Vec`. Not public API.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a create of a `{N}`, or a list of them",
    label = "expected a create, such as `create!({N} {{ .. }})`, or an array or `Vec` of creates"
)]
pub trait IntoCreates<N: Model> {
    fn __creates(self) -> Vec<CreateBuilder<N>>;
}

impl<N: Model> IntoCreates<N> for CreateBuilder<N> {
    fn __creates(self) -> Vec<CreateBuilder<N>> {
        vec![self]
    }
}

impl<N: Model, const K: usize> IntoCreates<N> for [CreateBuilder<N>; K] {
    fn __creates(self) -> Vec<CreateBuilder<N>> {
        self.into()
    }
}

impl<N: Model> IntoCreates<N> for Vec<CreateBuilder<N>> {
    fn __creates(self) -> Vec<CreateBuilder<N>> {
        self
    }
}

impl<M: Model, Q: ChildQuery, V: IntoCreates<Q::Related>> Nest<M, V> for Children<M, Q> {
    fn __nest(self, create: &mut CreateBuilder<M>, value: V) {
        create.assign(self.__assign(value));
    }
}

/// A child relation field given creates made elsewhere: one, an array or a `Vec`.
impl<M: Model, Q: ChildQuery, V: IntoCreates<Q::Related>> Field<M, V> for Children<M, Q> {
    fn __assign(self, value: V) -> Assigned<M> {
        Assigned::children(create_children(self.method, (self.relation)(), value.__creates()))
    }
}

/// Creates `creates` through `relation`, whose method is `method`, once the model is inserted, and
/// adds them to its relation field.
fn create_children<M: Model, Q: ChildQuery>(
    method: impl Fn(&M) -> Q + 'static,
    relation: &'static dyn AnyRelation<M, Q::Related>,
    creates: Vec<CreateBuilder<Q::Related>>,
) -> After<M> {
    Box::new(move |mut model: M, recycle: Recycle| {
        Box::pin(async move {
            let meta = relation.meta();
            if meta.kind == Kind::HasOne {
                // A loaded relation may hold no model, from an empty list before.
                let slot = meta.slot(&mut model);
                let earlier = slot.take();
                let count = earlier.as_ref().map_or(0, Vec::len);
                if let Some(earlier) = earlier {
                    slot.store(meta.name, earlier);
                }
                if count + creates.len() > 1 {
                    return Err(Error::InvalidQuery(
                        "a create makes at most one model through a `has_one`",
                    ));
                }
            }
            let creates = creates.into_iter().map(|create| create.recycling(&recycle)).collect();
            let created = method(&model).__create_many(creates).await?;
            if Q::JOINED {
                // Read back with their join rows.
                relation
                    .load(std::slice::from_mut(&mut model), &super::query::<Q::Related>(), false)
                    .await?;
            } else {
                store_children(relation, &mut model, created);
            }
            Ok(model)
        })
    })
}

/// Adds `created`, children of `model` through `relation`, to its relation field, each holding
/// `model` in its own field, without `model`'s children.
pub(crate) fn store_children<M: Model, N: Model>(
    relation: &'static dyn AnyRelation<M, N>,
    model: &mut M,
    mut created: Vec<N>,
) {
    let meta = relation.meta();
    let link = Link {
        foreign_key: meta.related_column,
        owner_key: meta.parent_column,
        morph_type: meta.morph.as_ref().map(|morph| morph.column),
    };
    // Children the same create made before.
    let mut children = meta.slot(model).take().unwrap_or_default();
    for child in &mut created {
        child.__set_parent(&link, &*model);
    }
    children.extend(created.into_iter().map(Related::new));
    meta.slot(model).store(meta.name, children);
}

/// How a child created through a parent's one-or-many relation points back at the parent: its
/// foreign key, the parent's column it holds, and for a polymorphic relation, its type column.
/// Not public API.
#[doc(hidden)]
pub struct Link {
    foreign_key: &'static str,
    owner_key: &'static str,
    morph_type: Option<&'static str>,
}

/// Fills `child`'s `belongs_to` field with `parent` if `relation` is the one `link` points back
/// along. Not public API.
#[doc(hidden)]
pub fn set_parent<P: Model, N: Model>(
    relation: &'static dyn AnyRelation<P, N>,
    child: &mut P,
    link: &Link,
    parent: &dyn Any,
) {
    let meta = relation.meta();
    let matches = meta.kind == Kind::BelongsTo
        && meta.filter.is_none()
        && link.morph_type.is_none()
        && meta.parent_column == link.foreign_key
        && meta.related_column == link.owner_key;
    if let Some(parent) = parent.downcast_ref::<N>().filter(|_| matches) {
        meta.slot(child).store(meta.name, vec![Related::new(parent.clone())]);
    }
}

/// Fills `child`'s `MorphTo` field with `parent` if `definition` is the one `link` points back
/// along. Not public API.
#[doc(hidden)]
pub fn set_morph_parent<P: Model, E: Morph>(
    definition: &'static MorphDef<P, E>,
    child: &mut P,
    link: &Link,
    parent: &dyn Any,
) {
    if link.morph_type != Some(definition.type_column) || link.foreign_key != definition.id_column {
        return;
    }
    struct Find<'a, E> {
        parent: &'a dyn Any,
        found: Option<E>,
    }
    impl<E: Morph> MorphVisitor<E> for Find<'_, E> {
        fn visit<T: MorphOf<E>>(&mut self) {
            if let Some(model) = self.parent.downcast_ref::<T>() {
                self.found = Some(model.clone().__into_morph());
            }
        }
    }
    let mut find = Find { parent, found: None };
    E::__each(&mut find);
    if let Some(parent) = find.found {
        (definition.slot)(child).store(definition.name, Some(parent));
    }
}

/// A model `create!` creates in a relation field. Not public API.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a model, so `create!` can't create it in a relation field",
    label = "a struct literal here creates a related model",
    note = "to write a struct to a column, wrap it in parentheses: `field: ({Self} {{ .. }})`"
)]
pub trait NestedModel: Model + Hooks {}

impl<M: Model + Hooks> NestedModel for M {}

/// The create of a model in a relation field. Not public API.
#[doc(hidden)]
pub fn nested<N: NestedModel>() -> CreateBuilder<N> {
    CreateBuilder::new()
}

/// What `create!` creates through: a relation query (`post.comments()`), whose create sets the
/// foreign key, or a many-to-many relation (`post.tags()`), whose create also links the model.
/// Not public API.
#[doc(hidden)]
pub trait IntoCreate {
    type Model: Model;

    fn into_create(self) -> CreateBuilder<Self::Model>;
}

impl<M: Model> IntoCreate for CreateBuilder<M> {
    type Model = M;

    fn into_create(self) -> CreateBuilder<M> {
        self
    }
}

impl<N: Model> IntoCreate for Builder<N, N::Db> {
    type Model = N;

    fn into_create(self) -> CreateBuilder<N> {
        self.create()
    }
}

impl<P: Model, N: Model, J> IntoCreate for super::ManyToMany<P, N, J> {
    type Model = N;

    fn into_create(self) -> CreateBuilder<N> {
        self.create()
    }
}

impl<M: Model> Builder<M, M::Db> {
    /// Starts an insert with the columns this relation query implies: the parent's key, and the
    /// columns its filter compares with a value. `create!(post.comments() { .. })` is shorter.
    ///
    /// A through relation's query can't create: awaiting the create fails with
    /// [`Error::ReadOnlyRelation`] before inserting.
    pub fn create(&self) -> CreateBuilder<M> {
        self.through(CreateBuilder::new())
    }

    /// Creates each of `creates` through this query, as [`create`](Self::create) does, in one
    /// transaction; the columns the query implies replace those a create sets.
    /// `create!([post.comments() { .. }, ..])` is shorter.
    pub fn create_many(&self, creates: impl IntoIterator<Item = CreateBuilder<M>>) -> CreateMany<M> {
        CreateMany::new(creates.into_iter().map(|create| self.through(create)))
    }

    /// `create` with the columns this query implies.
    fn through(&self, mut create: CreateBuilder<M>) -> CreateBuilder<M> {
        for (column, value) in &self.defaults {
            create.parents.retain(|(pending, _)| pending != column);
            create.draft.insert(column, Box::new(Expr(value.clone())));
        }
        create.refused = create.refused.or(self.read_only);
        create
    }
}

/// Several creates of a model, from `create!([..])` or a relation's `create_many`, which run in
/// one transaction (a savepoint, inside another) and return the models in order. An error rolls
/// back every one.
///
/// ```rust,ignore
/// let posts = create!([
///     user.posts() { title: "One" },
///     user.posts() { title: "Two" },
/// ])
/// .await?;
/// ```
#[must_use = "a create does nothing until awaited"]
pub struct CreateMany<M: Model> {
    creates: Vec<CreateBuilder<M>>,
    quiet: bool,
}

impl<M: Model> CreateMany<M> {
    /// The creates of `creates`.
    pub fn new(creates: impl IntoIterator<Item = CreateBuilder<M>>) -> Self {
        Self {
            creates: creates.into_iter().collect(),
            quiet: false,
        }
    }

    /// Reports no `Created` events, as [`CreateBuilder::quietly`] does.
    pub fn quietly(mut self) -> Self {
        self.quiet = true;
        self
    }

    async fn run(self) -> Result<Vec<M>>
    where
        M: Hooks,
    {
        let Self { creates, quiet } = self;
        if creates.is_empty() {
            return Ok(Vec::new());
        }
        let connection = connection_of::<M>()?;
        let created = connection.transaction(async |_| {
            let mut created = Vec::with_capacity(creates.len());
            // Each create is boxed, as when awaited alone, to keep this future small.
            for create in creates {
                created.push(create.await?);
            }
            Ok(created)
        });
        if quiet {
            events::without_events(created).await
        } else {
            created.await
        }
    }
}

impl<M: Model + Hooks> IntoFuture for CreateMany<M> {
    type Output = Result<Vec<M>>;
    type IntoFuture = Pin<Box<dyn Future<Output = Result<Vec<M>>>>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.run())
    }
}

impl<M: Model> fmt::Debug for CreateMany<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateMany")
            .field("creates", &self.creates)
            .field("quiet", &self.quiet)
            .finish()
    }
}

impl<M: Model + Hooks> IntoFuture for CreateBuilder<M> {
    type Output = Result<M>;
    type IntoFuture = Pin<Box<dyn Future<Output = Result<M>>>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.run())
    }
}

impl<M: Model> fmt::Debug for CreateBuilder<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateBuilder")
            .field("draft", &self.draft)
            .field("quiet", &self.quiet)
            .field("relations", &self.hydrate.len())
            .finish()
    }
}

// Updating a model.

/// A column changed in SQL (`col = col + amount`), and the same change for the model.
type Increment<M> = (
    &'static str,
    Arithmetic,
    Expr<<M as Model>::Db>,
    Box<dyn FnOnce(&mut M)>,
);

/// An update of one model, from [`update!`](super::update) or `model.update()`. Await it to
/// write the columns that changed; the model then holds the new values.
#[must_use = "an update does nothing until awaited"]
pub struct UpdateBuilder<'a, M: Model> {
    model: &'a mut M,
    sets: Vec<Entry<M>>,
    increments: Vec<Increment<M>>,
    /// Relations assigned: each sets a foreign key and the loaded relation.
    assigns: Vec<Apply<M>>,
    quiet: bool,
}

impl<M: Model> fmt::Debug for UpdateBuilder<'_, M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpdateBuilder")
            .field("model", &self.model)
            .field("sets", &self.sets.len())
            .field("increments", &self.increments.len())
            .field("relations", &self.assigns.len())
            .field("quiet", &self.quiet)
            .finish()
    }
}

impl<'a, M: Model> UpdateBuilder<'a, M> {
    #[doc(hidden)]
    pub fn new(model: &'a mut M) -> Self {
        Self {
            model,
            sets: Vec::new(),
            increments: Vec::new(),
            assigns: Vec::new(),
            quiet: false,
        }
    }

    /// Sets `field` to `value`: a column, or a `belongs_to` relation (`Post::user`, `&user`),
    /// which sets its foreign key and loads it. The model must exist: a create or a
    /// factory of one works only in a create.
    #[track_caller]
    pub fn set<F: UpdateField<M, V>, V>(mut self, field: F, value: V) -> Self {
        let assigned = field.__assign(value);
        debug_assert!(
            assigned.pending.is_none() && assigned.children.is_none(),
            "an `UpdateField` creates no related models"
        );
        match (assigned.apply, assigned.value) {
            (Some(apply), _) => self.assigns.push(apply),
            (None, Some(value)) => {
                // A later value replaces an earlier one, and what was added.
                self.sets.retain(|(name, _)| *name != assigned.column);
                self.increments.retain(|(name, ..)| *name != assigned.column);
                self.sets.push((assigned.column, value));
            }
            (None, None) => {}
        }
        self
    }

    /// Adds `amount` to `column` atomically (`col = col + amount`), then to the model. It
    /// replaces a value set for `column` before; several increments add up.
    pub fn increment<T>(mut self, column: Column<M, T>, amount: T) -> Self
    where
        T: Add<Output = T> + IntoExpr<M::Db> + Clone + 'static,
    {
        let name = column.name();
        let expr = amount.clone().into_expr();
        self.sets.retain(|(set, _)| *set != name);
        self.increments.push((
            name,
            Arithmetic::Add,
            expr,
            Box::new(move |model: &mut M| {
                if let Some(field) = model.__field_mut(name).and_then(|f| f.downcast_mut::<T>()) {
                    *field = field.clone() + amount;
                }
            }),
        ));
        self
    }

    /// Subtracts `amount` from `column` atomically (`col = col - amount`), then from the model. It
    /// replaces a value set for `column` before; several decrements add up.
    pub fn decrement<T>(mut self, column: Column<M, T>, amount: T) -> Self
    where
        T: Sub<Output = T> + IntoExpr<M::Db> + Clone + 'static,
    {
        let name = column.name();
        let expr = amount.clone().into_expr();
        self.sets.retain(|(set, _)| *set != name);
        self.increments.push((
            name,
            Arithmetic::Subtract,
            expr,
            Box::new(move |model: &mut M| {
                if let Some(field) = model.__field_mut(name).and_then(|f| f.downcast_mut::<T>()) {
                    *field = field.clone() - amount;
                }
            }),
        ));
        self
    }

    /// Sets the columns of a fill struct.
    pub fn fill(self, input: impl Fill<M>) -> Self {
        input.fill(self)
    }

    /// Reports no `Updated` event, nor events of writes its hooks make, as
    /// [`without_events`](crate::model::without_events) does.
    pub fn quietly(mut self) -> Self {
        self.quiet = true;
        self
    }

    #[doc(hidden)]
    pub fn __set<F: UpdateField<M, V>, V>(self, field: impl FnOnce(&M::Columns) -> F, value: V) -> Self {
        self.set(field(M::__columns()), value)
    }

    #[doc(hidden)]
    pub fn __increment<T>(self, column: impl FnOnce(&M::Columns) -> Column<M, T>, amount: T) -> Self
    where
        T: Add<Output = T> + IntoExpr<M::Db> + Clone + 'static,
    {
        self.increment(column(M::__columns()), amount)
    }

    #[doc(hidden)]
    pub fn __decrement<T>(self, column: impl FnOnce(&M::Columns) -> Column<M, T>, amount: T) -> Self
    where
        T: Sub<Output = T> + IntoExpr<M::Db> + Clone + 'static,
    {
        self.decrement(column(M::__columns()), amount)
    }

    /// Writes the changes.
    pub(crate) async fn run(self) -> Result<()>
    where
        M: Hooks,
    {
        if self.quiet {
            events::without_events(self.write()).await
        } else {
            self.write().await
        }
    }

    async fn write(self) -> Result<()>
    where
        M: Hooks,
    {
        let Self {
            model,
            sets,
            increments,
            assigns,
            quiet: _,
        } = self;
        let before = model.clone();

        for (name, value) in &sets {
            if let Some(field) = model.__field_mut(name) {
                value.assign_to(field);
            }
        }
        for assign in assigns {
            assign(model);
        }
        if model.__changed(&before).is_empty() && increments.is_empty() {
            return Ok(());
        }
        if !sets.iter().any(|(name, _)| *name == "updated_at") {
            model.__touch();
        }

        let mut columns = model.__changed(&before);
        for (name, ..) in &increments {
            if !columns.contains(name) {
                columns.push(name);
            }
        }
        let changes = Changes {
            before: before.clone(),
            after: model.clone(),
            columns,
        };

        if let Err(error) = model.updating(&changes).await {
            *model = before;
            return Err(error);
        }

        let mut set: Vec<Assignment<_>> = model
            .__changed(&before)
            .into_iter()
            .filter_map(|column| {
                Some(Assignment {
                    column: column.into(),
                    path: Vec::new(),
                    value: model.__expr(column)?.0,
                })
            })
            .collect();
        let mut apply = Vec::new();
        for (name, op, amount, in_memory) in increments {
            // Each column is assigned once, so an increment builds on what the column is set to.
            let column = ast::Expr::Column(ast::ColumnRef::new(None, name));
            match set.iter_mut().find(|assignment| assignment.column == name) {
                Some(assignment) => {
                    let value = std::mem::replace(&mut assignment.value, column);
                    assignment.value = ast::Expr::Arithmetic(Box::new(value), op, Box::new(amount.0));
                }
                None => set.push(Assignment {
                    column: name.into(),
                    path: Vec::new(),
                    value: ast::Expr::Arithmetic(Box::new(column), op, Box::new(amount.0)),
                }),
            }
            apply.push(in_memory);
        }

        let statement = Statement::Update(Update {
            table: Table::new(M::TABLE),
            index_hints: Vec::new(),
            set,
            filter: vec![key_of(&before).0],
            returning: Vec::new(),
        });
        if let Err(error) = execute(&target::<M>(), &statement).await {
            *model = before;
            return Err(error);
        }

        for in_memory in apply {
            in_memory(model);
        }
        events::updated(model, before, changes.columns);
        Ok(())
    }
}

impl<M: Model> Setter<M> for UpdateBuilder<'_, M> {
    fn set<T, V>(self, column: Column<M, T>, value: V) -> Self
    where
        T: IntoExpr<M::Db> + Clone + 'static,
        V: FieldValue<T>,
    {
        UpdateBuilder::set(self, column, value)
    }

    fn __has(&self, column: &'static str) -> bool {
        self.sets.iter().any(|(name, _)| *name == column)
    }
}

impl<'a, M: Model + Hooks> IntoFuture for UpdateBuilder<'a, M> {
    type Output = Result<()>;
    type IntoFuture = Pin<Box<dyn Future<Output = Result<()>> + 'a>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.run())
    }
}

// Updating a query's rows.

/// An update of every row a model query matches, from [`update!`](super::update) on a query or
/// [`Builder::set`]. One statement, without hooks or events; it sets `updated_at` unless given.
/// Await it for the number of rows updated. If it sets no column, no query runs and it is 0.
#[must_use = "an update does nothing until awaited"]
pub struct Updater<M: Model> {
    query: Builder<M, M::Db>,
    values: Values<M::Db>,
    /// The columns whose values are increments, which later increments add to.
    incremented: Vec<&'static str>,
}

impl<M: Model> fmt::Debug for Updater<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Updater")
            .field("query", &self.query)
            .field("values", &self.values)
            .finish()
    }
}

impl<M: Model> Updater<M> {
    /// Sets `column` to `value`: a value of the column's type, or another column.
    pub fn set<T>(mut self, column: Column<M, T>, value: impl Operand<T, M::Db>) -> Self {
        for (column, value) in spread::<M>(column.name(), value.into_operand()) {
            self.incremented.retain(|incremented| *incremented != column);
            self.values = self.values.set(column, value);
        }
        self
    }

    /// Adds `amount` to `column` in each row. It replaces a value set for `column` before;
    /// several increments add up.
    pub fn increment<T>(self, column: Column<M, T>, amount: impl Operand<T, M::Db>) -> Self {
        self.add(column, Arithmetic::Add, amount.into_operand())
    }

    /// Subtracts `amount` from `column` in each row. It replaces a value set for `column` before;
    /// several decrements add up.
    pub fn decrement<T>(self, column: Column<M, T>, amount: impl Operand<T, M::Db>) -> Self {
        self.add(column, Arithmetic::Subtract, amount.into_operand())
    }

    fn add<T>(mut self, column: Column<M, T>, op: Arithmetic, amount: Expr<M::Db>) -> Self {
        let name = column.name();
        let entries = &mut self.values.entries;
        let earlier = match self.incremented.contains(&name) {
            true => entries.iter().position(|(set, _, _)| *set == name),
            false => None,
        };
        let value = match earlier {
            Some(index) => entries.remove(index).2,
            None => column.expr::<M::Db>().0,
        };
        let value = Expr(ast::Expr::Arithmetic(Box::new(value), op, Box::new(amount.0)));
        self.values = self.values.set(name, value);
        if earlier.is_none() {
            self.incremented.push(name);
        }
        self
    }

    /// Sets the columns of a fill struct.
    pub fn fill(self, input: impl Fill<M>) -> Self {
        input.fill(self)
    }

    #[doc(hidden)]
    pub fn __set<T>(self, column: impl FnOnce(&M::Columns) -> Column<M, T>, value: impl Operand<T, M::Db>) -> Self {
        self.set(column(M::__columns()), value)
    }

    #[doc(hidden)]
    pub fn __increment<T>(
        self,
        column: impl FnOnce(&M::Columns) -> Column<M, T>,
        amount: impl Operand<T, M::Db>,
    ) -> Self {
        self.increment(column(M::__columns()), amount)
    }

    #[doc(hidden)]
    pub fn __decrement<T>(
        self,
        column: impl FnOnce(&M::Columns) -> Column<M, T>,
        amount: impl Operand<T, M::Db>,
    ) -> Self {
        self.decrement(column(M::__columns()), amount)
    }

    async fn run(self) -> Result<u64> {
        let Self {
            query,
            mut values,
            incremented: _,
        } = self;
        // As for a model: an edit that sets nothing, such as a fill that left every field out,
        // doesn't touch the rows.
        if values.is_empty() {
            return Ok(0);
        }
        if let Some((column, now)) = M::__touch_value()
            && !values.columns().any(|c| c == column)
        {
            values = values.set(column, now);
        }
        query.update(values).await
    }
}

impl<M: Model> Setter<M> for Updater<M> {
    fn set<T, V>(self, column: Column<M, T>, value: V) -> Self
    where
        T: IntoExpr<M::Db> + Clone + 'static,
        V: FieldValue<T>,
    {
        Updater::set(self, column, value.into_field())
    }

    fn __has(&self, column: &'static str) -> bool {
        let columns = M::__embedded(column).unwrap_or(std::slice::from_ref(&column));
        self.values.columns().any(|name| columns.contains(&name))
    }
}

impl<M: Model> IntoFuture for Updater<M> {
    type Output = Result<u64>;
    type IntoFuture = Pin<Box<dyn Future<Output = Result<u64>>>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.run())
    }
}

impl<M: Model> Builder<M, M::Db> {
    /// Starts an update of every matching row: `Post::query().filter(..).set(Post::views, 0)`.
    /// One statement, without hooks or events; it sets `updated_at` unless given.
    pub fn set<T>(self, column: Column<M, T>, value: impl Operand<T, M::Db>) -> Updater<M> {
        self.updater().set(column, value)
    }

    fn updater(self) -> Updater<M> {
        Updater {
            query: self,
            values: Values::new(),
            incremented: Vec::new(),
        }
    }
}

/// What [`update!`](super::update) updates: a model (`&mut post`) or a model query. Not public
/// API.
#[doc(hidden)]
pub trait Updatable {
    type Updater;

    fn updater(self) -> Self::Updater;
}

impl<'a, M: Model> Updatable for &'a mut M {
    type Updater = UpdateBuilder<'a, M>;

    fn updater(self) -> UpdateBuilder<'a, M> {
        UpdateBuilder::new(self)
    }
}

impl<M: Model> Updatable for &mut Builder<M, M::Db> {
    type Updater = Updater<M>;

    fn updater(self) -> Updater<M> {
        self.clone().updater()
    }
}
