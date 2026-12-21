//! Named connections, ambient queries and scoped transactions.
//!
//! Each scenario runs against SQLite, and against Postgres and MySQL (or MariaDB) when
//! `SAMAVAYA_POSTGRES_URL` and `SAMAVAYA_MYSQL_URL` are set. Tests share the process-wide registry,
//! so each registers its connections under names of its own and picks them with
//! `db::using_connection` instead of the registry's default.

#![cfg(feature = "_backend")]

use std::cell::RefCell;
use std::future::{pending, poll_fn};
use std::pin::pin;
use std::rc::Rc;
use std::task::Poll;
use std::time::Duration;

use karmaio::stream::Stream;
use samavaya::db::{self, Connection};
use samavaya::driver::any::{AnyKind, AnyPool};
use samavaya::driver::{AssertSqlSafe, Executor, Row, query, raw_sql};
use samavaya::{Error, Result};

fn run<F: Future>(future: F) -> F::Output {
    karmaio::Runtime::new().expect("runtime").block_on(future)
}

/// The databases to run against: `(kind, url)`.
fn targets(test: &str) -> Vec<(&'static str, String)> {
    let mut targets = Vec::new();

    #[cfg(feature = "_sqlite")]
    {
        let path = std::env::temp_dir().join(format!("samavaya-db-{test}-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        targets.push(("sqlite", format!("sqlite://{}?mode=rwc", path.display())));
    }

    #[cfg(feature = "postgres")]
    if let Ok(url) = std::env::var("SAMAVAYA_POSTGRES_URL") {
        targets.push(("postgres", url));
    }

    #[cfg(feature = "mysql")]
    if let Ok(url) = std::env::var("SAMAVAYA_MYSQL_URL") {
        targets.push(("mysql", url));
    }

    let _ = test;
    targets
}

/// Runs `scenario` once per target, with a connection of its own as the default and an empty
/// table named after the test.
fn each_target(test: &str, scenario: impl AsyncFn(Table) -> Result<()>) {
    for (kind, url) in targets(test) {
        let name = format!("{test}-{kind}");
        let table = Table(format!("t_{test}"));

        run(async {
            db::register(&name, AnyPool::connect(&url).await.expect("connect"));
            let conn = db::connection(&name).unwrap();
            raw_sql(AssertSqlSafe(format!(
                "DROP TABLE IF EXISTS {0}; CREATE TABLE {0} (id BIGINT NOT NULL)",
                table.0
            )))
            .execute(&conn)
            .await
            .expect("create table");

            let result = db::using_connection(&name, scenario(table.clone())).await;

            raw_sql(AssertSqlSafe(format!("DROP TABLE {}", table.0)))
                .execute(&conn)
                .await
                .expect("drop table");
            db::unregister(&name).expect("registered").close();

            if let Err(error) = result {
                panic!("{kind}: {error}");
            }
        });
    }
}

#[derive(Clone)]
struct Table(String);

impl Table {
    async fn insert<'c>(
        &self,
        executor: impl Executor<'c, Database = samavaya::driver::any::Any>,
        id: i64,
    ) -> Result<()> {
        query(AssertSqlSafe(format!("INSERT INTO {} (id) VALUES ({id})", self.0)))
            .execute(executor)
            .await?;
        Ok(())
    }

    async fn ids<'c>(&self, executor: impl Executor<'c, Database = samavaya::driver::any::Any>) -> Result<Vec<i64>> {
        let rows = query(AssertSqlSafe(format!("SELECT id FROM {} ORDER BY id", self.0)))
            .fetch_all(executor)
            .await?;
        Ok(rows.iter().map(|row| row.get::<i64, _>(0)).collect())
    }
}

/// The default connection: inside a scenario, the test's own.
fn conn() -> Connection {
    db::default_connection().expect("default connection")
}

/// Polls both futures until both finish.
async fn join<A: Future, B: Future>(a: A, b: B) -> (A::Output, B::Output) {
    let (mut a, mut b) = (pin!(a), pin!(b));
    let (mut a_out, mut b_out) = (None, None);

    poll_fn(|cx| {
        if a_out.is_none()
            && let Poll::Ready(out) = a.as_mut().poll(cx)
        {
            a_out = Some(out);
        }
        if b_out.is_none()
            && let Poll::Ready(out) = b.as_mut().poll(cx)
        {
            b_out = Some(out);
        }
        if a_out.is_some() && b_out.is_some() {
            Poll::Ready((a_out.take().unwrap(), b_out.take().unwrap()))
        } else {
            Poll::Pending
        }
    })
    .await
}

