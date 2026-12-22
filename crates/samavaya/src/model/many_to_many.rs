//! Many-to-many relations: their queries, and writes to their join tables.

use std::collections::HashSet;
use std::fmt;
use std::marker::PhantomData;

use samavaya_db::{Decode, Type};

use samavaya_db::any::Any;

use super::relation::{AnyRelation, Joined, MorphCondition, RelationQuery, Stamps};
use super::write::{CreateBuilder, CreateMany, FieldValue};
use super::{Model, connection_of, models, target};
use crate::backend::Backend;
use crate::backend::sealed::Sealed;
use crate::db::{Builder, Column, Table as TableRow, Values};
use crate::error::{Error, Result};
use crate::model::relation::keys_in;
use crate::query::{IntoExpr, JoinWrite, Operand, execute};
use crate::sql::Value;
use crate::sql::ast::{self, Assignment, Compare, Insert, InsertSource, Name, Statement, Table, Update};

/// What a `belongs_to_many` relation method returns, `post.tags()`: the query of the related
/// models, and writes to the join table.
///
/// ```rust,ignore
/// post.tags().attach([&rust, &release]).await?;
/// post.tags().attach((&rust, db::values! { pinned: true })).await?;
/// let changes = post.tags().sync(&input.tag_ids).await?;
/// let tags = post.tags().query().order_by(Tag::name).get().await?;
/// ```
///
/// Writes run on the related model's connection. A filtered relation's writes affect only the
/// join rows its filter matches, and attaching sets the join-table columns its filter compares
/// with a value.
pub struct ManyToMany<P: Model, N: Model, J = ()> {
    relation: &'static dyn AnyRelation<P, N>,
    parent: Option<ast::Expr<Value<N::Db>>>,
    query: Builder<N, N::Db>,
    marker: PhantomData<fn() -> J>,
}

impl<P: Model, N: Model, J> RelationQuery for ManyToMany<P, N, J> {
    type Related = N;

    #[inline]
    fn into_query(self) -> Builder<N, N::Db> {
        self.query
    }
}

/// What [`sync`](ManyToMany::sync) and [`toggle`](ManyToMany::toggle) changed: the keys
/// attached, detached, and whose join rows were updated.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SyncChanges<K> {
    /// The keys given a new join row.
    pub attached: Vec<K>,
    /// The keys whose join rows were deleted.
    pub detached: Vec<K>,
    /// The keys whose join rows were updated.
    pub updated: Vec<K>,
}

impl<K> Default for SyncChanges<K> {
    fn default() -> Self {
        Self {
            attached: Vec::new(),
            detached: Vec::new(),
            updated: Vec::new(),
        }
    }
}

/// A related model to link: a model (`&tag`), its key (`5`), or either paired with values for
/// the join row's other columns, typed (`(&role, joined!(Membership { level: "admin" }))`) or
/// not (`(&tag, db::values! { pinned: true })`). A [`joined!`](crate::model::joined) value must
/// be of the relation's join-row struct `J`.
pub trait AttachItem<N: Model, J = ()> {
    #[doc(hidden)]
    fn __item(self) -> (N::Key, Values<N::Db>);
}

/// Related models to link: one [`AttachItem`], or an array, `Vec` or slice of them.
pub trait AttachItems<N: Model, J = ()> {
    #[doc(hidden)]
    fn __items(self) -> Vec<(N::Key, Values<N::Db>)>;
}

/// Implements both traits for a single item.
macro_rules! item {
    (impl<$($g:ident),*> for $ty:ty where $($bounds:tt)*) => {
        impl<$($g,)* J> AttachItems<N, J> for $ty where $($bounds)* {
            fn __items(self) -> Vec<(N::Key, Values<N::Db>)> {
                vec![<Self as AttachItem<N, J>>::__item(self)]
            }
        }
    };
}

impl<N: Model, J> AttachItem<N, J> for &N {
    fn __item(self) -> (N::Key, Values<N::Db>) {
        (self.key(), Values::new())
    }
}
item!(impl<N> for &N where N: Model);

impl<N: Model, J, I> AttachItem<N, J> for &Joined<N, I> {
    fn __item(self) -> (N::Key, Values<N::Db>) {
        (self.key(), Values::new())
    }
}
item!(impl<N, I> for &Joined<N, I> where N: Model);

