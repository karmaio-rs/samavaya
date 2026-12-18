//! Query listeners (decision 0020): process-wide callbacks told of every statement samavaya runs.

use std::cell::{Cell, RefCell};
use std::fmt;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use karmaio::stream::Stream;
use samavaya_db::error::BoxDynError;
use samavaya_db::sql_str::SqlStr;
use samavaya_db::{Database, Execute};

type Listener = Arc<dyn Fn(&QueryInfo) + Send + Sync>;

static LISTENERS: RwLock<Vec<Listener>> = RwLock::new(Vec::new());

/// Whether a listener is registered: until one is, statements are neither timed nor described.
static LISTENING: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// The registry name of the connection the statement being polled runs on.
    static CONNECTION: RefCell<Option<Arc<str>>> = const { RefCell::new(None) };
}

/// A value bound to a statement, as listeners see it: its Rust type, never the value itself, so
/// secrets stay out of logs.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Binding {
    /// The value's Rust type, as [`std::any::type_name`] reports it.
    pub type_name: &'static str,
}

impl Binding {
    pub(crate) fn of<T: ?Sized>() -> Self {
        Self {
            type_name: std::any::type_name::<T>(),
        }
    }
}

/// A statement samavaya ran, which [`listen`] callbacks receive.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct QueryInfo {
    /// The registry name of the connection it ran on, or `None` for a query given a pool
    /// directly.
    pub connection: Option<String>,
    /// The SQL as sent, with placeholders.
    pub sql: String,
    /// The bound values, in placeholder order. Raw driver queries, such as
    /// [`raw_sql`](fn@samavaya_db::raw_sql) run on a [`Connection`](super::Connection), report none:
    /// the driver encodes their values before samavaya sees them.
    pub bindings: Vec<Binding>,
    /// How long it took, from sending it to receiving its last row, not counting the wait for a
    /// pooled connection.
    pub elapsed: Duration,
}

/// Calls `listener` after each statement that succeeds on any core: the queries of the query
/// builder, models and relations, [`query!`](crate::query!), the schema builder and migrations,
/// raw driver queries run on a [`Connection`](super::Connection) or
/// [`Transaction`](super::Transaction), and the begins, commits, rollbacks and savepoints of
/// transactions.
///
/// Listeners stay registered for the life of the process, and run in registration order on the
/// core that ran the statement, right after it, so they should be quick: hand slow work, such as
/// writing to a file, to a channel. A listener that runs a query of its own sees that query too.
///
/// The rollback of a transaction dropped while open is not reported: the driver sends it with the
/// connection's next statement.
///
/// ```
/// use samavaya::db;
///
/// db::listen(|query| {
///     if query.elapsed.as_millis() > 100 {
///         eprintln!("slow query ({:?}): {}", query.elapsed, query.sql);
///     }
/// });
/// ```
pub fn listen(listener: impl Fn(&QueryInfo) + Send + Sync + 'static) {
    LISTENERS
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .push(Arc::new(listener));
    LISTENING.store(true, Ordering::Release);
}

/// Whether statements need describing for listeners.
#[inline]
pub(crate) fn listening() -> bool {
    LISTENING.load(Ordering::Acquire)
}

/// A statement being timed for listeners.
pub(crate) struct Observation {
    connection: Option<Arc<str>>,
    sql: String,
    bindings: Vec<Binding>,
    start: Instant,
}

impl Observation {
    /// Starts timing `sql` on the connection the current poll runs on, if a listener is
    /// registered.
    pub(crate) fn start(sql: &str, bindings: impl FnOnce() -> Vec<Binding>) -> Option<Self> {
        Self::start_on(None, sql, bindings)
    }

    /// Starts timing `sql` on `connection`, or else the connection the current poll runs on.
    pub(crate) fn start_on(
        connection: Option<Arc<str>>,
        sql: &str,
        bindings: impl FnOnce() -> Vec<Binding>,
    ) -> Option<Self> {
        if !listening() {
            return None;
        }
        Some(Self {
            connection: connection.or_else(current_connection),
            sql: sql.to_owned(),
            bindings: bindings(),
            start: Instant::now(),
        })
    }

    /// Reports the statement as finished now.
    pub(crate) fn finish(self) {
        let info = QueryInfo {
            connection: self.connection.map(|name| name.to_string()),
            sql: self.sql,
            bindings: self.bindings,
            elapsed: self.start.elapsed(),
        };
        let listeners = LISTENERS.read().unwrap_or_else(PoisonError::into_inner).clone();
        for listener in listeners {
            listener(&info);
        }
    }
}

