//! The query builder's clauses.

use crate::model::relation::Loader;
use std::fmt;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::Arc;

use samavaya_db::any::Any;

use super::expr::{IntoColumn, IntoCondition, IntoOrder, IntoSelections, IntoSource};
use super::target::{On, Target};
use super::typed::InOrderOfColumn;
use super::values::Values;
use crate::backend::Backend;
use crate::sql::Value;
use crate::sql::ast::{self, Distinct, Function, Join, JoinKind, Lock, LockMode, LockWait, Select, Union};

/// A query under construction, over the shared expression tree.
///
/// [`db::table`](crate::db::table) starts one. Clauses are added by methods that take and return
/// the builder; methods such as [`get`](Self::get), [`count`](Self::count) and
/// [`update`](Self::update) run it. Running borrows the builder, so one query can be counted and
/// then fetched, and cloning it is cheap.
///
/// `M` is the model a query returns (`()` for [`db::table`](crate::db::table)), and `DB` its
/// backend: [`Any`] until [narrowed](Self::narrow).
pub struct Builder<M = (), DB: Backend = Any> {
    pub(crate) select: Select<Value<DB>>,
    pub(crate) on: On<DB>,
    /// A model query's eager loads and relation aggregates.
    pub(crate) eager: Vec<Rc<dyn Loader<M>>>,
    /// The columns a create through this relation query sets: the parent's key, and the columns
    /// the relation's filter compares with a value.
    pub(crate) defaults: Vec<(&'static str, ast::Expr<Value<DB>>)>,
    /// For a through relation's query, which creates can't go through: its name, and the
    /// relation that creates its models.
    pub(crate) read_only: Option<(&'static str, &'static str)>,
    /// For a soft-deleting model's table: the columns its deletes set instead of removing rows.
    pub(crate) soft_delete: Option<Rc<dyn Fn() -> Values<DB>>>,
    /// Whether the query reads from its connection's writer rather than a replica.
    pub(crate) writer: bool,
    model: PhantomData<fn() -> M>,
}

/// The alias of the derived table a union is read from.
const UNION: &str = "union";

impl<M, DB: Backend> Builder<M, DB> {
    /// A query without eager loads or relation defaults.
    fn with_parts(select: Select<Value<DB>>, on: On<DB>, soft_delete: Option<Rc<dyn Fn() -> Values<DB>>>) -> Self {
        Self {
            select,
            on,
            eager: Vec::new(),
            defaults: Vec::new(),
            read_only: None,
            soft_delete,
            writer: false,
            model: PhantomData,
        }
    }

    pub(crate) fn from_source(source: ast::Source<Value<DB>>, on: On<DB>) -> Self {
        Self::with_parts(Select::from(source), on, None)
    }

    /// The same query, returning rows of another type.
    pub(crate) fn retype<N>(self) -> Builder<N, DB> {
        Builder::with_parts(self.select, self.on, self.soft_delete)
    }

    /// The same query, without its model type, eager loads or relation defaults.
    pub(crate) fn untyped(&self) -> Builder<(), DB> {
        Builder::with_parts(self.select.clone(), self.on.clone(), self.soft_delete.clone())
    }

    pub(crate) fn into_query(self) -> ast::Query<Value<DB>> {
        ast::Query::Select(Box::new(self.select))
    }

    fn map(mut self, f: impl FnOnce(&mut Select<Value<DB>>)) -> Self {
        f(&mut self.select);
        self
    }

    /// Selects these columns or expressions instead of `*`.
    ///
    /// Untyped names and expressions (`select(["id", "name as author"])`, or a tuple mixing
    /// them) make the query return untyped rows, read with `get::<T>()`. Typed columns
    /// (`select((RoleUser::user_id, RoleUser::role_id))`) make it return tuples of their types,
    /// read with `get()`. To mix them, convert a typed column with
    /// [`expr`](crate::db::Column::expr).
    pub fn select<S: IntoSelections<DB>>(mut self, columns: S) -> Builder<S::Rows, DB> {
        self.select.columns = columns.into_selections().into_iter().map(|s| s.0).collect();
        self.retype()
    }

