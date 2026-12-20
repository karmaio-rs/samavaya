//! Transactions shared between their handle and the ambient queries that join them.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::fmt;
use std::marker::PhantomData;
use std::panic::resume_unwind;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;

use karmaio::runtime::spawn_local;
use karmaio::stream::Stream;
use karmaio::sync::local::{Mutex, MutexGuard};
use samavaya_db::any::{Any, AnyConnection, AnyPoolConnection, AnyQueryResult, AnyRow, AnyStatement, AnyTypeInfo};
use samavaya_db::sql_str::SqlStr;
use samavaya_db::transaction::{
    TransactionManager, begin_ansi_transaction_sql, commit_ansi_transaction_sql, rollback_ansi_transaction_sql,
};
use samavaya_db::{Database, Either, Execute, Executor};

use super::listener;
use super::observer::{self, TransactionObserver, TransactionOutcome};
use super::registry::Entry;
use super::scope::{self, Frame, Kind, Scope};
use super::stream::{TryAsyncStream, try_stream};
use crate::error::{Error, Result};

type Manager = <Any as Database>::TransactionManager;

/// Work to run after the outermost transaction commits.
struct Deferred {
    /// The level that registered it: a rollback of this level discards it.
    depth: usize,
    /// The scope to run it in: the registering scope, without its transactions.
    scope: Scope,
    work: Pin<Box<dyn Future<Output = Result<()>>>>,
}

/// A connection with a transaction open, shared by every level's handle and by the ambient
/// queries that join it.
pub(crate) struct Shared {
    name: Arc<str>,
    conn: Mutex<AnyPoolConnection>,
    state: RefCell<State>,
}

#[derive(Default)]
struct State {
    /// The levels begun and not yet committed or rolled back, counting rollbacks queued with
    /// `start_rollback`. The driver's own depth can't count those: SQLite's lowers its depth only
    /// once its worker thread runs the rollback.
    depth: usize,
    /// Levels above this depth were dropped while open, and are rolled back on the connection's
    /// next use.
    rollback_to: Option<usize>,
    /// A query stream holds the connection.
    streaming: bool,
    deferred: Vec<Deferred>,
    /// The observers of open levels, by the level whose outcome settles them.
    observers: Vec<(usize, Rc<observer::State>)>,
}

/// The error for a query on a transaction whose connection a stream still holds: waiting for
/// the stream would deadlock code that queries while reading it.
fn busy() -> samavaya_db::Error {
    samavaya_db::Error::InvalidArgument(
        "the transaction's connection is busy: a query stream on it is still open".to_owned(),
    )
}

impl Shared {
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// The connection's name, shared.
    pub(crate) fn shared_name(&self) -> Arc<str> {
        self.name.clone()
    }

    /// Whether the level `depth` is still open.
    pub(crate) fn is_open(&self, depth: usize) -> bool {
        self.state.borrow().depth >= depth
    }

    /// Locks the connection for one query, after rolling back levels dropped while open.
    pub(crate) async fn lock(&self) -> Result<MutexGuard<'_, AnyPoolConnection>, samavaya_db::Error> {
        if self.state.borrow().streaming {
            return Err(busy());
        }

