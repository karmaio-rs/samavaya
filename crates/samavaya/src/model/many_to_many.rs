//! Many-to-many relations: their queries, and writes to their join tables.

use std::collections::HashSet;
use std::fmt;
use std::marker::PhantomData;

use samavaya_db::{Decode, Type};

use super::relation::{AnyRelation, Joined, RelationQuery};
use super::write::CreateBuilder;
use super::{Hooks, Model, connection_of, models, target};
use crate::db::{Builder, Column, Values};
use crate::error::{Error, Result};
use crate::query::{IntoExpr, execute};
use crate::sql::Value;
use crate::sql::ast::{self, Assignment, Compare, InList, Insert, InsertSource, Name, Statement, Table, Update};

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
}

/// What [`sync`](ManyToMany::sync) and [`toggle`](ManyToMany::toggle) changed: the keys
/// attached, detached, and whose join rows were updated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncChanges<K> {
    pub attached: Vec<K>,
    pub detached: Vec<K>,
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
/// the join row's other columns (`(&tag, db::values! { pinned: true })`).
pub trait AttachItem<N: Model> {
    #[doc(hidden)]
    fn __item(self) -> (N::Key, Values<N::Db>);
}

/// Related models to link: one [`AttachItem`], or an array, `Vec` or slice of them.
pub trait AttachItems<N: Model> {
    #[doc(hidden)]
    fn __items(self) -> Vec<(N::Key, Values<N::Db>)>;
}

/// Implements both traits for a single item.
macro_rules! item {
    (impl<$($g:ident),*> for $ty:ty where $($bounds:tt)*) => {
        impl<$($g),*> AttachItems<N> for $ty where $($bounds)* {
            fn __items(self) -> Vec<(N::Key, Values<N::Db>)> {
                vec![<Self as AttachItem<N>>::__item(self)]
            }
        }
    };
}

impl<N: Model> AttachItem<N> for &N {
    fn __item(self) -> (N::Key, Values<N::Db>) {
        (self.key(), Values::new())
    }
}
item!(impl<N> for &N where N: Model);

impl<N: Model, J> AttachItem<N> for &Joined<N, J> {
    fn __item(self) -> (N::Key, Values<N::Db>) {
        (self.key(), Values::new())
    }
}
item!(impl<N, J> for &Joined<N, J> where N: Model);

impl<N: Model, T: AttachItem<N>> AttachItem<N> for (T, Values<N::Db>) {
    fn __item(self) -> (N::Key, Values<N::Db>) {
        (self.0.__item().0, self.1)
    }
}
item!(impl<N, T> for (T, Values<N::Db>) where N: Model, T: AttachItem<N>);

macro_rules! key_items {
    ($($ty:ty),*) => {$(
        impl<N: Model<Key = $ty>> AttachItem<N> for $ty {
            fn __item(self) -> (N::Key, Values<N::Db>) {
                (self, Values::new())
            }
        }
        item!(impl<N> for $ty where N: Model<Key = $ty>);

        impl<N: Model<Key = $ty>> AttachItem<N> for &$ty {
            fn __item(self) -> (N::Key, Values<N::Db>) {
                (*self, Values::new())
            }
        }
        item!(impl<N> for &$ty where N: Model<Key = $ty>);
    )*};
}

key_items!(i16, i32, i64, u16, u32, u64);

impl<N: Model<Key = String>> AttachItem<N> for String {
    fn __item(self) -> (N::Key, Values<N::Db>) {
        (self, Values::new())
    }
}
item!(impl<N> for String where N: Model<Key = String>);

impl<N: Model<Key = String>> AttachItem<N> for &String {
    fn __item(self) -> (N::Key, Values<N::Db>) {
        (self.clone(), Values::new())
    }
}
item!(impl<N> for &String where N: Model<Key = String>);

impl<N: Model<Key = String>> AttachItem<N> for &str {
    fn __item(self) -> (N::Key, Values<N::Db>) {
        (self.to_owned(), Values::new())
    }
}
item!(impl<N> for &str where N: Model<Key = String>);

#[cfg(feature = "uuid")]
mod uuid_items {
    use super::{AttachItem, AttachItems, Model, Values};
    use samavaya_db::types::Uuid;

    impl<N: Model<Key = Uuid>> AttachItem<N> for Uuid {
        fn __item(self) -> (N::Key, Values<N::Db>) {
            (self, Values::new())
        }
    }
    item!(impl<N> for Uuid where N: Model<Key = Uuid>);

    impl<N: Model<Key = Uuid>> AttachItem<N> for &Uuid {
        fn __item(self) -> (N::Key, Values<N::Db>) {
            (*self, Values::new())
        }
    }
    item!(impl<N> for &Uuid where N: Model<Key = Uuid>);
}