    /// Adds columns or expressions to the selection. The query then returns untyped rows.
    pub fn add_select(mut self, columns: impl IntoSelections<DB>) -> Builder<(), DB> {
        self.select
            .columns
            .extend(columns.into_selections().into_iter().map(|s| s.0));
        self.retype()
    }

    /// Returns distinct rows only.
    pub fn distinct(self) -> Self {
        self.map(|s| s.distinct = Distinct::Rows)
    }

    fn join_with(self, kind: JoinKind, source: impl IntoSource<DB>, on: Option<ast::Condition<Value<DB>>>) -> Self {
        self.map(|s| {
            s.joins.push(Join {
                kind,
                source: source.into_source().0,
                on,
            });
        })
    }

    /// Inner join: `join("posts", col("posts.user_id").eq(col("users.id")))`.
    pub fn join(self, source: impl IntoSource<DB>, on: impl IntoCondition<DB>) -> Self {
        self.join_with(JoinKind::Inner, source, Some(on.into_condition().0))
    }

    /// Left outer join.
    pub fn left_join(self, source: impl IntoSource<DB>, on: impl IntoCondition<DB>) -> Self {
        self.join_with(JoinKind::Left, source, Some(on.into_condition().0))
    }

    /// Right outer join. SQLite supports it from version 3.39.
    pub fn right_join(self, source: impl IntoSource<DB>, on: impl IntoCondition<DB>) -> Self {
        self.join_with(JoinKind::Right, source, Some(on.into_condition().0))
    }

    /// Cross join: every combination of rows.
    pub fn cross_join(self, source: impl IntoSource<DB>) -> Self {
        self.join_with(JoinKind::Cross, source, None)
    }

    /// Keeps the rows that match `condition`. Several filters must all match; combine conditions
    /// with `|` for "or".
    pub fn filter(self, condition: impl IntoCondition<DB>) -> Self {
        let condition = condition.into_condition().0;
        if is_true(&condition) {
            return self;
        }
        self.map(|s| s.filter.push(condition))
    }

    /// Groups rows by these columns or expressions: `group_by(["status"])`.
    pub fn group_by<C: IntoColumn<DB>>(self, columns: impl IntoIterator<Item = C>) -> Self {
        self.map(|s| s.group_by.extend(columns.into_iter().map(|c| c.into_column().0)))
    }

    /// Keeps the groups that match `condition`.
    pub fn having(self, condition: impl IntoCondition<DB>) -> Self {
        let condition = condition.into_condition().0;
        if is_true(&condition) {
            return self;
        }
        self.map(|s| s.having.push(condition))
    }

    /// Sorts by a column (`"name"`, ascending) or an [`Order`](super::Order):
    /// `order_by(col("votes").desc())`. Later orders break ties of earlier ones.
    pub fn order_by(self, order: impl IntoOrder<DB>) -> Self {
        self.map(|s| s.order_by.push(order.into_order().0))
    }

    /// Sorts by `column`, newest first.
    pub fn latest(self, column: impl IntoColumn<DB>) -> Self {
        self.order_by(column.into_column().desc())
    }

    /// Sorts by `column`, oldest first.
    pub fn oldest(self, column: impl IntoColumn<DB>) -> Self {
        self.order_by(column.into_column().asc())
    }

    /// Sorts by the position of `column`'s value in `values`, first to last; rows whose value
    /// isn't listed come after them. A typed column takes values of its own type, and `None`
    /// matches `NULL`. An empty list adds no order.
    ///
    /// ```
    /// # use samavaya::db;
    /// let orders = db::table("orders").in_order_of("status", ["shipped", "delivered", "cancelled"]);
    /// ```
    pub fn in_order_of<V>(self, column: impl InOrderOfColumn<DB, V>, values: impl IntoIterator<Item = V>) -> Self {
        let arms: Vec<_> = values
            .into_iter()
            .enumerate()
            .map(|(position, value)| (column.__holds(value).0, ast::Expr::Value(DB::int(position as i64))))
            .collect();
        if arms.is_empty() {
            return self;
        }
        let unlisted = ast::Expr::Value(DB::int(arms.len() as i64));
        self.map(|s| {
            s.order_by.push(ast::Order {
                expr: ast::Expr::Case(arms, Some(Box::new(unlisted))),
                descending: false,
            });
        })
    }