        let mut conn = self.conn.lock().await;
        self.settle(&mut conn);
        Ok(conn)
    }

    /// Locks the connection for a query stream, which holds it until the stream is dropped.
    pub(crate) async fn lock_for_stream(
        &self,
    ) -> Result<(MutexGuard<'_, AnyPoolConnection>, Streaming<'_>), samavaya_db::Error> {
        let conn = self.lock().await?;
        self.state.borrow_mut().streaming = true;
        Ok((conn, Streaming(self)))
    }

    /// Queues the rollback of levels dropped while open. The connection sends it before its next
    /// statement.
    fn settle(&self, conn: &mut AnyConnection) {
        let mut state = self.state.borrow_mut();
        if let Some(target) = state.rollback_to.take() {
            while state.depth > target {
                Manager::start_rollback(conn);
                state.depth -= 1;
            }
        }
    }

    /// Notes that the level `depth` was dropped while open: it and the levels inside it roll
    /// back, now if the connection is free and otherwise on its next use.
    fn abandon(&self, depth: usize) {
        {
            let mut state = self.state.borrow_mut();
            let target = depth - 1;
            state.rollback_to = Some(state.rollback_to.map_or(target, |t| t.min(target)));
            state.deferred.retain(|d| d.depth < depth);
        }
        self.settle_observers(depth, TransactionOutcome::RolledBack);

        if let Ok(mut conn) = self.conn.try_lock() {
            self.settle(&mut conn);
        }
    }

    /// An observer of the level `depth`.
    pub(crate) fn observe(&self, depth: usize) -> TransactionObserver {
        if !self.is_open(depth) {
            return TransactionObserver::settled(TransactionOutcome::RolledBack);
        }
        let (observer, state) = TransactionObserver::pending();
        self.state.borrow_mut().observers.push((depth, state));
        observer
    }

    /// Settles the observers of the level `from` and the levels inside it.
    fn settle_observers(&self, from: usize, outcome: TransactionOutcome) {
        let settled: Vec<_> = {
            let mut state = self.state.borrow_mut();
            let (settled, open) = std::mem::take(&mut state.observers)
                .into_iter()
                .partition(|(depth, _)| *depth >= from);
            state.observers = open;
            settled
        };
        for (_, observer) in settled {
            observer.resolve(outcome);
        }
    }

    /// Defers `work` until the outermost transaction commits.
    pub(crate) fn defer(&self, depth: usize, work: impl Future<Output = Result<()>> + 'static) {
        self.state.borrow_mut().deferred.push(Deferred {
            depth,
            scope: Scope::current().without_transactions(),
            work: Box::pin(work),
        });
    }

    /// Begins a level: the transaction, or a savepoint inside it.
    pub(crate) async fn begin_level(self: &Rc<Self>) -> Result<Transaction<'static>> {
        self.begin_level_with(None).await
    }

    /// Holds a connection of `entry`'s pool, with no transaction open, for work that needs one
    /// connection throughout, such as a session lock and the transactions run under it.
    #[cfg(feature = "migrate")]
    pub(crate) async fn pin(entry: &Entry) -> Result<Rc<Shared>> {
        Ok(Rc::new(Shared {
            name: entry.name.clone(),
            conn: Mutex::new(entry.writer().acquire().await?),
            state: RefCell::default(),
        }))
    }

    /// Begins a level, beginning the transaction with `statement` instead of the driver's
    /// `BEGIN`, such as SQLite's `BEGIN IMMEDIATE`.
    pub(crate) async fn begin_level_with(self: &Rc<Self>, statement: Option<SqlStr>) -> Result<Transaction<'static>> {
        let mut conn = self.lock().await?;
        let depth = {
            let mut state = self.state.borrow_mut();
            state.depth += 1;
            state.depth
        };
        let mut tx = Transaction {
            shared: self.clone(),
            depth,

            // If this future is dropped while `BEGIN` is in flight, the level may exist, so the
            // dropped handle rolls it back, as the driver's own transactions do.
            open: true,
            parent: PhantomData,
        };

        let observation = listener::control(&self.name, || begin_sql(&mut conn, statement.as_ref(), depth - 1));
        match Manager::begin(&mut conn, statement).await {
            Ok(()) => {
                listener::finish(observation, &Ok::<(), ()>(()));
                Ok(tx)
            }
            Err(error) => {
                // The driver restores its depth before failing: there is nothing to roll back.
                tx.open = false;
                self.state.borrow_mut().depth -= 1;
                Err(error.into())
            }
        }
    }

    fn fetch_many<'q, E>(self: Rc<Self>, query: E) -> TryAsyncStream<'q, Either<AnyQueryResult, AnyRow>>
    where
        E: 'q + Execute<'q, Any>,
    {
        try_stream! {
            let (mut conn, _streaming) = self.lock_for_stream().await?;
            let mut stream = conn.fetch_many(query);

            while let Some(step) = stream.next().await.transpose()? {
                r#yield!(step);
            }

            Ok(())
        }
    }
}