impl<N: Model, J, T: AttachItem<N, J>> AttachItem<N, J> for (T, Values<N::Db>) {
    fn __item(self) -> (N::Key, Values<N::Db>) {
        (self.0.__item().0, self.1)
    }
}
item!(impl<N, T> for (T, Values<N::Db>) where N: Model, T: AttachItem<N, J>);

impl<N: Model, J, T: AttachItem<N, J>> AttachItem<N, J> for (T, JoinValues<J, N::Db>) {
    fn __item(self) -> (N::Key, Values<N::Db>) {
        (self.0.__item().0, self.1.values)
    }
}

impl<N: Model, J, T: AttachItem<N, J>> AttachItems<N, J> for (T, JoinValues<J, N::Db>) {
    fn __items(self) -> Vec<(N::Key, Values<N::Db>)> {
        vec![self.__item()]
    }
}

macro_rules! key_items {
    ($($ty:ty),*) => {$(
        impl<N: Model<Key = $ty>, J> AttachItem<N, J> for $ty {
            fn __item(self) -> (N::Key, Values<N::Db>) {
                (self, Values::new())
            }
        }
        item!(impl<N> for $ty where N: Model<Key = $ty>);

        impl<N: Model<Key = $ty>, J> AttachItem<N, J> for &$ty {
            fn __item(self) -> (N::Key, Values<N::Db>) {
                (*self, Values::new())
            }
        }
        item!(impl<N> for &$ty where N: Model<Key = $ty>);
    )*};
}

key_items!(i16, i32, i64, u16, u32, u64);

impl<N: Model<Key = String>, J> AttachItem<N, J> for String {
    fn __item(self) -> (N::Key, Values<N::Db>) {
        (self, Values::new())
    }
}
item!(impl<N> for String where N: Model<Key = String>);

impl<N: Model<Key = String>, J> AttachItem<N, J> for &String {
    fn __item(self) -> (N::Key, Values<N::Db>) {
        (self.clone(), Values::new())
    }
}
item!(impl<N> for &String where N: Model<Key = String>);

impl<N: Model<Key = String>, J> AttachItem<N, J> for &str {
    fn __item(self) -> (N::Key, Values<N::Db>) {
        (self.to_owned(), Values::new())
    }
}
item!(impl<N> for &str where N: Model<Key = String>);

#[cfg(feature = "uuid")]
mod uuid_items {
    use super::{AttachItem, AttachItems, Model, Values};
    use samavaya_db::types::Uuid;

    impl<N: Model<Key = Uuid>, J> AttachItem<N, J> for Uuid {
        fn __item(self) -> (N::Key, Values<N::Db>) {
            (self, Values::new())
        }
    }
    item!(impl<N> for Uuid where N: Model<Key = Uuid>);

    impl<N: Model<Key = Uuid>, J> AttachItem<N, J> for &Uuid {
        fn __item(self) -> (N::Key, Values<N::Db>) {
            (*self, Values::new())
        }
    }
    item!(impl<N> for &Uuid where N: Model<Key = Uuid>);
}

impl<N: Model, J, T: AttachItem<N, J>, const L: usize> AttachItems<N, J> for [T; L] {
    fn __items(self) -> Vec<(N::Key, Values<N::Db>)> {
        self.into_iter().map(AttachItem::__item).collect()
    }
}

impl<N: Model, J, T: AttachItem<N, J>> AttachItems<N, J> for Vec<T> {
    fn __items(self) -> Vec<(N::Key, Values<N::Db>)> {
        self.into_iter().map(AttachItem::__item).collect()
    }
}

impl<'a, N: Model, J, T> AttachItems<N, J> for &'a [T]
where
    &'a T: AttachItem<N, J>,
{
    fn __items(self) -> Vec<(N::Key, Values<N::Db>)> {
        self.iter().map(AttachItem::__item).collect()
    }
}

impl<'a, N: Model, J, T> AttachItems<N, J> for &'a Vec<T>
where
    &'a T: AttachItem<N, J>,
{
    fn __items(self) -> Vec<(N::Key, Values<N::Db>)> {
        self.iter().map(AttachItem::__item).collect()
    }
}

