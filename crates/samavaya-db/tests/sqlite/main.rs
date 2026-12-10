//! End-to-end tests of the SQLite driver. They need no server: each test uses an in-memory
//! database or a file in a temporary directory.

mod pool;
mod types;

use std::future::{Future, poll_fn};
use std::path::PathBuf;
use std::pin::pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::Poll;
use std::time::Duration;

use karmaio::stream::Stream;
use samavaya_db::{
    Connection, Error, Executor, Row,
    error::ErrorKind,
    query, query_scalar, raw_sql,
    sqlite::{SqliteConnectOptions, SqliteConnection, SqliteJournalMode, SqliteTransactionMode},
};

pub(crate) fn run<F: Future>(future: F) -> F::Output {
    karmaio::Runtime::new().expect("runtime").block_on(future)
}

/// Options for a private in-memory database.
pub(crate) fn memory() -> SqliteConnectOptions {
    "sqlite::memory:".parse().expect("url")
}

/// Runs `test` with a fresh in-memory connection, then closes it.
pub(crate) fn with_conn(test: impl AsyncFnOnce(&mut SqliteConnection)) {
    run(async {
        let mut conn = SqliteConnection::connect_with(&memory()).await.expect("connect");
        test(&mut conn).await;
        conn.close().await.expect("close");
    });
}

/// A database file in the system's temporary directory, removed with its WAL files on drop.
pub(crate) struct TempDb {
    path: PathBuf,
}

impl TempDb {
    pub(crate) fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let name = format!(
            "samavaya-test-{}-{}.db",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        Self {
            path: std::env::temp_dir().join(name),
        }
    }

    pub(crate) fn options(&self) -> SqliteConnectOptions {
        SqliteConnectOptions::new().filename(&self.path).create_if_missing(true)
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let mut path = self.path.clone().into_os_string();
            path.push(suffix);
            let _ = std::fs::remove_file(path);
        }
    }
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

pub(crate) async fn count(conn: &mut SqliteConnection, table: &str) -> i64 {
    query_scalar(samavaya_db::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
        .fetch_one(conn)
        .await
        .expect("count")
}

/// A query that keeps the worker thread busy for a while before returning its one row.
const SLOW_QUERY: &str = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 3000000) \
                          SELECT COUNT(*) FROM c";

#[test]
fn connects_and_runs_a_simple_query() {
    with_conn(async |conn| {
        let one: i64 = query_scalar("SELECT 1").fetch_one(&mut *conn).await.expect("query");
        assert_eq!(one, 1);
        conn.ping().await.expect("ping");
    });
}

#[test]
fn binds_parameters_and_reports_results() {
    with_conn(async |conn| {
        raw_sql("CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT NOT NULL)")
            .execute(&mut *conn)
            .await
            .expect("create");

        let done = query("INSERT INTO notes (body) VALUES (?), (?)")
            .bind("first")
            .bind("second")
            .execute(&mut *conn)
            .await
            .expect("insert");
        assert_eq!(done.rows_affected(), 2);
        assert_eq!(done.last_insert_rowid(), 2);

        // Numbered parameters may be reused and reordered.
        let body: String = query_scalar("SELECT body FROM notes WHERE id = ?2 AND ?1 = ?1")
            .bind("ignored")
            .bind(1_i64)
            .fetch_one(&mut *conn)
            .await
            .expect("select");
        assert_eq!(body, "first");

        let rows = query("SELECT id, body FROM notes ORDER BY id")
            .fetch_all(&mut *conn)
            .await
            .expect("fetch");
        let bodies: Vec<String> = rows.iter().map(|row| row.get("body")).collect();
        assert_eq!(bodies, ["first", "second"]);
        assert_eq!(rows[1].get::<i64, _>(0), 2);

        let missing = query("SELECT id FROM notes WHERE id = 99")
            .fetch_optional(&mut *conn)
            .await
            .expect("fetch");
        assert!(missing.is_none());
    });
}

#[test]
fn raw_sql_runs_several_statements() {
    with_conn(async |conn| {
        let mut results = raw_sql(
            "CREATE TABLE t (x INTEGER); INSERT INTO t VALUES (1); INSERT INTO t VALUES (2), (3); SELECT x FROM t",
        )
        .fetch_many(&mut *conn);

        let mut affected = Vec::new();
        let mut rows = 0;
        while let Some(step) = results.next().await {
            match step.expect("step") {
                samavaya_db::Either::Left(done) => affected.push(done.rows_affected()),
                samavaya_db::Either::Right(_) => rows += 1,
            }
        }
        drop(results);

        assert_eq!(affected, [0, 1, 2, 0]);
        assert_eq!(rows, 3);
    });
}

