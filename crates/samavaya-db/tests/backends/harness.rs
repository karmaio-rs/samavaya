// The shared suite's helpers. Included at the root of each suite binary: `main.rs` runs the
// suite against each backend, and the `any-*` binaries run it through `Any`.

use std::future::{Future, poll_fn};
use std::pin::pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::Poll;
use std::time::Duration;

use samavaya_db::{
    AssertSqlSafe, ColumnIndex, Connection, Database, Decode, Executor, Type,
    pool::{Pool, PoolOptions},
    query_scalar, raw_sql,
};

/// Connect options for a backend.
pub(crate) type Options<DB> = <<DB as Database>::Connection as Connection>::Options;

/// What a backend provides for the shared suite.
pub(crate) trait Backend: Database {
    /// The backend's pool: `Pool<Self>`, or `AnyPool` for `Any`.
    type Pool: Clone;

    /// Options building [`Pool`](Backend::Pool).
    type PoolOptions: TestPoolOptions<Pool = Self::Pool, Options = Options<Self>>;

    /// Default pool options.
    fn pool_options() -> Self::PoolOptions;

    /// Creates an empty schema, database or file called `name`, and returns options connecting
    /// to it. Returns `None` when the backend's server is not configured.
    fn create(name: &str) -> Option<Options<Self>>;

    /// Drops what [`create`](Backend::create) made. Runs during unwinding too, so it must not
    /// panic.
    fn destroy(name: &str);

    /// Rewrites `?` placeholders into the backend's syntax.
    fn sql(text: &str) -> AssertSqlSafe<String> {
        AssertSqlSafe(text.to_owned())
    }

    /// The rows a statement changed.
    fn rows_affected(result: &Self::QueryResult) -> u64;

    /// The definition of an auto-incrementing 64-bit primary key.
    const ID: &'static str;

    /// The type of a binary column that holds a few megabytes.
    const BLOB: &'static str;

    /// The type of a text column that holds a few megabytes.
    const TEXT: &'static str;

    /// A query that takes a few hundred milliseconds and returns one row.
    const SLOW_QUERY: &'static str;

    /// A query that fails after a few hundred milliseconds.
    const SLOW_FAILING_QUERY: &'static str;
}

/// The pool settings the suite changes, for `PoolOptions` and `AnyPoolOptions` alike.
pub(crate) trait TestPoolOptions: Sized {
    type Pool;
    type Options;

    fn max_connections(self, max: u32) -> Self;

    fn acquire_timeout(self, timeout: Duration) -> Self;

    fn test_before_acquire(self, test: bool) -> Self;

    fn connect_lazy_with(self, options: Self::Options) -> Self::Pool;
}

impl<DB: Database> TestPoolOptions for PoolOptions<DB> {
    type Pool = Pool<DB>;
    type Options = Options<DB>;

    fn max_connections(self, max: u32) -> Self {
        PoolOptions::max_connections(self, max)
    }

    fn acquire_timeout(self, timeout: Duration) -> Self {
        PoolOptions::acquire_timeout(self, timeout)
    }

    fn test_before_acquire(self, test: bool) -> Self {
        PoolOptions::test_before_acquire(self, test)
    }

    fn connect_lazy_with(self, options: Options<DB>) -> Pool<DB> {
        PoolOptions::connect_lazy_with(self, options)
    }
}

#[cfg(feature = "_backend")]
impl TestPoolOptions for samavaya_db::any::AnyPoolOptions {
    type Pool = samavaya_db::any::AnyPool;
    type Options = samavaya_db::any::AnyConnectOptions;

    fn max_connections(self, max: u32) -> Self {
        samavaya_db::any::AnyPoolOptions::max_connections(self, max)
    }

    fn acquire_timeout(self, timeout: Duration) -> Self {
        samavaya_db::any::AnyPoolOptions::acquire_timeout(self, timeout)
    }

    fn test_before_acquire(self, test: bool) -> Self {
        samavaya_db::any::AnyPoolOptions::test_before_acquire(self, test)
    }

    fn connect_lazy_with(self, options: samavaya_db::any::AnyConnectOptions) -> samavaya_db::any::AnyPool {
        samavaya_db::any::AnyPoolOptions::connect_lazy_with(self, options)
    }
}

pub(crate) fn run<F: Future>(future: F) -> F::Output {
    karmaio::Runtime::new().expect("runtime").block_on(future)
}

/// An empty namespace for one test, dropped with it.
pub(crate) struct TestDb<DB: Backend> {
    name: String,
    options: Options<DB>,
}

impl<DB: Backend> TestDb<DB> {
    /// Creates the namespace, or returns `None` if the backend is not configured.
    fn new() -> Option<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let name = format!(
            "samavaya_{}_{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let options = DB::create(&name)?;
        Some(Self { name, options })
    }