/// The statement that begins a level above the `open` levels on `conn`: `statement` if given,
/// else the driver's own.
fn begin_sql(conn: &mut AnyConnection, statement: Option<&SqlStr>, open: usize) -> String {
    if let Some(statement) = statement {
        return statement.as_str().to_owned();
    }
    #[cfg(feature = "_sqlite")]
    if open == 0
        && let Some(sqlite) = conn.as_sqlite()
    {
        return sqlite.transaction_mode().begin_sql().to_owned();
    }
    #[cfg(not(feature = "_sqlite"))]
    let _ = conn;
    begin_ansi_transaction_sql(open).as_str().to_owned()
}

/// Whether `conn` is a Postgres connection whose open transaction had a statement fail. A
/// connection that fails to say is left to the commit, which then fails too.
async fn is_transaction_failed(conn: &mut AnyConnection) -> bool {
    #[cfg(feature = "postgres")]
    if let Some(conn) = conn.as_postgres() {
        return conn.is_transaction_failed().await.unwrap_or(false);
    }
    let _ = conn;
    false
}

impl Drop for Shared {
    fn drop(&mut self) {
        // Roll back whatever is still open before the connection goes back to its pool.
        let conn = self.conn.get_mut();
        for _ in 0..self.state.get_mut().depth {
            Manager::start_rollback(conn);
        }
        self.settle_observers(1, TransactionOutcome::RolledBack);
    }
}

/// Marks a transaction's connection as held by a query stream, until dropped.
pub(crate) struct Streaming<'a>(&'a Shared);

impl Drop for Streaming<'_> {
    fn drop(&mut self) {
        self.0.state.borrow_mut().streaming = false;
    }
}

/// Where a query on a connection handle runs: the transaction its scope has open on that
/// connection, or the connection's pool.
pub(crate) enum Target {
    Transaction(Rc<Shared>),
    Pool(Rc<Entry>),
}

impl Target {
    /// Resolves the target for the connection `entry` in the current scope.
    pub(crate) fn resolve(entry: &Rc<Entry>) -> Self {
        match scope::transaction_for(&entry.name) {
            Some(shared) => Self::Transaction(shared),
            None => {
                // Its access isn't known: a write, for a sticky scope.
                entry.writer();
                Self::Pool(entry.clone())
            }
        }
    }

    /// The registry name of the connection.
    fn name(&self) -> &Arc<str> {
        match self {
            Self::Transaction(shared) => &shared.name,
            Self::Pool(entry) => &entry.name,
        }
    }

    pub(crate) fn fetch_many<'q, E>(self, query: E) -> TryAsyncStream<'q, Either<AnyQueryResult, AnyRow>>
    where
        E: 'q + Execute<'q, Any>,
    {
        let (query, note) = listener::note(query, self.name());
        try_stream! {
            match self {
                Self::Transaction(shared) => {
                    let mut stream = shared.fetch_many(query);
                    while let Some(step) = stream.next().await.transpose()? {
                        r#yield!(step);
                    }
                }
                Self::Pool(entry) => {
                    let mut stream = entry.pool.fetch_many(query);
                    while let Some(step) = stream.next().await.transpose()? {
                        r#yield!(step);
                    }
                }
            }
            note.finish(&Ok::<(), ()>(()));

            Ok(())
        }
    }

    pub(crate) async fn execute<'q, E>(self, query: E) -> Result<AnyQueryResult, samavaya_db::Error>
    where
        E: 'q + Execute<'q, Any>,
    {
        let (query, note) = listener::note(query, self.name());
        let result = match self {
            Self::Transaction(shared) => shared.lock().await?.execute(query).await,
            Self::Pool(entry) => entry.pool.execute(query).await,
        };
        note.finish(&result);
        result
    }

    pub(crate) async fn fetch_all<'q, E>(self, query: E) -> Result<Vec<AnyRow>, samavaya_db::Error>
    where
        E: 'q + Execute<'q, Any>,
    {
        let (query, note) = listener::note(query, self.name());
        let result = match self {
            Self::Transaction(shared) => shared.lock().await?.fetch_all(query).await,
            Self::Pool(entry) => entry.pool.fetch_all(query).await,
        };
        note.finish(&result);
        result
    }

    pub(crate) async fn fetch_optional<'q, E>(self, query: E) -> Result<Option<AnyRow>, samavaya_db::Error>
    where
        E: 'q + Execute<'q, Any>,
    {
        let (query, note) = listener::note(query, self.name());
        let result = match self {
            Self::Transaction(shared) => shared.lock().await?.fetch_optional(query).await,
            Self::Pool(entry) => entry.pool.fetch_optional(query).await,
        };
        note.finish(&result);
        result
    }