/// Fails the transaction `tx` the way a deadlock would, with an error the database reports as
/// retryable. On SQLite, `other` writes while `tx` holds the write lock, and gives up at once.
async fn fail_retryably(
    tx: &mut db::Transaction<'_>,
    other: &mut samavaya::driver::any::AnyPoolConnection,
) -> Result<()> {
    let kind = conn().kind();
    #[cfg(feature = "postgres")]
    if kind == AnyKind::Postgres {
        raw_sql("DO $$ BEGIN RAISE EXCEPTION 'conflict' USING ERRCODE = '40001'; END $$")
            .execute(&mut *tx)
            .await?;
        return Ok(());
    }
    #[cfg(feature = "mysql")]
    if kind == AnyKind::MySql {
        raw_sql("SIGNAL SQLSTATE '40001' SET MYSQL_ERRNO = 1213, MESSAGE_TEXT = 'deadlock'")
            .execute(&mut *tx)
            .await?;
        return Ok(());
    }
    let _ = (tx, kind);
    raw_sql("INSERT INTO t_retries_busy (id) VALUES (1)")
        .execute(&mut **other)
        .await?;
    Ok(())
}

#[test]
fn transactions_retry_after_retryable_errors() {
    each_target("retries", async |t| {
        // SQLite's failure comes from another connection, which won't wait for the lock.
        let mut other = conn().pool().acquire().await?;
        let busy_table = "t_retries_busy";
        raw_sql(AssertSqlSafe(format!(
            "DROP TABLE IF EXISTS {busy_table}; CREATE TABLE {busy_table} (id BIGINT NOT NULL)"
        )))
        .execute(&mut *other)
        .await?;
        #[cfg(feature = "_sqlite")]
        if conn().kind() == AnyKind::Sqlite {
            raw_sql("PRAGMA busy_timeout = 0").execute(&mut *other).await?;
        }

        // The first attempt fails and rolls back; the second commits.
        let attempts = std::cell::Cell::new(0);
        let committed = Rc::new(RefCell::new(Vec::new()));
        let value = db::transaction_with_attempts(3, async |tx| {
            attempts.set(attempts.get() + 1);
            let attempt = attempts.get();
            t.insert(&mut *tx, attempt).await?;
            tx.after_commit(record_attempt(&committed, attempt));
            if attempt == 1 {
                fail_retryably(tx, &mut other).await?;
            }
            Ok(attempt * 10)
        })
        .await?;
        assert_eq!((value, attempts.get()), (20, 2));
        assert_eq!(t.ids(&conn()).await?, [2]);
        assert_eq!(
            *committed.borrow(),
            [2],
            "the failed attempt's after-commit work is dropped"
        );

        // Out of attempts: the last error.
        attempts.set(0);
        let result: Result<()> = db::transaction_with_attempts(2, async |tx| {
            attempts.set(attempts.get() + 1);
            fail_retryably(tx, &mut other).await
        })
        .await;
        assert!(result.as_ref().is_err_and(Error::is_retryable), "{result:?}");
        assert_eq!(attempts.get(), 2);

        // Other errors return at once.
        attempts.set(0);
        let result: Result<()> = db::transaction_with_attempts(3, async |_| {
            attempts.set(attempts.get() + 1);
            Err(Error::other("stop"))
        })
        .await;
        assert!(result.as_ref().is_err_and(|e| !e.is_retryable()));
        assert_eq!(attempts.get(), 1);

        // Inside a transaction, a savepoint runs once.
        attempts.set(0);
        db::transaction(async |_| {
            let result: Result<()> = conn()
                .transaction_with_attempts(3, async |sp| {
                    attempts.set(attempts.get() + 1);
                    assert_eq!(sp.depth(), 2);
                    fail_retryably(sp, &mut other).await
                })
                .await;
            assert!(result.is_err());
            Ok(())
        })
        .await?;
        assert_eq!(attempts.get(), 1);

        assert!(matches!(
            db::transaction_with_attempts(0, async |_| Ok(())).await,
            Err(Error::InvalidQuery(_))
        ));

        raw_sql(AssertSqlSafe(format!("DROP TABLE {busy_table}")))
            .execute(&mut *other)
            .await?;
        Ok(())
    });
}