#[test]
fn reports_constraint_violations() {
    with_conn(async |conn| {
        raw_sql("CREATE TABLE u (email TEXT UNIQUE)")
            .execute(&mut *conn)
            .await
            .expect("create");
        query("INSERT INTO u VALUES ('a@example.com')")
            .execute(&mut *conn)
            .await
            .expect("insert");

        let error = query("INSERT INTO u VALUES ('a@example.com')")
            .execute(&mut *conn)
            .await
            .expect_err("duplicate");
        let Error::Database(error) = error else {
            panic!("expected a database error, got {error:?}");
        };
        assert_eq!(error.kind(), ErrorKind::UniqueViolation);

        // The connection is still usable.
        assert_eq!(count(conn, "u").await, 1);
    });
}

#[test]
fn enforces_foreign_keys_by_default() {
    with_conn(async |conn| {
        raw_sql(
            "CREATE TABLE parent (id INTEGER PRIMARY KEY); \
             CREATE TABLE child (parent_id INTEGER REFERENCES parent (id))",
        )
        .execute(&mut *conn)
        .await
        .expect("create");

        let error = query("INSERT INTO child VALUES (1)")
            .execute(&mut *conn)
            .await
            .expect_err("dangling reference");
        let Error::Database(error) = error else {
            panic!("expected a database error, got {error:?}");
        };
        assert_eq!(error.kind(), ErrorKind::ForeignKeyViolation);
    });
}

#[test]
fn transactions_commit_roll_back_and_nest() {
    with_conn(async |conn| {
        raw_sql("CREATE TABLE t (x INTEGER)")
            .execute(&mut *conn)
            .await
            .expect("create");

        let mut tx = conn.begin().await.expect("begin");
        query("INSERT INTO t VALUES (1)")
            .execute(&mut *tx)
            .await
            .expect("insert");
        {
            let mut inner = tx.begin().await.expect("savepoint");
            query("INSERT INTO t VALUES (2)")
                .execute(&mut *inner)
                .await
                .expect("insert");
            inner.rollback().await.expect("rollback savepoint");
        }
        {
            let mut inner = tx.begin().await.expect("savepoint");
            query("INSERT INTO t VALUES (3)")
                .execute(&mut *inner)
                .await
                .expect("insert");
            inner.commit().await.expect("release savepoint");
        }
        tx.commit().await.expect("commit");

        let values: Vec<i64> = query_scalar("SELECT x FROM t ORDER BY x")
            .fetch_all(&mut *conn)
            .await
            .expect("select");
        assert_eq!(values, [1, 3]);

        let mut tx = conn.begin().await.expect("begin");
        query("INSERT INTO t VALUES (4)")
            .execute(&mut *tx)
            .await
            .expect("insert");
        tx.rollback().await.expect("rollback");
        assert_eq!(count(conn, "t").await, 2);
        assert!(!conn.is_in_transaction());
    });
}

#[test]
fn a_dropped_transaction_rolls_back() {
    with_conn(async |conn| {
        raw_sql("CREATE TABLE t (x INTEGER)")
            .execute(&mut *conn)
            .await
            .expect("create");

        let mut tx = conn.begin().await.expect("begin");
        query("INSERT INTO t VALUES (1)")
            .execute(&mut *tx)
            .await
            .expect("insert");
        drop(tx);

        assert_eq!(count(conn, "t").await, 0);
        assert!(!conn.is_in_transaction());
    });
}

#[test]
fn a_cancelled_savepoint_leaves_the_enclosing_transaction_open() {
    with_conn(async |conn| {
        raw_sql("CREATE TABLE t (x INTEGER)")
            .execute(&mut *conn)
            .await
            .expect("create");

        let mut tx = conn.begin().await.expect("begin");
        query("INSERT INTO t VALUES (1)")
            .execute(&mut *tx)
            .await
            .expect("insert");

        // The worker runs the SAVEPOINT, cannot acknowledge it, and rolls it back itself. The
        // dropped inner transaction must not also roll back the enclosing one.
        poll_once(tx.begin()).await;

        query("INSERT INTO t VALUES (2)")
            .execute(&mut *tx)
            .await
            .expect("insert");
        tx.commit().await.expect("commit");

        assert_eq!(count(conn, "t").await, 2);
        assert!(!conn.is_in_transaction());
    });
}