    /// Sorts randomly.
    pub fn in_random_order(self) -> Self {
        self.map(|s| {
            s.order_by.push(ast::Order {
                expr: ast::Expr::Function(Function::Random, Vec::new()),
                descending: false,
            });
        })
    }

    /// Removes the sort orders.
    pub fn reorder(self) -> Self {
        self.map(|s| s.order_by.clear())
    }

    /// Returns at most `limit` rows.
    pub fn limit(self, limit: u64) -> Self {
        self.map(|s| s.limit = Some(limit))
    }

    /// Skips the first `offset` rows.
    pub fn offset(self, offset: u64) -> Self {
        self.map(|s| s.offset = Some(offset))
    }

    fn lock(self, mode: LockMode) -> Self {
        self.map(|s| {
            s.lock = Some(Lock {
                mode,
                wait: LockWait::Wait,
                of: Vec::new(),
            })
        })
    }

    /// Reads from the connection's writer rather than a read replica, as for a row another
    /// request has just written. Eager loads still read from the replicas: see
    /// [`db::read_from_writer`](crate::db::read_from_writer) for a whole scope. Writes always use
    /// the writer.
    pub fn use_write_connection(mut self) -> Self {
        self.writer = true;
        self
    }

    /// Locks the selected rows for update until the transaction ends (`FOR UPDATE`). SQLite has
    /// no row locks: its write transactions lock the database.
    pub fn lock_for_update(self) -> Self {
        self.lock(LockMode::Update)
    }

    /// Locks the selected rows against updates until the transaction ends (`FOR SHARE`).
    pub fn shared_lock(self) -> Self {
        self.lock(LockMode::Share)
    }

    /// With a row lock, skips rows another transaction has locked instead of waiting.
    pub fn skip_locked(self) -> Self {
        self.map(|s| {
            if let Some(lock) = &mut s.lock {
                lock.wait = LockWait::SkipLocked;
            }
        })
    }

    /// With a row lock, fails instead of waiting for rows another transaction has locked.
    pub fn no_wait(self) -> Self {
        self.map(|s| {
            if let Some(lock) = &mut s.lock {
                lock.wait = LockWait::NoWait;
            }
        })
    }

    /// Whether the query only reads a union, with no clauses of its own.
    fn as_union(&mut self) -> Option<&mut Union<Value<DB>>> {
        let s = &mut self.select;
        let bare = matches!(s.distinct, Distinct::No)
            && s.columns.is_empty()
            && s.joins.is_empty()
            && s.filter.is_empty()
            && s.group_by.is_empty()
            && s.having.is_empty()
            && s.order_by.is_empty()
            && s.limit.is_none()
            && s.offset.is_none()
            && s.lock.is_none();
        match &mut s.from {
            Some(ast::Source::Subquery(query, alias)) if bare && alias == UNION => match &mut **query {
                ast::Query::Union(union) => Some(union),
                ast::Query::Select(_) => None,
            },
            _ => None,
        }
    }

    fn union_with<N>(mut self, other: Builder<N, DB>, all: bool) -> Self {
        if let Some(union) = self.as_union() {
            union.rest.push((all, other.select));
            return self;
        }

        let union = Union {
            first: self.select,
            rest: vec![(all, other.select)],
            order_by: Vec::new(),
            limit: None,
            offset: None,
        };
        let mut combined = Self::from_source(
            ast::Source::Subquery(Box::new(ast::Query::Union(Box::new(union))), UNION.into()),
            self.on,
        );
        combined.eager = self.eager;
        combined
    }

    /// Combines the rows of both queries, without duplicates. Clauses added afterwards apply to
    /// the combined rows.
    pub fn union<N>(self, other: Builder<N, DB>) -> Self {
        self.union_with(other, false)
    }

    /// Combines the rows of both queries, keeping duplicates.
    pub fn union_all<N>(self, other: Builder<N, DB>) -> Self {
        self.union_with(other, true)
    }