fn record_attempt(log: &Rc<RefCell<Vec<i64>>>, attempt: i64) -> impl Future<Output = Result<()>> + 'static {
    let log = log.clone();
    async move {
        log.borrow_mut().push(attempt);
        Ok(())
    }
}

#[test]
fn observers_report_how_transactions_end() {
    use samavaya::db::TransactionOutcome::{Committed, RolledBack};

    each_target("observers", async |t| {
        assert!(db::observe_transaction().is_none());

        // A commit, seen by a task spawned inside the transaction.
        let mut waiter = None;
        let observer = db::transaction(async |tx| {
            let observer = db::observe_transaction().expect("in a transaction");
            assert_eq!(observer.outcome(), None);
            let watching = observer.clone();
            waiter = Some(karmaio::runtime::spawn_local(async move { watching.wait().await }));
            t.insert(&mut *tx, 1).await?;
            Ok(observer)
        })
        .await?;
        assert_eq!(observer.outcome(), Some(Committed));
        assert_eq!(waiter.unwrap().await.expect("waiter"), Committed);

        // An error rolls back.
        let mut observer = None;
        let result: Result<()> = db::transaction(async |_| {
            observer = db::observe_transaction();
            Err(Error::other("stop"))
        })
        .await;
        assert!(result.is_err());
        assert_eq!(observer.unwrap().wait().await, RolledBack);

        // A committed savepoint waits for the transaction around it.
        let mut tx = db::begin().await?;
        let savepoint = tx.begin().await?;
        let observer = savepoint.observe();
        savepoint.commit().await?;
        assert_eq!(observer.outcome(), None);
        tx.commit().await?;
        assert_eq!(observer.outcome(), Some(Committed));

        let mut tx = db::begin().await?;
        let savepoint = tx.begin().await?;
        let observer = savepoint.observe();
        savepoint.commit().await?;
        tx.rollback().await?;
        assert_eq!(observer.outcome(), Some(RolledBack));

        // A savepoint rolled back settles at once; the transaction around it goes on.
        let mut tx = db::begin().await?;
        let outer = tx.observe();
        let savepoint = tx.begin().await?;
        let inner = savepoint.observe();
        savepoint.rollback().await?;
        assert_eq!((inner.outcome(), outer.outcome()), (Some(RolledBack), None));

        // Dropping an open transaction rolls it back.
        drop(tx);
        assert_eq!(outer.outcome(), Some(RolledBack));

        Ok(())
    });
}

#[test]
fn postgres_refuses_to_commit_after_a_failed_statement() {
    each_target("aborted", async |t| {
        #[cfg(feature = "postgres")]
        if conn().kind() == AnyKind::Postgres {
            let fail = async |tx: &mut db::Transaction<'_>| {
                let failed = raw_sql("SELECT * FROM missing_table").execute(&mut *tx).await;
                assert!(failed.is_err());
            };

            // The closure swallows the error: the commit fails, and nothing is kept.
            let ran = Rc::new(RefCell::new(Vec::new()));
            let mut observer = None;
            let result = db::transaction(async |tx| {
                observer = Some(tx.observe());
                t.insert(&mut *tx, 1).await?;
                tx.after_commit(record_attempt(&ran, 1));
                fail(tx).await;
                Ok(())
            })
            .await;
            assert!(matches!(result, Err(Error::TransactionAborted)), "{result:?}");
            assert_eq!(observer.unwrap().outcome(), Some(db::TransactionOutcome::RolledBack));
            assert!(ran.borrow().is_empty(), "after-commit work doesn't run");
            assert_eq!(t.ids(&conn()).await?, [] as [i64; 0]);

            // By hand too, and the connection is usable afterwards.
            let mut tx = db::begin().await?;
            fail(&mut tx).await;
            assert!(matches!(tx.commit().await, Err(Error::TransactionAborted)));
            t.insert(&conn(), 2).await?;

            // A statement that fails in a savepoint leaves the transaction around it whole.
            db::transaction(async |tx| {
                t.insert(&mut *tx, 3).await?;
                let failed: Result<()> = tx
                    .transaction(async |sp| {
                        fail(sp).await;
                        Err(Error::other("undo"))
                    })
                    .await;
                assert!(failed.is_err());
                t.insert(&mut *tx, 4).await
            })
            .await?;
            assert_eq!(t.ids(&conn()).await?, [2, 3, 4]);
        }
        let _ = t;
        Ok(())
    });
}

