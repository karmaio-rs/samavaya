//! Creating and updating models.

use std::any::Any;
use std::fmt;
use std::future::{Future, IntoFuture};
use std::ops::{Add, Sub};
use std::pin::Pin;

use samavaya_db::query_result::QueryResult;

use super::{Hooks, Model, events, key_of, query, target};
use crate::backend::Dialect;
use crate::backend::sealed::Sealed;
use crate::db::{Builder, Column, Values};
use crate::error::{Error, Result};
use crate::query::{Expr, IntoExpr, Operand, compile_for, execute};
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
    before: M,
    after: M,
    columns: Vec<&'static str>,
}

impl<M: Model> Changes<M> {
    /// Whether `column` changed.
    pub fn has<T>(&self, column: Column<M, T>) -> bool {
        self.columns.contains(&column.name())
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

/// Something columns can be set on: a create, a model update, or a query update. Fill structs
/// write through it.
pub trait Setter<M: Model>: Sized {
    /// Sets `column` to `value`.
    fn set<T, V>(self, column: Column<M, T>, value: V) -> Self
    where
        T: IntoExpr<M::Db> + Clone + 'static,
        V: FieldValue<T>;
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
/// Each field writes the model's field of the same name, or the one `#[samavaya(rename = "..")]`
/// names; `#[samavaya(skip)]` fields write nothing. A reference fills by cloning.
pub trait Fill<M: Model> {
    /// Sets the struct's columns on `setter`.
    fn fill<S: Setter<M>>(self, setter: S) -> S;
}

// Creating.

/// An insert of one model, from [`create!`](super::create) or `Model::create()`. Await it for
/// the model as stored.
#[must_use = "a create does nothing until awaited"]
pub struct CreateBuilder<M: Model> {
    draft: Draft<M>,
    quiet: bool,
}

impl<M: Model> CreateBuilder<M> {
    #[doc(hidden)]
    pub fn new() -> Self {
        Self {
            draft: Draft::new(),
            quiet: false,
        }
    }

    /// Sets `column` to `value`.
    pub fn set<T, V>(mut self, column: Column<M, T>, value: V) -> Self
    where
        T: IntoExpr<M::Db> + Clone + 'static,
        V: FieldValue<T>,
    {
        self.draft.set(column, value);
        self
    }

    /// Sets the columns of a fill struct.
    pub fn fill(self, input: impl Fill<M>) -> Self {
        input.fill(self)
    }

    /// Reports no `Created` event.
    pub fn quietly(mut self) -> Self {
        self.quiet = true;
        self
    }

    /// The same values as an update of `model`.
    pub(crate) fn into_update(self, model: &mut M) -> UpdateBuilder<'_, M> {
        UpdateBuilder {
            model,
            sets: self.draft.entries,
            increments: Vec::new(),
            quiet: self.quiet,
        }
    }

    /// Inserts the model and returns it as stored.
    pub(crate) async fn run(self) -> Result<M>
    where
        M: Hooks,
    {
        let Self { mut draft, quiet } = self;
        M::__prepare(&mut draft);
        M::creating(&mut draft).await?;

        let missing: Vec<&'static str> = M::__required()
            .iter()
            .filter(|(_, column)| !draft.contains(column))
            .map(|(field, _)| *field)
            .collect();
        if !missing.is_empty() {
            return Err(Error::MissingColumns {
                model: M::NAME,
                fields: missing,
            });
        }

        let key = draft
            .entries
            .iter()
            .find(|(name, _)| *name == M::KEY)
            .map(|(_, value)| value.expr());
        let mut insert = Insert {
            table: Table::new(M::TABLE),
            columns: draft.entries.iter().map(|(name, _)| (*name).into()).collect(),
            source: if draft.entries.is_empty() {
                InsertSource::Defaults
            } else {
                InsertSource::Values(vec![draft.entries.iter().map(|(_, value)| value.expr().0).collect()])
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
                    let (sql, arguments) = compile_for::<M::Db>(conn, &Statement::Insert(insert))?;
                    return M::Db::fetch_optional(conn, sql, arguments)
                        .await?
                        .ok_or_else(|| samavaya_db::Error::RowNotFound.into());
                }

                // MySQL has no `RETURNING`: read the row back by its key.
                let (sql, arguments) = compile_for::<M::Db>(conn, &Statement::Insert(insert))?;
                let result = M::Db::execute(conn, sql, arguments).await?;
                let key = match key {
                    Some(key) => key,
                    None => {
                        let id = result
                            .last_insert_id()
                            .ok_or(Error::InvalidQuery("the insert generated no key"))?;
                        Expr(ast::Expr::Value(M::Db::int(id)))
                    }
                };
                let select = query::<M>().filter(Column::<M, M::Key>::new(M::TABLE, M::KEY).expr().eq(key));
                let (sql, arguments) =
                    compile_for::<M::Db>(conn, &Statement::Query(ast::Query::Select(Box::new(select.select))))?;
                M::Db::fetch_optional(conn, sql, arguments)
                    .await?
                    .ok_or_else(|| samavaya_db::Error::RowNotFound.into())
            })
            .await?;

        let model = M::__from_row(&row)?;
        if !quiet {
            events::created(model.clone());
        }
        Ok(model)
    }
}

impl<M: Model> Setter<M> for CreateBuilder<M> {
    fn set<T, V>(self, column: Column<M, T>, value: V) -> Self
    where
        T: IntoExpr<M::Db> + Clone + 'static,
        V: FieldValue<T>,
    {
        CreateBuilder::set(self, column, value)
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
    quiet: bool,
}

impl<'a, M: Model> UpdateBuilder<'a, M> {
    #[doc(hidden)]
    pub fn new(model: &'a mut M) -> Self {
        Self {
            model,
            sets: Vec::new(),
            increments: Vec::new(),
            quiet: false,
        }
    }