/// Typed values for columns of a join row `J`, from [`joined!`](crate::model::joined): each
/// field names a column of `J` and takes a value of its type.
///
/// ```
/// # use samavaya::model::{BelongsToMany, JoinValues, joined, model};
/// # #[derive(samavaya::Table, Clone, Debug, PartialEq)] #[cfg_attr(feature = "serde", derive(serde::Serialize))]
/// # pub struct Membership { pub user_id: i64, pub role_id: i64, pub level: String }
/// # #[derive(samavaya::Table, Clone, Debug, PartialEq)] #[cfg_attr(feature = "serde", derive(serde::Serialize))]
/// # pub struct Grant { pub user_id: i64, pub role_id: i64, pub note: String }
/// # #[model] pub struct Role { pub id: i64 }
/// # #[model] pub struct User { pub id: i64, pub roles: BelongsToMany<Role, Membership> }
/// async fn example(user: User, role: Role) -> samavaya::Result<()> {
///     user.roles().attach((&role, joined!(Membership { level: "owner" }))).await
/// }
/// ```
///
/// A column the join row doesn't have, a value of another type, and another struct's values
/// fail to compile:
///
/// ```compile_fail
/// # use samavaya::model::{BelongsToMany, JoinValues, joined, model};
/// # #[derive(samavaya::Table, Clone, Debug, PartialEq)] #[cfg_attr(feature = "serde", derive(serde::Serialize))]
/// # pub struct Membership { pub user_id: i64, pub role_id: i64, pub level: String }
/// # #[derive(samavaya::Table, Clone, Debug, PartialEq)] #[cfg_attr(feature = "serde", derive(serde::Serialize))]
/// # pub struct Grant { pub user_id: i64, pub role_id: i64, pub note: String }
/// # #[model] pub struct Role { pub id: i64 }
/// # #[model] pub struct User { pub id: i64, pub roles: BelongsToMany<Role, Membership> }
/// let values: JoinValues<Membership> = joined!(Membership { rank: "owner" });
/// ```
///
/// ```compile_fail
/// # use samavaya::model::{BelongsToMany, JoinValues, joined, model};
/// # #[derive(samavaya::Table, Clone, Debug, PartialEq)] #[cfg_attr(feature = "serde", derive(serde::Serialize))]
/// # pub struct Membership { pub user_id: i64, pub role_id: i64, pub level: String }
/// # #[derive(samavaya::Table, Clone, Debug, PartialEq)] #[cfg_attr(feature = "serde", derive(serde::Serialize))]
/// # pub struct Grant { pub user_id: i64, pub role_id: i64, pub note: String }
/// # #[model] pub struct Role { pub id: i64 }
/// # #[model] pub struct User { pub id: i64, pub roles: BelongsToMany<Role, Membership> }
/// let values: JoinValues<Membership> = joined!(Membership { level: 5 });
/// ```
///
/// ```compile_fail
/// # use samavaya::model::{BelongsToMany, JoinValues, joined, model};
/// # #[derive(samavaya::Table, Clone, Debug, PartialEq)] #[cfg_attr(feature = "serde", derive(serde::Serialize))]
/// # pub struct Membership { pub user_id: i64, pub role_id: i64, pub level: String }
/// # #[derive(samavaya::Table, Clone, Debug, PartialEq)] #[cfg_attr(feature = "serde", derive(serde::Serialize))]
/// # pub struct Grant { pub user_id: i64, pub role_id: i64, pub note: String }
/// # #[model] pub struct Role { pub id: i64 }
/// # #[model] pub struct User { pub id: i64, pub roles: BelongsToMany<Role, Membership> }
/// async fn example(user: User, role: Role) -> samavaya::Result<()> {
///     user.roles().attach((&role, joined!(Grant { note: "x" }))).await
/// }
/// ```
pub struct JoinValues<J, DB: Backend = Any> {
    values: Values<DB>,
    marker: PhantomData<fn() -> J>,
}

impl<J: TableRow, DB: Backend> JoinValues<J, DB> {
    #[doc(hidden)]
    pub fn __new() -> Self {
        Self {
            values: Values::new(),
            marker: PhantomData,
        }
    }

    /// Sets `column` to `value`, replacing a value set before, for values built in steps:
    ///
    /// ```rust,ignore
    /// let mut values = joined!(Membership { level });
    /// if trial {
    ///     values = values.set(Membership::expires_at, trial_end);
    /// }
    /// user.roles().attach((&role, values)).await?;
    /// ```
    pub fn set<T, V>(mut self, column: Column<J, T>, value: V) -> Self
    where
        T: IntoExpr<DB> + Clone + 'static,
        V: FieldValue<T>,
    {
        self.values = self.values.set(column.name(), value.into_field());
        self
    }