#[test]
fn ambient_queries_join_the_transaction() {
    each_target("ambient_join", async |t| {
        db::transaction(async |tx| {
            t.insert(&mut *tx, 1).await?;

            // On the transaction's connection: joins it, so it sees the uncommitted row.
            assert_eq!(t.ids(&conn()).await?, [1]);
            t.insert(&conn(), 2).await?;

            // On another connection from the pool: sees nothing yet.
            assert_eq!(t.ids(conn().pool()).await?, [] as [i64; 0]);
            Ok(())
        })
        .await?;

        assert_eq!(t.ids(&conn()).await?, [1, 2]);
        Ok(())
    });
}

#[test]
fn an_error_rolls_the_transaction_back() {
    each_target("error_rollback", async |t| {
        let result: Result<()> = db::transaction(async |tx| {
            t.insert(&mut *tx, 1).await?;
            t.insert(&conn(), 2).await?;
            Err(Error::other("stop"))
        })
        .await;

        assert!(matches!(result, Err(Error::Other(e)) if e.to_string() == "stop"));
        assert_eq!(t.ids(&conn()).await?, [] as [i64; 0]);
        Ok(())
    });
}

#[test]
fn nested_transactions_use_savepoints() {
    each_target("savepoints", async |t| {
        db::transaction(async |tx| {
            assert_eq!(tx.depth(), 1);
            t.insert(&conn(), 1).await?;

            // Ambient: a savepoint inside the open transaction.
            let result: Result<()> = db::transaction(async |sp| {
                assert_eq!(sp.depth(), 2);
                t.insert(&conn(), 2).await?;
                Err(Error::other("undo 2"))
            })
            .await;
            assert!(result.is_err());

            // Explicit, on the handle.
            tx.transaction(async |sp| {
                assert_eq!(sp.depth(), 2);
                t.insert(&mut *sp, 3).await
            })
            .await?;

            assert_eq!(t.ids(&conn()).await?, [1, 3]);
            Ok(())
        })
        .await?;

        assert_eq!(t.ids(&conn()).await?, [1, 3]);
        Ok(())
    });
}

#[test]
fn dropping_a_transaction_rolls_it_back() {
    each_target("drop_rollback", async |t| {
        // Dropped by hand.
        let mut tx = db::begin().await?;
        t.insert(&mut tx, 1).await?;
        drop(tx);

        // Cancelled while its closure runs.
        let cancelled = karmaio::time::timeout(
            Duration::from_millis(50),
            db::transaction(async |tx| {
                t.insert(&mut *tx, 2).await?;
                pending::<()>().await;
                Ok(())
            }),
        )
        .await;
        assert!(cancelled.is_err());

        // A savepoint dropped while its transaction goes on.
        db::transaction(async |tx| {
            t.insert(&mut *tx, 3).await?;
            let mut sp = tx.begin().await?;
            t.insert(&mut sp, 4).await?;
            drop(sp);
            t.insert(&mut *tx, 5).await
        })
        .await?;

        assert_eq!(t.ids(&conn()).await?, [3, 5]);
        Ok(())
    });
}

#[test]
fn manual_transactions_are_joined_only_inside_their_scope() {
    each_target("manual", async |t| {
        let mut tx = db::begin().await?;
        tx.scope(t.insert(&conn(), 1)).await?;

        // Outside the scope, ambient queries use the pool.
        assert_eq!(t.ids(&conn()).await?, [] as [i64; 0]);
        assert_eq!(tx.scope(t.ids(&conn())).await?, [1]);

        tx.commit().await?;
        assert_eq!(t.ids(&conn()).await?, [1]);

        let mut tx = db::begin().await?;
        t.insert(&mut tx, 2).await?;
        tx.rollback().await?;
        assert_eq!(t.ids(&conn()).await?, [1]);
        Ok(())
    });
}