    pub(crate) async fn prepare_with(
        self,
        sql: SqlStr,
        parameters: &[AnyTypeInfo],
    ) -> Result<AnyStatement, samavaya_db::Error> {
        match self {
            Self::Transaction(shared) => shared.lock().await?.prepare_with(sql, parameters).await,
            Self::Pool(entry) => entry.pool.prepare_with(sql, parameters).await,
        }
    }
}

/// An open transaction, or a savepoint inside one.
///
/// [`db::transaction`](super::transaction) passes one to its closure, and [`db::begin`](super::begin)
/// returns one to commit or roll back by hand. Queries run on it when passed as their executor,
/// and ambient queries on its connection join it inside its closure or [`scope`](Self::scope).
///
/// Dropping an open transaction rolls it back: the rollback is sent before the connection's next
/// statement, or when it returns to its pool.
pub struct Transaction<'a> {
    shared: Rc<Shared>,
    depth: usize,
    open: bool,
    /// A savepoint borrows the level it was begun in.
    parent: PhantomData<&'a mut ()>,
}

impl Transaction<'_> {
    /// Begins a transaction on a connection from `entry`'s writer, trying once more on another
    /// connection if the connection is lost before the transaction has begun.
    pub(crate) async fn begin_root(entry: &Entry) -> Result<Transaction<'static>> {
        match Self::begin_on(entry).await {
            Err(error) if error.is_lost_connection() => Self::begin_on(entry).await,
            result => result,
        }
    }

    async fn begin_on(entry: &Entry) -> Result<Transaction<'static>> {
        let shared = Rc::new(Shared {
            name: entry.name.clone(),
            conn: Mutex::new(crate::query::acquire::<Any>(entry.writer()).await?),
            state: RefCell::default(),
        });

        shared.begin_level().await
    }

    pub(crate) fn shared(&self) -> &Rc<Shared> {
        &self.shared
    }

    /// The name of the connection the transaction runs on.
    pub fn connection_name(&self) -> &str {
        &self.shared.name
    }

    /// The level: 1 for the transaction, 2 or more for savepoints inside it.
    pub fn depth(&self) -> usize {
        self.depth
    }

    /// Begins a savepoint inside this level, to commit or roll back by hand.
    ///
    /// # Errors
    ///
    /// Returns an error if the savepoint can't be created.
    pub async fn begin(&mut self) -> Result<Transaction<'_>> {
        self.shared.begin_level().await
    }

    /// Runs `f` in a savepoint inside this level, which it commits when `f` returns `Ok` and
    /// rolls back otherwise.
    ///
    /// # Errors
    ///
    /// Returns `f`'s error after rolling back, or an error if the savepoint can't be created or
    /// released.
    pub async fn transaction<T>(&mut self, f: impl AsyncFnOnce(&mut Transaction<'_>) -> Result<T>) -> Result<T> {
        let savepoint = self.begin().await?;
        run(savepoint, f).await
    }

    /// Runs `future` so that ambient queries on this transaction's connection join this level.
    pub async fn scope<F: Future>(&mut self, future: F) -> F::Output {
        scope::run(Some(self.frame()), future).await
    }

    /// Runs `work` once the outermost transaction commits; a rollback of this level discards it.
    ///
    /// If `work` fails, work registered after it doesn't run, and the commit returns
    /// [`Error::AfterCommit`].
    pub fn after_commit(&self, work: impl Future<Output = Result<()>> + 'static) {
        self.shared.defer(self.depth, work);
    }

    /// Commits the transaction, or releases the savepoint into the level around it.
    ///
    /// Committing the transaction then runs its [after-commit](Self::after_commit) work, in a task
    /// of its own, so a caller that stops waiting can't commit the data and lose the work.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't commit, or [`Error::SavepointOpen`] if a savepoint
    /// begun inside this level is still open, in which case this level rolls back.
    /// [`Error::RolledBack`] means a savepoint was rolled back already, with a level around it, and
    /// [`Error::TransactionAborted`] that a statement failed in a Postgres transaction, which then
    /// rolls back. An [`Error::AfterCommit`] means the data is committed but after-commit work
    /// failed.
    pub async fn commit(mut self) -> Result<()> {
        let shared = self.shared.clone();

        if self.depth > 1 {
            let mut conn = shared.lock().await?;
            match shared.state.borrow().depth.cmp(&self.depth) {
                Ordering::Greater => return Err(Error::SavepointOpen),
                Ordering::Less => {
                    self.open = false;
                    return Err(Error::RolledBack);
                }
                Ordering::Equal => {}
            }

            let depth = self.depth;
            let observation =
                listener::control(&shared.name, || commit_ansi_transaction_sql(depth).as_str().to_owned());
            let committed = Manager::commit(&mut conn).await;
            listener::finish(observation, &committed);
            committed?;
            self.open = false;

            let mut state = shared.state.borrow_mut();
            state.depth -= 1;

            // The savepoint's work and observers now wait for the level around it.
            for deferred in &mut state.deferred {
                deferred.depth = deferred.depth.min(self.depth - 1);
            }
            for (depth, _) in &mut state.observers {
                *depth = (*depth).min(self.depth - 1);
            }

            return Ok(());
        }

        let deferred = std::mem::take(&mut shared.state.borrow_mut().deferred);
        let has_work = !deferred.is_empty();

        // From here on, `Shared`'s drop rolls back a transaction that did not commit.
        self.open = false;
        drop(self);

        let commit = async move {
            {
                let mut conn = shared.lock().await?;
                if shared.state.borrow().depth != 1 {
                    return Err(Error::SavepointOpen);
                }

                // Postgres refuses to commit a transaction whose statement failed: its `COMMIT`
                // rolls back without an error. Roll back openly instead, and say so.
                if is_transaction_failed(&mut conn).await {
                    let observation =
                        listener::control(&shared.name, || rollback_ansi_transaction_sql(1).as_str().to_owned());
                    let rolled_back = Manager::rollback(&mut conn).await;
                    listener::finish(observation, &rolled_back);
                    shared.settle_observers(1, TransactionOutcome::RolledBack);
                    // A failed rollback leaves the level open, for `Shared`'s drop to roll back.
                    rolled_back?;
                    shared.state.borrow_mut().depth = 0;
                    return Err(Error::TransactionAborted);
                }

                let observation =
                    listener::control(&shared.name, || commit_ansi_transaction_sql(1).as_str().to_owned());
                let committed = Manager::commit(&mut conn).await;
                listener::finish(observation, &committed);
                let outcome = match &committed {
                    Ok(()) => TransactionOutcome::Committed,
                    Err(samavaya_db::Error::Database(_)) => TransactionOutcome::RolledBack,
                    Err(_) => TransactionOutcome::Unknown,
                };
                shared.settle_observers(1, outcome);
                committed?;
                shared.state.borrow_mut().depth = 0;
            }

            // Return the connection to its pool before running the work.
            drop(shared);

            for Deferred { scope, work, .. } in deferred {
                scope
                    .run(work)
                    .await
                    .map_err(|error| Error::AfterCommit(Box::new(error)))?;
            }

            Ok(())
        };

        if !has_work {
            return commit.await;
        }

        match spawn_local(commit).await {
            Ok(result) => result,
            Err(error) if error.is_panic() => resume_unwind(error.into_panic()),
            Err(_) => Err(Error::other("the transaction's commit task was cancelled")),
        }
    }

    /// Rolls back the transaction, or the savepoint and everything done since it began.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't roll back. The connection then rolls back before
    /// its next statement, or when it returns to its pool.
    pub async fn rollback(mut self) -> Result<()> {
        let shared = self.shared.clone();
        let mut conn = shared.lock().await?;

        shared.settle_observers(self.depth, TransactionOutcome::RolledBack);

        // Savepoints still open inside this level go first.
        {
            let mut state = shared.state.borrow_mut();
            state.deferred.retain(|d| d.depth < self.depth);
            while state.depth > self.depth {
                Manager::start_rollback(&mut conn);
                state.depth -= 1;
            }

            // A level around this one was dropped, which rolled this one back with it.
            if state.depth < self.depth {
                self.open = false;
                return Ok(());
            }
        }

        let depth = self.depth;
        let observation = listener::control(&shared.name, || {
            rollback_ansi_transaction_sql(depth).as_str().to_owned()
        });
        let rolled_back = Manager::rollback(&mut conn).await;
        listener::finish(observation, &rolled_back);
        rolled_back?;
        self.open = false;
        shared.state.borrow_mut().depth -= 1;
        Ok(())
    }

    /// Observes how this transaction or savepoint ends. A savepoint's outcome follows the levels
    /// around it: see [`TransactionObserver`].
    ///
    /// ```
    /// # use samavaya::db::{self, TransactionOutcome};
    /// # async fn example() -> samavaya::Result<()> {
    /// let mut tx = db::begin().await?;
    /// let savepoint = tx.begin().await?;
    /// let observer = savepoint.observe();
    ///
    /// savepoint.commit().await?;
    /// assert_eq!(observer.outcome(), None);
    ///
    /// tx.rollback().await?;
    /// assert_eq!(observer.wait().await, TransactionOutcome::RolledBack);
    /// # Ok(()) }
    /// ```
    pub fn observe(&self) -> TransactionObserver {
        self.shared.observe(self.depth)
    }

    /// A frame that makes ambient queries on this connection join this level.
    fn frame(&self) -> Rc<Frame> {
        scope::push(Kind::Transaction {
            shared: self.shared.clone(),
            depth: self.depth,
        })
    }
}