    pub(crate) fn options(&self) -> Options<DB> {
        self.options.clone()
    }

    pub(crate) async fn connect(&self) -> DB::Connection {
        <DB::Connection as Connection>::connect_with(&self.options)
            .await
            .expect("connect")
    }

    /// Pool options with a short acquire timeout, so an exhausted pool fails rather than hangs.
    pub(crate) fn pool_options(&self) -> DB::PoolOptions {
        DB::pool_options().acquire_timeout(Duration::from_secs(5))
    }

    pub(crate) fn pool(&self, max_connections: u32) -> DB::Pool {
        self.pool_options()
            .max_connections(max_connections)
            .connect_lazy_with(self.options())
    }
}

impl<DB: Backend> Drop for TestDb<DB> {
    fn drop(&mut self) {
        DB::destroy(&self.name);
    }
}

/// Runs `test` with a fresh namespace. Skips it when the backend is not configured.
pub(crate) fn with_db<DB: Backend>(test: impl AsyncFnOnce(&TestDb<DB>)) {
    with_db_on(karmaio::RuntimeBuilder::new(), test);
}

/// Like [`with_db`], on a runtime built by `runtime`.
pub(crate) fn with_db_on<DB: Backend>(runtime: karmaio::RuntimeBuilder, test: impl AsyncFnOnce(&TestDb<DB>)) {
    let Some(db) = TestDb::<DB>::new() else {
        eprintln!("skipped: {} is not configured", DB::NAME);
        return;
    };
    runtime.build().expect("runtime").block_on(test(&db));
}

/// Runs `test` with a connection to a fresh namespace, then closes it.
pub(crate) fn with_conn<DB: Backend>(test: impl AsyncFnOnce(&mut DB::Connection)) {
    with_db::<DB>(async |db| {
        let mut conn = db.connect().await;
        test(&mut conn).await;
        conn.close().await.expect("close");
    });
}

/// Polls `future` once, then drops it: a cancellation at its first await point.
pub(crate) async fn poll_once<F: Future>(future: F) {
    let mut future = pin!(future);
    poll_fn(|cx| {
        let _ = future.as_mut().poll(cx);
        Poll::Ready(())
    })
    .await;
}

/// Substitutes the backend's column types into `text`: `{id}`, `{blob}` and `{text}`.
pub(crate) fn ddl<DB: Backend>(text: &str) -> AssertSqlSafe<String> {
    AssertSqlSafe(
        text.replace("{id}", DB::ID)
            .replace("{blob}", DB::BLOB)
            .replace("{text}", DB::TEXT),
    )
}

/// Counts the rows of `table`.
pub(crate) async fn count<'e, DB, E>(executor: E, table: &str) -> i64
where
    DB: Backend,
    E: Executor<'e, Database = DB>,
    i64: Type<DB> + for<'r> Decode<'r, DB>,
    usize: ColumnIndex<DB::Row>,
{
    query_scalar(AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
        .fetch_one(executor)
        .await
        .expect("count")
}

/// Creates `numbers (n BIGINT)` holding 1 to `total`, in batches of literal rows.
pub(crate) async fn create_numbers<DB: Backend>(conn: &mut DB::Connection, total: i64)
where
    for<'c> &'c mut DB::Connection: Executor<'c, Database = DB>,
{
    raw_sql("CREATE TABLE numbers (n BIGINT NOT NULL)")
        .execute(&mut *conn)
        .await
        .expect("create numbers");
    let mut start = 1;
    while start <= total {
        let end = (start + 999).min(total);
        let values: Vec<String> = (start..=end).map(|n| format!("({n})")).collect();
        raw_sql(AssertSqlSafe(format!(
            "INSERT INTO numbers (n) VALUES {}",
            values.join(", ")
        )))
        .execute(&mut *conn)
        .await
        .expect("insert numbers");
        start = end + 1;
    }
}

/// Returns the kind of a database error, panicking on any other result.
pub(crate) fn error_kind<T: std::fmt::Debug>(result: Result<T, samavaya_db::Error>) -> samavaya_db::error::ErrorKind {
    match result {
        Err(samavaya_db::Error::Database(error)) => error.kind(),
        other => panic!("expected a database error, got {other:?}"),
    }
}

/// Rewrites `?` placeholders as `$1`, `$2` and so on.
pub(crate) fn numbered_placeholders(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    let mut n = 0;
    for c in text.chars() {
        if c == '?' {
            n += 1;
            out.push('$');
            out.push_str(&n.to_string());
        } else {
            out.push(c);
        }
    }
    out
}