    /// Applies a local scope: a function that adds clauses to a query, such as ordering, a limit
    /// or eager loads. A scope that only filters is better written as a function returning a
    /// [`Condition`](crate::db::Condition), passed to `filter`.
    ///
    /// ```rust,ignore
    /// impl Post {
    ///     pub fn popular() -> Condition { Post::votes.gt(100) }
    ///
    ///     pub fn trending(query: Builder<Post>) -> Builder<Post> {
    ///         query.filter(Post::votes.gt(10)).order_by(Post::votes.desc()).limit(10)
    ///     }
    /// }
    ///
    /// let posts = Post::query().filter(Post::popular()).scope(Post::trending).get().await?;
    /// ```
    pub fn scope(self, scope: impl FnOnce(Self) -> Self) -> Self {
        scope(self)
    }

    /// Applies `clauses` when `condition` is true: `when(only_active, |q| q.filter(..))`.
    pub fn when(self, condition: bool, clauses: impl FnOnce(Self) -> Self) -> Self {
        if condition { clauses(self) } else { self }
    }

    /// Applies `clauses` with the value, when there is one.
    pub fn when_some<T>(self, value: Option<T>, clauses: impl FnOnce(Self, T) -> Self) -> Self {
        match value {
            Some(value) => clauses(self, value),
            None => self,
        }
    }

    /// Runs the query on the connection registered as `name`. It still joins a transaction its
    /// scope has open on that connection.
    pub fn connection(mut self, name: &str) -> Self {
        self.on = On::Named(Arc::from(name));
        self
    }

    /// Runs the query on a [`Connection`](crate::db::Connection), a
    /// [`Transaction`](crate::db::Transaction) or a pool, instead of the default connection.
    ///
    /// A query given a transaction fails with
    /// [`Error::TransactionFinished`](crate::Error::TransactionFinished) once it has committed or
    /// rolled back.
    pub fn on(mut self, target: impl Into<Target<DB>>) -> Self {
        self.on = target.into().0;
        self
    }
}

impl<M> Builder<M, Any> {
    /// Narrows the query to the backend `DB`, so it can use that backend's types and methods.
    /// It must then run on a connection to that backend, or fails with
    /// [`Error::WrongBackend`](crate::Error::WrongBackend).
    pub fn narrow<DB: Backend>(self) -> Builder<M, DB> {
        Builder {
            select: self.select.map(&mut DB::narrow),
            on: self.on.narrow(),
            eager: self.eager,
            defaults: self
                .defaults
                .into_iter()
                .map(|(column, value)| (column, value.map(&mut DB::narrow)))
                .collect(),
            read_only: self.read_only,
            soft_delete: self
                .soft_delete
                .map(|values| Rc::new(move || values().narrow::<DB>()) as Rc<dyn Fn() -> Values<DB>>),
            writer: self.writer,
            model: PhantomData,
        }
    }
}

impl<M, DB: Backend> Clone for Builder<M, DB> {
    fn clone(&self) -> Self {
        Self {
            select: self.select.clone(),
            on: self.on.clone(),
            eager: self.eager.clone(),
            defaults: self.defaults.clone(),
            read_only: self.read_only,
            soft_delete: self.soft_delete.clone(),
            writer: self.writer,
            model: PhantomData,
        }
    }
}

impl<M, DB: Backend> fmt::Debug for Builder<M, DB> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Builder")
            .field("select", &self.select)
            .field("on", &self.on)
            .finish()
    }
}

/// Combines the rows of several queries, without duplicates: `db::union([a, b, c])`.
///
/// # Panics
///
/// Panics if `queries` is empty.
pub fn union<M, DB: Backend>(queries: impl IntoIterator<Item = Builder<M, DB>>) -> Builder<M, DB> {
    combine(queries, false)
}

/// Combines the rows of several queries, keeping duplicates.
///
/// # Panics
///
/// Panics if `queries` is empty.
pub fn union_all<M, DB: Backend>(queries: impl IntoIterator<Item = Builder<M, DB>>) -> Builder<M, DB> {
    combine(queries, true)
}

fn combine<M, DB: Backend>(queries: impl IntoIterator<Item = Builder<M, DB>>, all: bool) -> Builder<M, DB> {
    let mut queries = queries.into_iter();
    let first = queries.next().expect("a union needs at least one query");
    queries.fold(first, |union, query| union.union_with(query, all))
}

/// Whether `condition` is the empty conjunction, which a `None` condition becomes.
fn is_true<V>(condition: &ast::Condition<V>) -> bool {
    matches!(condition, ast::Condition::All(all) if all.is_empty())
}