#[test]
fn committing_with_a_savepoint_open_fails() {
    each_target("savepoint_open", async |t| {
        let mut tx = db::begin().await?;
        t.insert(&mut tx, 1).await?;

        // An ambient begin inside the scope is a savepoint that outlives it.
        let savepoint = tx.scope(db::begin()).await?;
        assert_eq!(savepoint.depth(), 2);

        assert!(matches!(tx.commit().await, Err(Error::SavepointOpen)));
        drop(savepoint);
        assert_eq!(t.ids(&conn()).await?, [] as [i64; 0]);

        // A savepoint whose transaction was dropped went with it.
        let mut tx = db::begin().await?;
        let savepoint = tx.scope(db::begin()).await?;
        t.insert(&mut tx, 2).await?;
        drop(tx);
        assert!(matches!(savepoint.commit().await, Err(Error::RolledBack)));

        let mut tx = db::begin().await?;
        let savepoint = tx.scope(db::begin()).await?;
        drop(tx);
        savepoint.rollback().await?;

        assert_eq!(t.ids(&conn()).await?, [] as [i64; 0]);
        Ok(())
    });
}

#[test]
fn an_open_stream_makes_the_transaction_busy() {
    each_target("busy", async |t| {
        db::transaction(async |tx| {
            t.insert(&mut *tx, 1).await?;

            let handle = conn();
            let mut rows = handle.fetch(AssertSqlSafe(format!("SELECT id FROM {}", t.0)));
            assert!(rows.next().await.is_some());

            let error = t.ids(&mut *tx).await.unwrap_err();
            assert!(error.to_string().contains("busy"), "{error}");

            drop(rows);
            assert_eq!(t.ids(&mut *tx).await?, [1]);
            Ok(())
        })
        .await
    });
}

#[test]
fn concurrent_queries_in_a_transaction_take_turns() {
    each_target("take_turns", async |t| {
        db::transaction(async |_| {
            let (a, b) = join(t.insert(&conn(), 1), t.insert(&conn(), 2)).await;
            a?;
            b?;
            let (a, b) = join(t.ids(&conn()), t.ids(&conn())).await;
            assert_eq!(a?, [1, 2]);
            assert_eq!(b?, [1, 2]);
            Ok(())
        })
        .await?;

        assert_eq!(t.ids(&conn()).await?, [1, 2]);
        Ok(())
    });
}

/// Returns after-commit work that appends `entry` to `log`.
fn record(log: &Rc<RefCell<Vec<&'static str>>>, entry: &'static str) -> impl Future<Output = Result<()>> + 'static {
    let log = log.clone();
    async move {
        log.borrow_mut().push(entry);
        Ok(())
    }
}

#[test]
fn after_commit_work_waits_for_the_outermost_commit() {
    each_target("after_commit", async |t| {
        let log = Rc::new(RefCell::new(Vec::new()));

        db::after_commit(record(&log, "now")).await?;
        assert_eq!(*log.borrow(), ["now"]);

        db::transaction(async |tx| {
            db::after_commit(record(&log, "outer")).await?;
            tx.after_commit(record(&log, "handle"));

            db::transaction(async |_| db::after_commit(record(&log, "released")).await).await?;

            let discarded: Result<()> = db::transaction(async |_| {
                db::after_commit(record(&log, "rolled back")).await?;
                Err(Error::other("undo"))
            })
            .await;
            assert!(discarded.is_err());

            t.insert(&mut *tx, 1).await?;
            assert_eq!(*log.borrow(), ["now"]);
            Ok(())
        })
        .await?;
        assert_eq!(*log.borrow(), ["now", "outer", "handle", "released"]);

        let failed: Result<()> = db::transaction(async |_| {
            db::after_commit(record(&log, "rolled back")).await?;
            Err(Error::other("undo"))
        })
        .await;
        assert!(failed.is_err());
        assert_eq!(log.borrow().len(), 4);
        Ok(())
    });
}

#[test]
fn failed_after_commit_work_keeps_the_commit() {
    each_target("after_commit_error", async |t| {
        let log = Rc::new(RefCell::new(Vec::new()));

        let result = db::transaction(async |tx| {
            t.insert(&mut *tx, 1).await?;
            db::after_commit(async { Err(Error::other("mail failed")) }).await?;
            db::after_commit(record(&log, "skipped")).await
        })
        .await;

        assert!(matches!(result, Err(Error::AfterCommit(e)) if e.to_string() == "mail failed"));
        assert!(log.borrow().is_empty());
        assert_eq!(t.ids(&conn()).await?, [1]);
        Ok(())
    });
}