#[test]
fn a_cancelled_begin_leaves_no_transaction_open() {
    with_conn(async |conn| {
        raw_sql("CREATE TABLE t (x INTEGER)")
            .execute(&mut *conn)
            .await
            .expect("create");

        poll_once(conn.begin()).await;

        query("INSERT INTO t VALUES (1)")
            .execute(&mut *conn)
            .await
            .expect("insert");
        assert!(!conn.is_in_transaction());

        // A later transaction is unaffected, so nothing stray was queued.
        let mut tx = conn.begin().await.expect("begin");
        query("INSERT INTO t VALUES (2)")
            .execute(&mut *tx)
            .await
            .expect("insert");
        tx.commit().await.expect("commit");
        assert_eq!(count(conn, "t").await, 2);
    });
}

#[test]
fn a_rollback_waits_while_the_command_channel_is_full() {
    run(async {
        let options = memory().command_buffer_size(1);
        let mut conn = SqliteConnection::connect_with(&options).await.expect("connect");
        raw_sql("CREATE TABLE t (x INTEGER)")
            .execute(&mut conn)
            .await
            .expect("create");

        let mut tx = conn.begin().await.expect("begin");
        query("INSERT INTO t VALUES (1)")
            .execute(&mut *tx)
            .await
            .expect("insert");

        // Keep the worker busy, then fill its one-command channel, so the dropped transaction
        // cannot queue its rollback.
        poll_once(query(SLOW_QUERY).execute(&mut *tx)).await;
        karmaio::time::sleep(Duration::from_millis(50)).await;
        poll_once(query("SELECT 1").execute(&mut *tx)).await;
        drop(tx);

        assert!(conn.should_flush(), "the rollback should be held back");
        // The next command sends the rollback first.
        assert_eq!(count(&mut conn, "t").await, 0);
        assert!(!conn.should_flush());
        assert!(!conn.is_in_transaction());
        conn.close().await.expect("close");
    });
}

#[test]
fn a_dropped_row_stream_leaves_the_connection_usable() {
    with_conn(async |conn| {
        let mut rows =
            query("WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 1000) SELECT x FROM c")
                .fetch(&mut *conn);
        let first = rows.next().await.expect("row").expect("row");
        assert_eq!(first.get::<i64, _>(0), 1);
        drop(rows);

        let one: i64 = query_scalar("SELECT 1").fetch_one(&mut *conn).await.expect("query");
        assert_eq!(one, 1);

        // So does a cancelled `fetch_one`.
        poll_once(query_scalar::<_, i64>(SLOW_QUERY).fetch_one(&mut *conn)).await;
        let two: i64 = query_scalar("SELECT 2").fetch_one(&mut *conn).await.expect("query");
        assert_eq!(two, 2);
    });
}

#[test]
fn caches_prepared_statements() {
    with_conn(async |conn| {
        for n in 0..3_i64 {
            let got: i64 = query_scalar("SELECT ?")
                .bind(n)
                .fetch_one(&mut *conn)
                .await
                .expect("query");
            assert_eq!(got, n);
        }
        assert_eq!(conn.cached_statements_size(), 1);

        conn.clear_cached_statements().await.expect("clear");
        assert_eq!(conn.cached_statements_size(), 0);

        let statement = conn
            .prepare(samavaya_db::SqlStr::from_static("SELECT 1 AS one, ? AS two"))
            .await
            .expect("prepare");
        use samavaya_db::{Column, Statement};
        let names: Vec<&str> = statement.columns().iter().map(|c| c.name()).collect();
        assert_eq!(names, ["one", "two"]);
    });
}

#[test]
fn file_databases_use_wal_by_default() {
    let db = TempDb::new();
    run(async {
        let mut conn = SqliteConnection::connect_with(&db.options()).await.expect("connect");
        let mode: String = query_scalar("PRAGMA journal_mode")
            .fetch_one(&mut conn)
            .await
            .expect("pragma");
        assert_eq!(mode, "wal");
        raw_sql("CREATE TABLE t (x INTEGER); INSERT INTO t VALUES (1)")
            .execute(&mut conn)
            .await
            .expect("create");
        conn.close().await.expect("close");

        // A read-only connection to a WAL database opens normally.
        let mut reader = SqliteConnection::connect_with(&db.options().read_only(true))
            .await
            .expect("connect read-only");
        assert_eq!(count(&mut reader, "t").await, 1);
        reader.close().await.expect("close");

        // The journal mode can still be chosen.
        let mut conn = SqliteConnection::connect_with(&db.options().journal_mode(SqliteJournalMode::Delete))
            .await
            .expect("connect");
        let mode: String = query_scalar("PRAGMA journal_mode")
            .fetch_one(&mut conn)
            .await
            .expect("pragma");
        assert_eq!(mode, "delete");
        conn.close().await.expect("close");
    });
}