impl<N: Model, T: AttachItem<N>, const L: usize> AttachItems<N> for [T; L] {
    fn __items(self) -> Vec<(N::Key, Values<N::Db>)> {
        self.into_iter().map(AttachItem::__item).collect()
    }
}

impl<N: Model, T: AttachItem<N>> AttachItems<N> for Vec<T> {
    fn __items(self) -> Vec<(N::Key, Values<N::Db>)> {
        self.into_iter().map(AttachItem::__item).collect()
    }
}

impl<'a, N: Model, T> AttachItems<N> for &'a [T]
where
    &'a T: AttachItem<N>,
{
    fn __items(self) -> Vec<(N::Key, Values<N::Db>)> {
        self.iter().map(AttachItem::__item).collect()
    }
}

impl<'a, N: Model, T> AttachItems<N> for &'a Vec<T>
where
    &'a T: AttachItem<N>,
{
    fn __items(self) -> Vec<(N::Key, Values<N::Db>)> {
        self.iter().map(AttachItem::__item).collect()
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
}

impl<N: Model> JoinRows<N> {
    fn of<P: Model>(
        relation: &'static dyn AnyRelation<P, N>,
        parent: Option<&ast::Expr<Value<N::Db>>>,
    ) -> Result<Self> {
        let pivot = relation.pivot().expect("a many-to-many relation has a join table");
        let parent = parent
            .cloned()
            .ok_or(Error::InvalidQuery("the parent model has no key to link"))?;
        Ok(Self {
            table: pivot.table,
            parent_column: pivot.parent,
            related_column: pivot.related,
            parent,
            defaults: relation.pivot_defaults(),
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
            filter.push(ast::Condition::In {
                expr: self.column(self.related_column),
                list: InList::Values(keys.into_iter().map(|key| key.into_expr().0).collect()),
                negated: false,
            });
        }
        filter
    }

    async fn insert(&self, items: Vec<(N::Key, Values<N::Db>)>) -> Result<()> {
        // One insert per run of rows with the same columns.
        let mut batches: Vec<Batch<N::Db>> = Vec::new();
        for (key, values) in items {
            let mut columns = vec![Name::Borrowed(self.parent_column), Name::Borrowed(self.related_column)];
            let mut row = vec![self.parent.clone(), key.into_expr().0];
            for (column, _, value) in values.entries {
                columns.push(column);
                row.push(value);
            }
            for (column, value) in &self.defaults {
                if !columns.iter().any(|c| c == column) {
                    columns.push(Name::Borrowed(column));
                    row.push(value.clone());
                }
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

    async fn update(&self, key: N::Key, values: Values<N::Db>) -> Result<u64> {
        if values.is_empty() {
            return Ok(0);
        }
        let update = Update {
            table: Table::new(self.table),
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
        let relation = self.relation;
        let parent = self.parent.clone();
        CreateBuilder::new().after(Box::new(move |model: N| {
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
    pub async fn attach(&self, items: impl AttachItems<N>) -> Result<()> {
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
    pub async fn detach(&self, items: impl AttachItems<N>) -> Result<u64>
    where
        N::Key: for<'r> Decode<'r, N::Db> + Type<N::Db>,
    {
        let keys: Vec<N::Key> = items.__items().into_iter().map(|(key, _)| key).collect();
        let keys = if self.relation.has_filter() {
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
        if self.relation.has_filter() {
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
    pub async fn sync(&self, items: impl AttachItems<N>) -> Result<SyncChanges<N::Key>>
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

    /// Links the `items` that aren't related and unlinks those that are. One transaction.
    ///
    /// # Errors
    ///
    /// Returns an error if a query fails; nothing changes then.
    pub async fn toggle(&self, items: impl AttachItems<N>) -> Result<SyncChanges<N::Key>>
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

    /// Sets columns of a related model's join row, and returns how many rows were updated.
    ///
    /// # Errors
    ///
    /// Returns an error if the update fails.
    pub async fn update_join_row(&self, item: impl AttachItem<N>, values: Values<N::Db>) -> Result<u64> {
        let (key, _) = item.__item();
        self.rows()?.update(key, values).await
    }
}

impl<P: Model, N: Model + Hooks, J> ManyToMany<P, N, J> {
    /// Inserts several related models and their join rows, in one transaction.
    ///
    /// # Errors
    ///
    /// Returns an error if an insert or hook fails; nothing is written then.
    pub async fn create_many(&self, creates: impl IntoIterator<Item = CreateBuilder<N>>) -> Result<Vec<N>> {
        let creates: Vec<CreateBuilder<N>> = creates.into_iter().collect();
        connection_of::<N>()?
            .transaction(async |_| {
                let mut created = Vec::with_capacity(creates.len());
                for create in creates {
                    let model = create.await?;
                    self.attach(&model).await?;
                    created.push(model);
                }
                Ok(created)
            })
            .await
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
            .field("relation", &self.relation.name())
            .field("query", &self.query)
            .finish()
    }
}