impl fmt::Debug for Observation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Observation")
            .field("sql", &self.sql)
            .finish_non_exhaustive()
    }
}

/// Reports `result`'s statement if it succeeded.
pub(crate) fn finish<T, E>(observation: Option<Observation>, result: &Result<T, E>) {
    if let (Some(observation), Ok(_)) = (observation, result) {
        observation.finish();
    }
}

fn current_connection() -> Option<Arc<str>> {
    CONNECTION.with(|current| current.borrow().clone())
}

/// Runs `future` with `name` as the connection its statements report. It takes the future
/// pinned where it is, so wrapping it doesn't store it twice.
pub(crate) fn on_connection<F: Future>(name: Option<Arc<str>>, future: Pin<&mut F>) -> OnConnection<'_, F> {
    OnConnection { name, future }
}

/// A future whose statements report the connection it was given.
pub(crate) struct OnConnection<'a, F> {
    name: Option<Arc<str>>,
    future: Pin<&'a mut F>,
}

impl<F: Future> Future for OnConnection<'_, F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let this = &mut *self;
        if !listening() {
            return this.future.as_mut().poll(cx);
        }
        let previous = CONNECTION.with(|current| current.replace(this.name.clone()));
        let _restore = Restore(previous);
        this.future.as_mut().poll(cx)
    }
}

/// Puts back the connection an outer future reports, even if polling panics.
struct Restore(Option<Arc<str>>);

impl Drop for Restore {
    fn drop(&mut self) {
        CONNECTION.with(|current| *current.borrow_mut() = self.0.take());
    }
}

/// A row stream reported once it ends without an error.
pub(crate) struct Observed<S> {
    stream: S,
    observation: Option<Observation>,
}

impl<S> Observed<S> {
    pub(crate) fn new(stream: S, observation: Option<Observation>) -> Self {
        Self { stream, observation }
    }
}

impl<S, T, E> Stream for Observed<S>
where
    S: Stream<Item = Result<T, E>>,
{
    type Item = Result<T, E>;

    async fn next(&mut self) -> Option<Self::Item> {
        let item = self.stream.next().await;
        match &item {
            None => {
                if let Some(observation) = self.observation.take() {
                    observation.finish();
                }
            }
            Some(Err(_)) => self.observation = None,
            Some(Ok(_)) => {}
        }
        item
    }
}

/// A raw driver query whose SQL is noted, when the driver takes it, for listeners.
pub(crate) struct Noted<E> {
    query: E,
    connection: Option<Arc<str>>,
    slot: Rc<Cell<Option<Observation>>>,
}

/// The listener report of a [`Noted`] query, made once it succeeds.
pub(crate) struct Note(Rc<Cell<Option<Observation>>>);

/// Wraps `query`, run on `connection`, to report it to listeners.
pub(crate) fn note<E>(query: E, connection: &Arc<str>) -> (Noted<E>, Note) {
    let slot = Rc::new(Cell::new(None));
    let noted = Noted {
        query,
        connection: listening().then(|| connection.clone()),
        slot: slot.clone(),
    };
    (noted, Note(slot))
}

impl Note {
    /// Reports the query if `result` is a success.
    pub(crate) fn finish<T, E>(self, result: &Result<T, E>) {
        finish(self.0.take(), result);
    }
}

impl<'q, DB: Database, E: Execute<'q, DB>> Execute<'q, DB> for Noted<E> {
    fn sql(self) -> SqlStr {
        let sql = self.query.sql();
        if let Some(connection) = self.connection {
            self.slot
                .set(Observation::start_on(Some(connection), sql.as_str(), Vec::new));
        }
        sql
    }

    fn statement(&self) -> Option<&DB::Statement> {
        self.query.statement()
    }

    fn take_arguments(&mut self) -> Result<Option<DB::Arguments>, BoxDynError> {
        self.query.take_arguments()
    }

    fn persistent(&self) -> bool {
        self.query.persistent()
    }
}

/// Reports a transaction control statement, such as `BEGIN` or `RELEASE SAVEPOINT ..`, once
/// `result` shows it succeeded.
pub(crate) fn control(connection: &Arc<str>, sql: impl FnOnce() -> String) -> Option<Observation> {
    if !listening() {
        return None;
    }
    Observation::start_on(Some(connection.clone()), &sql(), Vec::new)
}