#[test]
fn after_commit_work_runs_outside_the_transaction() {
    each_target("after_commit_scope", async |t| {
        let name = conn().name().to_owned();
        let seen = Rc::new(RefCell::new(None));

        db::transaction(async |tx| {
            t.insert(&mut *tx, 1).await?;
            let seen = seen.clone();
            let t = t.clone();
            db::after_commit(async move {
                // The default connection carries over; the transaction is over.
                let handle = conn();
                *seen.borrow_mut() = Some((handle.name().to_owned(), t.ids(&handle).await?));
                Ok(())
            })
            .await
        })
        .await?;

        assert_eq!(*seen.borrow(), Some((name, vec![1])));
        Ok(())
    });
}

#[test]
fn spawned_tasks_do_not_inherit_the_scope() {
    each_target("spawned", async |_| {
        let log = Rc::new(RefCell::new(Vec::new()));

        db::transaction(async |_| {
            db::after_commit(record(&log, "in scope")).await?;

            // No transaction in the spawned task's scope: the work runs at once.
            let spawned = record(&log, "spawned");
            karmaio::runtime::spawn_local(async move { db::after_commit(spawned).await })
                .await
                .expect("task")?;

            assert_eq!(*log.borrow(), ["spawned"]);
            Ok(())
        })
        .await?;

        assert_eq!(*log.borrow(), ["spawned", "in scope"]);
        Ok(())
    });
}

#[test]
fn captured_scopes_carry_into_spawned_tasks() {
    each_target("captured_scope", async |t| {
        let name = conn().name().to_owned();

        db::transaction(async |tx| {
            t.insert(&mut *tx, 1).await?;

            // With its transactions, the task joins the transaction and sees the uncommitted row.
            let task = t.clone();
            let joined = karmaio::runtime::spawn_local(
                db::Scope::current()
                    .run(async move { Ok::<_, Error>((conn().name().to_owned(), task.ids(&conn()).await?)) }),
            )
            .await
            .expect("task")?;
            assert_eq!(joined, (name.clone(), vec![1]));

            // Without them, it keeps the default connection but runs outside the transaction.
            let outside = karmaio::runtime::spawn_local(
                db::Scope::current()
                    .without_transactions()
                    .run(async { (conn().name().to_owned(), db::observe_transaction().is_some()) }),
            )
            .await
            .expect("task");
            assert_eq!(outside, (name.clone(), false));
            Ok(())
        })
        .await?;

        Ok(())
    });
}