    /// Sets the columns of a fill struct, replacing values set before for them.
    /// `joined!(Membership { ..input })` does it before the columns it names.
    pub fn fill(self, input: impl JoinFill<J, DB>) -> Self {
        input.fill_join(self)
    }
}

/// A struct whose fields set columns of the join row `J`, from `#[derive(Fill)]` with
/// `#[samavaya(joins = J)]`: only the columns it lists, so request input can't set others.
///
/// ```rust,ignore
/// #[derive(Fill)]
/// #[samavaya(joins = Membership)]
/// struct GrantRole {
///     level: String,
/// }
///
/// user.roles().attach((&role, joined!(Membership { granted_by: admin.id, ..input }))).await?;
/// ```
///
/// Fields are matched, renamed, skipped and left out as for a model's
/// [`Fill`](crate::model::Fill), and a reference fills by cloning. A field the join row doesn't have fails to compile:
///
/// ```compile_fail
/// # #[derive(samavaya::Table, Clone, Debug, PartialEq)] #[cfg_attr(feature = "serde", derive(serde::Serialize))]
/// # pub struct Membership { pub user_id: i64, pub role_id: i64, pub level: String }
/// #[derive(samavaya::model::Fill)]
/// #[samavaya(joins = Membership)]
/// struct GrantRole { rank: String }
/// ```
///
/// ```
/// # #[derive(samavaya::Table, Clone, Debug, PartialEq)] #[cfg_attr(feature = "serde", derive(serde::Serialize))]
/// # pub struct Membership { pub user_id: i64, pub role_id: i64, pub level: String }
/// #[derive(samavaya::model::Fill)]
/// #[samavaya(joins = Membership)]
/// struct GrantRole { level: String }
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` doesn't fill the join row `{J}`",
    label = "expected a struct with `#[derive(Fill)]` and `#[samavaya(joins = {J})]`"
)]
pub trait JoinFill<J, DB: Backend> {
    /// Sets the struct's columns on `values`.
    fn fill_join(self, values: JoinValues<J, DB>) -> JoinValues<J, DB>;
}

impl<J, DB: Backend> JoinValues<J, DB> {
    /// The columns' values.
    #[cfg(feature = "factory")]
    pub(crate) fn into_values(self) -> Values<DB> {
        self.values
    }
}

impl<J, DB: Backend> fmt::Debug for JoinValues<J, DB> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.values.columns()).finish()
    }
}

/// The values [`update_join_row`](ManyToMany::update_join_row) sets: [`Values`], or a
/// [`joined!`](crate::model::joined) value of the relation's join row `J`.
pub trait JoinRowValues<DB: Backend, J> {
    #[doc(hidden)]
    fn __values(self) -> Values<DB>;
}

impl<DB: Backend, J> JoinRowValues<DB, J> for Values<DB> {
    fn __values(self) -> Values<DB> {
        self
    }
}

impl<DB: Backend, J> JoinRowValues<DB, J> for JoinValues<J, DB> {
    fn __values(self) -> Values<DB> {
        self.values
    }
}

/// The columns of an insert into a join table, and its rows.
type Batch<DB> = (Vec<Name>, Vec<Vec<ast::Expr<Value<DB>>>>);

/// The join rows of a parent, for writes.
struct JoinRows<N: Model> {
    table: &'static str,
    parent_column: &'static str,
    related_column: &'static str,
    parent: ast::Expr<Value<N::Db>>,
    defaults: Vec<(&'static str, ast::Expr<Value<N::Db>>)>,
    /// The join row's columns an insert must set.
    required: &'static [&'static str],
    stamps: Stamps<N::Db>,
    /// A polymorphic relation's type condition, which every write keeps to.
    morph: Option<MorphCondition>,
}

impl<N: Model> JoinRows<N> {
    fn of<P: Model>(
        relation: &'static dyn AnyRelation<P, N>,
        parent: Option<&ast::Expr<Value<N::Db>>>,
    ) -> Result<Self> {
        let pivot = relation
            .meta()
            .pivot
            .as_ref()
            .expect("a many-to-many relation has a join table");
        let parent = parent
            .cloned()
            .ok_or(Error::InvalidQuery("the parent model has no key to link"))?;
        Ok(Self {
            table: pivot.table,
            parent_column: pivot.parent,
            related_column: pivot.related,
            parent,
            defaults: relation.pivot_defaults(),
            required: pivot.required,
            stamps: pivot.stamps,
            morph: relation.meta().morph,
        })
    }