/// Runs `f` in the transaction or savepoint `tx`, committing it when `f` returns `Ok` and rolling
/// it back otherwise.
pub(crate) async fn run<T>(tx: Transaction<'_>, f: impl AsyncFnOnce(&mut Transaction<'_>) -> Result<T>) -> Result<T> {
    run_with(tx, f).await
}

/// Runs `f` in `tx` as [`run`] does, for an `f` with an error type of its own.
pub(crate) async fn run_with<T, E: From<Error>>(
    mut tx: Transaction<'_>,
    f: impl AsyncFnOnce(&mut Transaction<'_>) -> std::result::Result<T, E>,
) -> std::result::Result<T, E> {
    let frame = tx.frame();

    match scope::run(Some(frame), f(&mut tx)).await {
        Ok(value) => {
            tx.commit().await?;
            Ok(value)
        }
        Err(error) => {
            // `f`'s error matters more than a failed rollback, which the connection retries on its
            // next use.
            let _ = tx.rollback().await;
            Err(error)
        }
    }
}

impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        if self.open {
            self.shared.abandon(self.depth);
        }
    }
}

impl fmt::Debug for Transaction<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Transaction")
            .field("connection", &self.shared.name)
            .field("depth", &self.depth)
            .field("open", &self.open)
            .finish()
    }
}