/// A sticky scope opened inside a transaction, and copied without the transaction, must not keep
/// the transaction's connection checked out: here after-commit work needs the pool's only
/// connection.
#[cfg(feature = "_sqlite")]
#[test]
fn scopes_without_transactions_release_the_transaction_connection() {
    let path = std::env::temp_dir().join(format!("samavaya-db-sticky-copy-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let url = format!("sqlite://{}?mode=rwc", path.display());

    run(async {
        let pool = samavaya::driver::any::AnyPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(Duration::from_secs(2))
            .connect(&url)
            .await
            .expect("connect");
        db::register("sticky-copy", pool);

        let ran = Rc::new(RefCell::new(false));
        let result = db::using_connection("sticky-copy", async {
            db::transaction(async |_| {
                db::sticky(async {
                    let ran = ran.clone();
                    db::after_commit(async move {
                        raw_sql("SELECT 1").execute(&conn()).await?;
                        *ran.borrow_mut() = true;
                        Ok(())
                    })
                    .await
                })
                .await
            })
            .await
        })
        .await;

        db::unregister("sticky-copy").expect("registered").close();
        result.expect("after-commit work gets the connection");
        assert!(*ran.borrow());
    });
    let _ = std::fs::remove_file(&path);
}

#[cfg(feature = "_sqlite")]
#[test]
fn using_connection_sets_the_default_for_a_future() {
    run(async {
        db::register("using-a", AnyPool::connect_lazy("sqlite::memory:").unwrap());
        db::register("using-b", AnyPool::connect_lazy("sqlite::memory:").unwrap());

        let names = db::using_connection("using-a", async {
            let outer = conn().name().to_owned();
            let inner = db::using_connection("using-b", async { conn().name().to_owned() }).await;
            (outer, inner, conn().name().to_owned())
        })
        .await;
        assert_eq!(names, ("using-a".into(), "using-b".into(), "using-a".into()));

        let unknown = db::using_connection("using-missing", async { db::default_connection() }).await;
        assert!(matches!(unknown, Err(Error::UnknownConnection(name)) if name == "using-missing"));
        assert!(matches!(
            db::connection("using-missing"),
            Err(Error::UnknownConnection(_))
        ));

        db::unregister("using-a");
        db::unregister("using-b");
    });
}

/// The size of the future `f` returns, without calling it.
fn future_size<'a, A: ?Sized + 'a, F: Future>(_: impl FnOnce(&'a mut A) -> F) -> usize {
    size_of::<F>()
}

/// Query futures hold the driver's futures inline, so a driver future that grows (opening a
/// connection used to add 16 KB to every acquire) grows every query and model future that awaits
/// one, until nested loads overflow a thread's stack in debug builds.
#[test]
fn query_futures_stay_small() {
    fn rows(query: &mut db::Builder) -> impl Future + '_ {
        query.rows()
    }
    fn first(query: &mut db::Builder) -> impl Future + '_ {
        query.first::<(i64,)>()
    }
    fn begin(_: &mut ()) -> impl Future {
        db::begin()
    }

    for (name, size) in [
        ("rows", future_size::<'static, _, _>(rows)),
        ("first", future_size::<'static, _, _>(first)),
        ("begin", future_size::<'static, _, _>(begin)),
    ] {
        assert!(size <= 8 * 1024, "`{name}`'s future is {size} bytes");
    }
}

/// A connection with read replicas: reads use the replicas in turn, writes, locking reads and
/// transactions use the writer, and a sticky scope reads its own writes. Each pool is its own
/// SQLite file whose row names it.
#[cfg(all(feature = "_sqlite", feature = "postgres"))]
#[test]
fn replicas_must_use_the_writers_backend() {
    run(async {
        let writer = AnyPool::connect_lazy("sqlite::memory:").unwrap();
        let replica = AnyPool::connect_lazy("postgres://localhost/samavaya").unwrap();
        let error = db::Pools::new(writer).read(replica).unwrap_err();
        assert!(
            matches!(error, Error::Database(samavaya::driver::Error::Configuration(_))),
            "{error:?}"
        );
    });
}

#[cfg(feature = "_sqlite")]
#[test]
fn reads_use_replicas_and_writes_the_writer() {
    run(async {
        let dir = std::env::temp_dir();
        let open = async |name: &str| -> AnyPool {
            let path = dir.join(format!("samavaya-rw-{name}-{}.db", std::process::id()));
            let _ = std::fs::remove_file(&path);
            let pool = AnyPool::connect(&format!("sqlite://{}?mode=rwc", path.display()))
                .await
                .unwrap();
            let sql = format!("CREATE TABLE rw_items (name TEXT NOT NULL); INSERT INTO rw_items VALUES ('{name}')");
            raw_sql(AssertSqlSafe(sql)).execute(&pool).await.unwrap();
            pool
        };
        let (writer, first, second) = (open("writer").await, open("first").await, open("second").await);
        db::register(
            "rw",
            db::Pools::new(writer.clone())
                .read(first)
                .unwrap()
                .read(second)
                .unwrap(),
        );
        db::register(
            "rw-unsticky",
            db::Pools::new(writer.clone())
                .read(open("unsticky").await)
                .unwrap()
                .sticky(false),
        );

        let result = db::using_connection("rw", async {
            let names = async || db::table("rw_items").order_by("name").pluck::<String>("name").await;
            let name = async || Ok::<_, Error>(names().await?.remove(0));

            // Reads go to the replicas in turn.
            let mut seen = vec![name().await?, name().await?, name().await?];
            seen.sort();
            assert!(
                seen == ["first", "first", "second"] || seen == ["first", "second", "second"],
                "{seen:?}"
            );

            // Raw selects read from a replica, and other raw statements use the writer.
            let raw: Vec<(String,)> = db::query!("SELECT name FROM rw_items").get().await?;
            assert_ne!(raw[0].0, "writer");
            let raw: Vec<(String,)> = db::query!("SELECT name FROM rw_items")
                .use_write_connection()
                .get()
                .await?;
            assert_eq!(raw[0].0, "writer");

            // Forced, locking and transactional reads use the writer.
            let forced = db::table("rw_items")
                .use_write_connection()
                .pluck::<String>("name")
                .await?;
            assert_eq!(forced, ["writer"]);
            let locked = db::table("rw_items").lock_for_update().pluck::<String>("name").await?;
            assert_eq!(locked, ["writer"]);
            let in_transaction = db::transaction(async |_| names().await).await?;
            assert_eq!(in_transaction, ["writer"]);
            assert_eq!(db::read_from_writer(names()).await?, ["writer"]);

            // Writes go to the writer; outside a sticky scope, reads stay on the replicas.
            db::query!("INSERT INTO rw_items (name) VALUES ('written')")
                .execute()
                .await?;
            assert_ne!(name().await?, "writer");
            let written: Vec<(String,)> = query_as_writer().await?;
            assert_eq!(written.len(), 2);

            // In a sticky scope, reads use the writer once the scope has written.
            db::sticky(async {
                assert_ne!(name().await?, "writer");
                db::query!("DELETE FROM rw_items WHERE name = 'written'")
                    .execute()
                    .await?;
                assert_eq!(names().await?, ["writer"]);
                // Another connection hasn't been written to.
                let other = db::table("rw_items")
                    .connection("rw-unsticky")
                    .pluck::<String>("name")
                    .await?;
                assert_eq!(other, ["unsticky"]);
                Ok::<_, Error>(())
            })
            .await?;
            assert_ne!(name().await?, "writer");

            // A connection that isn't sticky keeps reading from its replicas.
            db::sticky(db::using_connection("rw-unsticky", async {
                db::query!("INSERT INTO rw_items (name) VALUES ('more')")
                    .execute()
                    .await?;
                assert_eq!(names().await?, ["unsticky"]);
                db::query!("DELETE FROM rw_items WHERE name = 'more'").execute().await?;
                Ok::<_, Error>(())
            }))
            .await
        })
        .await;
        db::unregister("rw").unwrap().close();
        db::unregister("rw-unsticky").unwrap().close();
        result.unwrap();
    });
}

#[cfg(feature = "_sqlite")]
async fn query_as_writer() -> Result<Vec<(String,)>> {
    db::query!("SELECT name FROM rw_items")
        .use_write_connection()
        .get()
        .await
}

/// A read whose connection the server closes is tried once more on a new connection; a write
/// isn't, nor a read inside a transaction, and their errors report the lost connection.
#[test]
fn reads_survive_a_lost_connection() {
    for (kind, url) in targets("lost") {
        if kind == "sqlite" {
            continue;
        }
        run(async {
            // One connection, so each query reuses it; it's pinged only after a second idle.
            let pool = samavaya::driver::any::AnyPoolOptions::new()
                .max_connections(1)
                .connect(&url)
                .await
                .unwrap();
            let killer = AnyPool::connect(&url).await.unwrap();
            let name = format!("lost-{kind}");
            db::register(&name, pool);

            let result = db::using_connection(&name, async {
                let id = async || -> Result<i64> {
                    let rows: Vec<(i64,)> = if kind == "postgres" {
                        db::query!("SELECT CAST(pg_backend_pid() AS BIGINT)").get().await?
                    } else {
                        db::query!("SELECT CAST(CONNECTION_ID() AS SIGNED)").get().await?
                    };
                    Ok(rows[0].0)
                };
                let kill = async |id: i64| {
                    let sql = if kind == "postgres" {
                        format!("SELECT pg_terminate_backend({id})")
                    } else {
                        format!("KILL {id}")
                    };
                    raw_sql(AssertSqlSafe(sql)).execute(&killer).await.unwrap();
                    // Let the server close it.
                    karmaio::time::sleep(Duration::from_millis(100)).await;
                };

                let first = id().await?;
                kill(first).await;
                let second = id().await?;
                assert_ne!(first, second, "the read ran on a new connection");

                kill(second).await;
                // A statement that isn't a read, which may have run before the connection broke.
                let write = if kind == "postgres" {
                    db::query!("SET application_name = 'samavaya'")
                } else {
                    db::query!("SET @samavaya = 1")
                };
                let error = write.execute().await.unwrap_err();
                assert!(error.is_lost_connection(), "{error}");
                let third = id().await?;

                let error = db::transaction(async |_| {
                    kill(third).await;
                    id().await
                })
                .await
                .unwrap_err();
                assert!(error.is_lost_connection(), "{error}");
                Ok::<_, Error>(())
            })
            .await;
            db::unregister(&name).unwrap().close();
            killer.close();
            if let Err(error) = result {
                panic!("{kind}: {error}");
            }
        });
    }
}