#[test]
fn transactions_take_the_write_lock_when_they_begin() {
    let db = TempDb::new();
    run(async {
        let options = db.options().busy_timeout(Duration::from_millis(100));
        let mut first = SqliteConnection::connect_with(&options).await.expect("connect");
        let mut second = SqliteConnection::connect_with(&options).await.expect("connect");
        raw_sql("CREATE TABLE t (x INTEGER)")
            .execute(&mut first)
            .await
            .expect("create");

        let mut tx = first.begin().await.expect("begin");

        // `BEGIN IMMEDIATE` waits for the write lock, then reports SQLITE_BUSY at once, rather
        // than letting a read-then-write transaction fail halfway through.
        let error = second.begin().await.expect_err("busy");
        let Error::Database(error) = error else {
            panic!("expected a database error, got {error:?}");
        };
        assert_eq!(error.code().as_deref(), Some("5"), "SQLITE_BUSY: {error}");

        // A deferred transaction takes no lock until it writes.
        let mut reader =
            SqliteConnection::connect_with(&options.clone().transaction_mode(SqliteTransactionMode::Deferred))
                .await
                .expect("connect");
        let mut read = reader.begin().await.expect("deferred begin");
        assert_eq!(count(&mut read, "t").await, 0);
        read.rollback().await.expect("rollback");

        query("INSERT INTO t VALUES (1)")
            .execute(&mut *tx)
            .await
            .expect("insert");
        tx.commit().await.expect("commit");

        let mut tx = second.begin().await.expect("begin after commit");
        query("INSERT INTO t VALUES (2)")
            .execute(&mut *tx)
            .await
            .expect("insert");
        tx.commit().await.expect("commit");
        assert_eq!(count(&mut first, "t").await, 2);

        for conn in [first, second, reader] {
            conn.close().await.expect("close");
        }
    });
}

#[test]
fn custom_collations_and_the_raw_handle() {
    run(async {
        let options = memory().collation("reverse", |a: &str, b: &str| b.cmp(a));
        let mut conn = SqliteConnection::connect_with(&options).await.expect("connect");

        let ordered: Vec<String> = query_scalar(
            "SELECT x FROM (SELECT 'a' AS x UNION ALL SELECT 'c' UNION ALL SELECT 'b') ORDER BY x COLLATE reverse",
        )
        .fetch_all(&mut conn)
        .await
        .expect("select");
        assert_eq!(ordered, ["c", "b", "a"]);

        {
            let mut handle = conn.lock_handle().await.expect("lock");
            handle
                .create_collation("length", |a: &str, b: &str| a.len().cmp(&b.len()))
                .expect("collation");
            assert!(handle.last_error().is_none());
        }

        // A cancelled lock gets the state back to the worker.
        poll_once(conn.lock_handle()).await;

        let shortest: String = query_scalar(
            "SELECT x FROM (SELECT 'ccc' AS x UNION ALL SELECT 'a' UNION ALL SELECT 'bb') ORDER BY x COLLATE length LIMIT 1",
        )
        .fetch_one(&mut conn)
        .await
        .expect("select");
        assert_eq!(shortest, "a");
        conn.close().await.expect("close");
    });
}

#[cfg(feature = "sqlite-deserialize")]
#[test]
fn serializes_and_deserializes_databases() {
    run(async {
        let mut source = SqliteConnection::connect_with(&memory()).await.expect("connect");
        raw_sql("PRAGMA journal_mode = MEMORY; CREATE TABLE t (x INTEGER); INSERT INTO t VALUES (7)")
            .execute(&mut source)
            .await
            .expect("create");
        let image = source.serialize(None).await.expect("serialize");
        assert!(!image.is_empty());

        let mut copy = SqliteConnection::connect_with(&memory()).await.expect("connect");
        copy.deserialize(None, image, false).await.expect("deserialize");
        let x: i64 = query_scalar("SELECT x FROM t")
            .fetch_one(&mut copy)
            .await
            .expect("select");
        assert_eq!(x, 7);

        source.close().await.expect("close");
        copy.close().await.expect("close");
    });
}