    fn column(&self, column: &'static str) -> ast::Expr<Value<N::Db>> {
        ast::Expr::Column(ast::ColumnRef::new(Some(Name::Borrowed(self.table)), column))
    }

    /// `parent = ..`, and `related IN (keys)` unless `keys` is `None`.
    fn filter(&self, keys: Option<Vec<N::Key>>) -> Vec<ast::Condition<Value<N::Db>>> {
        let mut filter = vec![ast::Condition::Compare(
            self.column(self.parent_column),
            Compare::Eq,
            self.parent.clone(),
        )];
        if let Some(keys) = keys {
            filter.push(keys_in(self.column(self.related_column), &keys));
        }
        if let Some(morph) = self.morph {
            filter.push(ast::Condition::Compare(
                self.column(morph.column),
                Compare::Eq,
                ast::Expr::Value(N::Db::text(morph.name.to_owned())),
            ));
        }
        filter
    }

    async fn insert(&self, items: Vec<(N::Key, Values<N::Db>)>) -> Result<()> {
        // One instant for every row's timestamps.
        let stamps = (self.stamps)(JoinWrite::Insert);
        // One insert per run of rows with the same columns.
        let mut batches: Vec<Batch<N::Db>> = Vec::new();
        for (key, values) in items {
            let mut columns = vec![Name::Borrowed(self.parent_column), Name::Borrowed(self.related_column)];
            let mut row = vec![self.parent.clone(), key.into_expr().0];
            for (column, _, value) in values.entries {
                columns.push(column);
                row.push(value);
            }
            for (column, value) in self.defaults.iter().chain(&stamps) {
                if !columns.iter().any(|c| c == column) {
                    columns.push(Name::Borrowed(column));
                    row.push(value.clone());
                }
            }
            let missing: Vec<&'static str> = self
                .required
                .iter()
                .copied()
                .filter(|required| !columns.iter().any(|c| c == required))
                .collect();
            if !missing.is_empty() {
                return Err(Error::MissingColumns {
                    model: self.table,
                    fields: missing,
                });
            }
            match batches.last_mut() {
                Some((batch, rows)) if *batch == columns => rows.push(row),
                _ => batches.push((columns, vec![row])),
            }
        }

        for (columns, rows) in batches {
            let insert = Insert {
                table: Table::new(self.table),
                columns,
                source: InsertSource::Values(rows),
                conflict: None,
                returning: Vec::new(),
            };
            execute(&target::<N>(), &Statement::Insert(insert)).await?;
        }
        Ok(())
    }

    async fn delete(&self, keys: Option<Vec<N::Key>>) -> Result<u64> {
        if keys.as_ref().is_some_and(Vec::is_empty) {
            return Ok(0);
        }
        let delete = ast::Delete {
            table: Table::new(self.table),
            filter: self.filter(keys),
            returning: Vec::new(),
        };
        execute(&target::<N>(), &Statement::Delete(delete)).await
    }

    async fn update(&self, key: N::Key, mut values: Values<N::Db>) -> Result<u64> {
        if values.is_empty() {
            return Ok(0);
        }
        for (column, value) in (self.stamps)(JoinWrite::Update) {
            if !values.columns().any(|c| c == column) {
                values.entries.push((Name::Borrowed(column), Vec::new(), value));
            }
        }
        let update = Update {
            table: Table::new(self.table),
            index_hints: Vec::new(),
            set: values
                .entries
                .into_iter()
                .map(|(column, path, value)| Assignment { column, path, value })
                .collect(),
            filter: self.filter(Some(vec![key])),
            returning: Vec::new(),
        };
        execute(&target::<N>(), &Statement::Update(update)).await
    }
}

/// The items with each key once, keeping the last values given for it.
fn distinct<K: Eq + std::hash::Hash + Clone, V>(items: Vec<(K, V)>) -> Vec<(K, V)> {
    let mut out: Vec<(K, V)> = Vec::with_capacity(items.len());
    for (key, value) in items {
        match out.iter_mut().find(|(k, _)| *k == key) {
            Some(entry) => entry.1 = value,
            None => out.push((key, value)),
        }
    }
    out
}