    /// Sets `column` to `value`.
    pub fn set<T, V>(mut self, column: Column<M, T>, value: V) -> Self
    where
        T: IntoExpr<M::Db> + Clone + 'static,
        V: FieldValue<T>,
    {
        let value: T = value.into_field();
        self.sets.retain(|(name, _)| *name != column.name());
        self.sets.push((column.name(), Box::new(value)));
        self
    }

    /// Adds `amount` to `column` atomically (`col = col + amount`), then to the model.
    pub fn increment<T>(mut self, column: Column<M, T>, amount: T) -> Self
    where
        T: Add<Output = T> + IntoExpr<M::Db> + Clone + 'static,
    {
        let name = column.name();
        let expr = amount.clone().into_expr();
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

    /// Subtracts `amount` from `column` atomically (`col = col - amount`), then from the model.
    pub fn decrement<T>(mut self, column: Column<M, T>, amount: T) -> Self
    where
        T: Sub<Output = T> + IntoExpr<M::Db> + Clone + 'static,
    {
        let name = column.name();
        let expr = amount.clone().into_expr();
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

    /// Reports no `Updated` event.
    pub fn quietly(mut self) -> Self {
        self.quiet = true;
        self
    }

    #[doc(hidden)]
    pub fn __set<T, V>(self, column: impl FnOnce(&M::Columns) -> Column<M, T>, value: V) -> Self
    where
        T: IntoExpr<M::Db> + Clone + 'static,
        V: FieldValue<T>,
    {
        self.set(column(M::__columns()), value)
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
        let Self {
            model,
            sets,
            increments,
            quiet,
        } = self;
        let before = model.clone();

        for (name, value) in &sets {
            if let Some(field) = model.__field_mut(name) {
                value.assign_to(field);
            }
        }
        if model.__changed(&before).is_empty() && increments.is_empty() {
            return Ok(());
        }
        if !sets.iter().any(|(name, _)| *name == "updated_at") {
            model.__touch();
        }

        let increment_columns = increments.iter().map(|(name, _, _, _)| *name);
        let mut columns = model.__changed(&before);
        columns.extend(
            increment_columns
                .clone()
                .filter(|c| !columns.contains(c))
                .collect::<Vec<_>>(),
        );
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
            set.push(Assignment {
                column: name.into(),
                path: Vec::new(),
                value: ast::Expr::Arithmetic(
                    Box::new(ast::Expr::Column(ast::ColumnRef::new(None, name))),
                    op,
                    Box::new(amount.0),
                ),
            });
            apply.push(in_memory);
        }

        let statement = Statement::Update(Update {
            table: Table::new(M::TABLE),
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
        if !quiet {
            let columns = changes.columns;
            events::updated(
                model.clone(),
                Changes {
                    before,
                    after: model.clone(),
                    columns,
                },
            );
        }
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
/// Await it for the number of rows updated.
#[must_use = "an update does nothing until awaited"]
pub struct Updater<M: Model> {
    query: Builder<M, M::Db>,
    values: Values<M::Db>,
}

impl<M: Model> Updater<M> {
    /// Sets `column` to `value`: a value of the column's type, or another column.
    pub fn set<T>(mut self, column: Column<M, T>, value: impl Operand<T, M::Db>) -> Self {
        self.values = self.values.set(column.name(), value.into_operand());
        self
    }

    /// Adds `amount` to `column` in each row.
    pub fn increment<T>(mut self, column: Column<M, T>, amount: impl Operand<T, M::Db>) -> Self {
        self.values = self
            .values
            .set(column.name(), column.expr::<M::Db>() + amount.into_operand());
        self
    }

    /// Subtracts `amount` from `column` in each row.
    pub fn decrement<T>(mut self, column: Column<M, T>, amount: impl Operand<T, M::Db>) -> Self {
        self.values = self
            .values
            .set(column.name(), column.expr::<M::Db>() - amount.into_operand());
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
        let Self { query, mut values } = self;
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