impl<'c> Executor<'c> for &'c mut Transaction<'_> {
    type Database = Any;

    fn fetch_many<'q, E>(
        self,
        query: E,
    ) -> impl Stream<Item = Result<Either<AnyQueryResult, AnyRow>, samavaya_db::Error>>
    where
        E: 'q + Execute<'q, Any>,
    {
        Target::Transaction(self.shared.clone()).fetch_many(query)
    }

    async fn execute<'q, E>(self, query: E) -> Result<AnyQueryResult, samavaya_db::Error>
    where
        E: 'q + Execute<'q, Any>,
    {
        Target::Transaction(self.shared.clone()).execute(query).await
    }

    async fn fetch_all<'q, E>(self, query: E) -> Result<Vec<AnyRow>, samavaya_db::Error>
    where
        E: 'q + Execute<'q, Any>,
    {
        Target::Transaction(self.shared.clone()).fetch_all(query).await
    }

    async fn fetch_optional<'q, E>(self, query: E) -> Result<Option<AnyRow>, samavaya_db::Error>
    where
        E: 'q + Execute<'q, Any>,
    {
        Target::Transaction(self.shared.clone()).fetch_optional(query).await
    }

    async fn prepare_with(self, sql: SqlStr, parameters: &[AnyTypeInfo]) -> Result<AnyStatement, samavaya_db::Error> {
        Target::Transaction(self.shared.clone())
            .prepare_with(sql, parameters)
            .await
    }
}