impl<P: Model, N: Model, J> ManyToMany<P, N, J> {
    #[doc(hidden)]
    pub fn __new(relation: &'static dyn AnyRelation<P, N>, parent: &P) -> Self {
        Self {
            relation,
            parent: relation.parent_value(parent),
            query: relation.scoped(parent),
            marker: PhantomData,
        }
    }

    fn rows(&self) -> Result<JoinRows<N>> {
        JoinRows::of(self.relation, self.parent.as_ref())
    }

    /// The query of the related models, to add clauses to.
    pub fn query(&self) -> Builder<N, N::Db> {
        self.query.clone()
    }

    /// The query of the related models with their join rows, which reads
    /// [`Joined<N, J>`](super::Joined)s rather than loading them onto the parent. It takes the
    /// clauses of any query, including the join row's typed columns, and pages:
    ///
    /// ```rust,ignore
    /// let roles = user.roles().joined()
    ///     .order_by(Membership::created_at.desc())
    ///     .paginate(15).page(2).await?;
    /// let role = user.roles().joined().find(2).await?;
    /// let expires_at = role.and_then(|role| role.join.expires_at);
    /// ```
    ///
    /// The related models' own relations load with `load` on the models afterwards.
    pub fn joined(&self) -> Builder<Joined<N, J>, N::Db>
    where
        J: TableRow,
    {
        let pivot = self
            .relation
            .meta()
            .pivot
            .as_ref()
            .expect("a many-to-many relation has a join table");
        let mut query = self.query.clone();
        for &column in pivot.columns {
            query.select.columns.push(ast::Selection {
                expr: ast::Expr::Column(ast::ColumnRef::new(Some(Name::Borrowed(pivot.table)), column)),
                alias: Some(format!("__pivot_{column}").into()),
            });
        }
        query.retype()
    }

    /// The related models.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails.
    pub async fn get(&self) -> Result<Vec<N>> {
        models(&self.query).await
    }

    /// The first related model, if any.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails.
    pub async fn first(&self) -> Result<Option<N>> {
        Ok(models(&self.query.clone().limit(1)).await?.into_iter().next())
    }

    /// The number of related models.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails.
    pub async fn count(&self) -> Result<u64> {
        self.query.count().await
    }

    /// Whether any model is related.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails.
    pub async fn exists(&self) -> Result<bool> {
        self.query.exists().await
    }

    /// Starts an insert of a related model, which `create!(post.tags() { .. })` also does: the
    /// model and its join row are written in one transaction.
    pub fn create(&self) -> CreateBuilder<N> {
        self.link(CreateBuilder::new())
    }

    /// Creates each of `creates` and links it, as [`create`](Self::create) does, in one
    /// transaction; an error writes nothing. `create!([post.tags() { .. }, ..])` is shorter.
    pub fn create_many(&self, creates: impl IntoIterator<Item = CreateBuilder<N>>) -> CreateMany<N> {
        CreateMany::new(creates.into_iter().map(|create| self.link(create)))
    }

    /// `create`, linking the model once inserted.
    fn link(&self, create: CreateBuilder<N>) -> CreateBuilder<N> {
        let relation = self.relation;
        let parent = self.parent.clone();
        create.after(Box::new(move |model: N, _| {
            Box::pin(async move {
                let rows = JoinRows::of(relation, parent.as_ref())?;
                rows.insert(vec![(model.key(), Values::new())]).await?;
                Ok(model)
            })
        }))
    }

    /// Links related models: inserts a join row for each.
    ///
    /// # Errors
    ///
    /// Returns an error if an insert fails, for example on a unique index of the join table
    /// when a model is linked already.
    pub async fn attach(&self, items: impl AttachItems<N, J>) -> Result<()> {
        let items = items.__items();
        if items.is_empty() {
            return Ok(());
        }
        self.rows()?.insert(items).await
    }

    /// Unlinks related models, deleting their join rows but not the models, and returns how many
    /// join rows were deleted.
    ///
    /// # Errors
    ///
    /// Returns an error if a query fails.
    pub async fn detach(&self, items: impl AttachItems<N, J>) -> Result<u64>
    where
        N::Key: for<'r> Decode<'r, N::Db> + Type<N::Db>,
    {
        let keys: Vec<N::Key> = items.__items().into_iter().map(|(key, _)| key).collect();
        let keys = if self.relation.meta().filter.is_some() {
            let current: HashSet<N::Key> = self.current().await?.into_iter().collect();
            keys.into_iter().filter(|key| current.contains(key)).collect()
        } else {
            keys
        };
        self.rows()?.delete(Some(keys)).await
    }

    /// Unlinks every related model, and returns how many join rows were deleted.
    ///
    /// # Errors
    ///
    /// Returns an error if a query fails.
    pub async fn detach_all(&self) -> Result<u64>
    where
        N::Key: for<'r> Decode<'r, N::Db> + Type<N::Db>,
    {
        if self.relation.meta().filter.is_some() {
            let current = self.current().await?;
            return self.rows()?.delete(Some(current)).await;
        }
        self.rows()?.delete(None).await
    }

    /// The keys of the related models.
    async fn current(&self) -> Result<Vec<N::Key>>
    where
        N::Key: for<'r> Decode<'r, N::Db> + Type<N::Db>,
    {
        self.query
            .clone()
            .reorder()
            .pluck(Column::<N, N::Key>::new(N::TABLE, N::KEY))
            .await
    }

    /// Makes `items` the related models: links those that aren't, unlinks the others, and
    /// updates the join rows of the rest with the values given for them. One transaction.
    ///
    /// # Errors
    ///
    /// Returns an error if a query fails; nothing changes then.
    pub async fn sync(&self, items: impl AttachItems<N, J>) -> Result<SyncChanges<N::Key>>
    where
        N::Key: for<'r> Decode<'r, N::Db> + Type<N::Db>,
    {
        let wanted = distinct(items.__items());
        let rows = self.rows()?;
        connection_of::<N>()?
            .transaction(async |_| {
                let listed = self.current().await?;
                let current: HashSet<N::Key> = listed.iter().cloned().collect();
                let wanted_keys: HashSet<&N::Key> = wanted.iter().map(|(key, _)| key).collect();
                let mut changes = SyncChanges::default();
                let detached: Vec<N::Key> = listed.into_iter().filter(|key| !wanted_keys.contains(key)).collect();
                rows.delete(Some(detached.clone())).await?;
                changes.detached = detached;

                let mut inserts = Vec::new();
                for (key, values) in wanted {
                    if current.contains(&key) {
                        if !values.is_empty() {
                            rows.update(key.clone(), values).await?;
                            changes.updated.push(key);
                        }
                    } else {
                        changes.attached.push(key.clone());
                        inserts.push((key, values));
                    }
                }
                if !inserts.is_empty() {
                    rows.insert(inserts).await?;
                }
                Ok(changes)
            })
            .await
    }

    /// Links the `items` that aren't related, and updates the join rows of those that are with
    /// the values given for them; unlinks nothing. One transaction.
    ///
    /// # Errors
    ///
    /// Returns an error if a query fails; nothing changes then.
    pub async fn attach_missing(&self, items: impl AttachItems<N, J>) -> Result<SyncChanges<N::Key>>
    where
        N::Key: for<'r> Decode<'r, N::Db> + Type<N::Db>,
    {
        let items = distinct(items.__items());
        let rows = self.rows()?;
        connection_of::<N>()?
            .transaction(async |_| {
                let current: HashSet<N::Key> = self.current().await?.into_iter().collect();
                let mut changes = SyncChanges::default();
                let mut inserts = Vec::new();
                for (key, values) in items {
                    if current.contains(&key) {
                        if !values.is_empty() {
                            rows.update(key.clone(), values).await?;
                            changes.updated.push(key);
                        }
                    } else {
                        changes.attached.push(key.clone());
                        inserts.push((key, values));
                    }
                }
                if !inserts.is_empty() {
                    rows.insert(inserts).await?;
                }
                Ok(changes)
            })
            .await
    }

    /// Links the `items` that aren't related and unlinks those that are. One transaction.
    ///
    /// # Errors
    ///
    /// Returns an error if a query fails; nothing changes then.
    pub async fn toggle(&self, items: impl AttachItems<N, J>) -> Result<SyncChanges<N::Key>>
    where
        N::Key: for<'r> Decode<'r, N::Db> + Type<N::Db>,
    {
        let items = distinct(items.__items());
        let rows = self.rows()?;
        connection_of::<N>()?
            .transaction(async |_| {
                let current: HashSet<N::Key> = self.current().await?.into_iter().collect();
                let mut changes = SyncChanges::default();
                let mut inserts = Vec::new();
                for (key, values) in items {
                    if current.contains(&key) {
                        changes.detached.push(key);
                    } else {
                        changes.attached.push(key.clone());
                        inserts.push((key, values));
                    }
                }
                rows.delete(Some(changes.detached.clone())).await?;
                if !inserts.is_empty() {
                    rows.insert(inserts).await?;
                }
                Ok(changes)
            })
            .await
    }

    /// Sets columns of a related model's join row, from [`Values`] or a
    /// [`joined!`](crate::model::joined) value, and returns how many rows were updated. A join
    /// row with `updated_at` gets the current time there, unless the values set it.
    ///
    /// # Errors
    ///
    /// Returns an error if the update fails.
    pub async fn update_join_row(
        &self,
        item: impl AttachItem<N, J>,
        values: impl JoinRowValues<N::Db, J>,
    ) -> Result<u64> {
        let (key, _) = item.__item();
        self.rows()?.update(key, values.__values()).await
    }
}

impl<P: Model, N: Model, J> Clone for ManyToMany<P, N, J> {
    fn clone(&self) -> Self {
        Self {
            relation: self.relation,
            parent: self.parent.clone(),
            query: self.query.clone(),
            marker: PhantomData,
        }
    }
}

impl<P: Model, N: Model, J> fmt::Debug for ManyToMany<P, N, J> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ManyToMany")
            .field("relation", &self.relation.meta().name)
            .field("query", &self.query)
            .finish()
    }
}

/// Typed values for a join row's columns, for [`attach`](ManyToMany::attach),
/// [`sync`](ManyToMany::sync), [`toggle`](ManyToMany::toggle) and
/// [`update_join_row`](ManyToMany::update_join_row): `joined!(Membership { level: "owner" })`.
///
/// Each field names a column of the join-row struct, a `#[derive(Table)]`, and takes a value of
/// its type, as in `create!`; `joined!(Membership { level })` is short for `level: level`. A
/// wrong field or value fails to compile, and so does a join row other than the relation's.
/// `..input` at the end sets the columns of a [fill struct](crate::model::JoinFill) that the
/// fields before it don't, and [`JoinValues::set`](crate::model::JoinValues::set) adds columns
/// later.
///
/// ```rust,ignore
/// user.roles().attach((&role, joined!(Membership { level: "admin", expires_at: None }))).await?;
/// user.roles().sync([(1, joined!(Membership { level: "owner" }))]).await?;
/// user.roles().update_join_row(&role, joined!(Membership { level })).await?;
/// ```
///
/// Inserting a join row checks its required columns first: every column that isn't an `Option`,
/// a timestamp or marked `#[samavaya(db_default)]` (and isn't a key the relation sets), returning
/// [`Error::MissingColumns`](crate::Error::MissingColumns) before any query runs.
// Exported under a hidden name, and re-exported as `model::joined!` and `samavaya::joined!`.
#[doc(hidden)]
#[macro_export]
macro_rules! __samavaya_joined {
    ($join:path { $($field:ident $(: $value:expr)?,)* .. $input:expr }) => {
        $crate::model::JoinValues::<$join, _>::__new()
            .fill($input)
            $(.set(<$join>::$field, $crate::__joined_value!($field $(: $value)?)))*
    };
    ($join:path { $($field:ident $(: $value:expr)?),* $(,)? }) => {
        $crate::model::JoinValues::<$join, _>::__new()
            $(.set(<$join>::$field, $crate::__joined_value!($field $(: $value)?)))*
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __joined_value {
    ($field:ident) => {
        $field
    };
    ($field:ident : $value:expr) => {
        $value
    };
}

impl<N: Model, J> Builder<Joined<N, J>, N::Db> {
    /// The related model with key `key`, with its join row, if any:
    /// `user.roles().joined().find(2)`.
    ///
    /// # Errors
    ///
    /// Returns an error if the query fails or the row doesn't decode.
    pub async fn find(&self, key: impl Operand<N::Key, N::Db>) -> Result<Option<Joined<N, J>>>
    where
        Joined<N, J>: for<'r> samavaya_db::FromRow<'r, <N::Db as samavaya_db::Database>::Row>,
    {
        self.clone().filter(N::key_column().eq(key)).first().await
    }
}
