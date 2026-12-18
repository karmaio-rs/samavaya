//! Pools, listeners and advisory locks against a real server.

use std::{thread, time::Duration};

use karmaio::{stream::Stream, time::timeout};
use samavaya_db::{
    Connection, Either, Executor,
    postgres::{PgAdvisoryLock, PgListener, PgPool, PgPoolOptions},
    query, query_scalar, raw_sql,
};

use super::{run, url};

fn pool(url: &str) -> PgPool {
    PgPoolOptions::new()
        .max_connections(4)
        .test_before_acquire(false)
        .acquire_timeout(Duration::from_secs(5))
        .connect_lazy(url)
        .expect("pool")
}

async fn backend_pid(executor: impl Executor<'_, Database = samavaya_db::postgres::Postgres>) -> i32 {
    query_scalar("SELECT pg_backend_pid()")
        .fetch_one(executor)
        .await
        .expect("pid")
}

#[test]
fn queries_reuse_a_pooled_connection() {
    let Some(url) = url() else { return };
    run(async {
        let pool = pool(&url);

        let first = backend_pid(&pool).await;
        let second = backend_pid(&pool).await;
        assert_eq!(first, second, "the idle connection was not reused");
        assert_eq!(pool.size(), 1);
    });
}

/// Terminates the backend `pid` and waits until it has exited.
async fn terminate(admin: &PgPool, pid: i32) {
    query("SELECT pg_terminate_backend($1)")
        .bind(pid)
        .execute(admin)
        .await
        .expect("terminate");
    for _ in 0..100 {
        let alive: bool = query_scalar("SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE pid = $1)")
            .bind(pid)
            .fetch_one(admin)
            .await
            .expect("activity");
        if !alive {
            return;
        }
        karmaio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("backend {pid} did not exit");
}

#[test]
fn idle_connections_are_pinged_only_after_the_threshold() {
    let Some(url) = url() else { return };
    run(async {
        let admin = pool(&url);
        let pooled = PgPoolOptions::new()
            .max_connections(1)
            .test_before_acquire_after(Duration::from_millis(200))
            .connect_lazy(&url)
            .expect("pool");

        // Released moments ago: handed out without a ping, so the query meets the dead connection.
        let first = backend_pid(&pooled).await;
        terminate(&admin, first).await;
        assert!(
            query("SELECT 1").execute(&pooled).await.is_err(),
            "a recently released connection was pinged"
        );

        // Idle past the threshold: pinged, found dead and replaced before it is handed out.
        let second = backend_pid(&pooled).await;
        terminate(&admin, second).await;
        karmaio::time::sleep(Duration::from_millis(300)).await;
        let third = backend_pid(&pooled).await;
        assert_ne!(second, third);
    });
}

#[test]
fn a_dropped_transaction_is_rolled_back_before_reuse() {
    let Some(url) = url() else { return };
    run(async {
        let pool = PgPoolOptions::new()
            .max_connections(1)
            // A ping would drain the connection itself, hiding whether the pool did.
            .test_before_acquire(false)
            .connect_lazy(&url)
            .expect("pool");

        let mut tx = pool.begin().await.expect("begin");
        raw_sql("CREATE TEMP TABLE pooled (id int)")
            .execute(&mut *tx)
            .await
            .expect("create");
        drop(tx);

        // The rollback undid the table before the connection was handed out again.
        let mut conn = pool.acquire().await.expect("acquire");
        assert!(!conn.should_flush(), "the connection was handed out dirty");
        let exists: bool = query_scalar("SELECT to_regclass('pg_temp.pooled') IS NOT NULL")
            .fetch_one(&mut *conn)
            .await
            .expect("query");
        assert!(!exists);
    });
}

#[test]
fn a_dropped_row_stream_is_drained_before_reuse() {
    let Some(url) = url() else { return };
    run(async {
        let pool = PgPoolOptions::new()
            .max_connections(1)
            // A ping would drain the connection itself, hiding whether the pool did.
            .test_before_acquire(false)
            .connect_lazy(&url)
            .expect("pool");

        {
            let mut rows = query("SELECT generate_series(1, 100000)").fetch(&pool);
            rows.next().await.expect("a row").expect("row");
        }

        let mut conn = pool.acquire().await.expect("acquire");
        assert!(
            !conn.should_flush(),
            "the connection was handed out with replies pending"
        );
        let one: i32 = query_scalar("SELECT 1").fetch_one(&mut *conn).await.expect("query");
        assert_eq!(one, 1);
    });
}

#[test]
fn copies_through_the_pool() {
    let Some(url) = url() else { return };
    run(async {
        let pool = pool(&url);

        let mut out = Vec::new();
        let mut stream = pool
            .copy_out_raw("COPY (SELECT generate_series(1, 3)) TO STDOUT")
            .await
            .expect("copy out");
        while let Some(chunk) = stream.next().await {
            out.extend_from_slice(&chunk.expect("chunk"));
        }
        assert_eq!(out, b"1\n2\n3\n");
    });
}

#[test]
fn every_worker_thread_gets_its_own_connections() {
    let Some(url) = url() else { return };
    let pool = pool(&url);

    let pids: Vec<(i32, i32)> = (0..3)
        .map(|_| {
            let pool = pool.clone();
            thread::spawn(move || {
                run(async {
                    let first = backend_pid(&pool).await;
                    let second = backend_pid(&pool).await;
                    (first, second)
                })
            })
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|worker| worker.join().expect("worker"))
        .collect();

    for (first, second) in &pids {
        assert_eq!(first, second, "a worker did not reuse its own connection");
    }
    let mut distinct: Vec<i32> = pids.iter().map(|(pid, _)| *pid).collect();
    distinct.sort_unstable();
    distinct.dedup();
    assert_eq!(distinct.len(), 3, "workers shared a connection");
    // Each worker's runtime is gone, and its connection with it.
    assert_eq!(pool.size(), 0);
}

#[test]
fn listeners_receive_notifications() {
    let Some(url) = url() else { return };
    run(async {
        let pool = pool(&url);
        let mut listener = PgListener::connect_with(&pool).await.expect("listener");
        listener.listen("samavaya_events").await.expect("listen");

        query("SELECT pg_notify('samavaya_events', 'first')")
            .execute(&pool)
            .await
            .expect("notify");
        let notification = timeout(Duration::from_secs(5), listener.recv())
            .await
            .expect("a notification")
            .expect("recv");
        assert_eq!(notification.channel(), "samavaya_events");
        assert_eq!(notification.payload(), "first");

        // A notification that arrives while the listener runs a query is kept for it.
        query("SELECT pg_notify('samavaya_events', 'second')")
            .execute(&pool)
            .await
            .expect("notify");
        query("SELECT pg_sleep(0.05)")
            .execute(&mut listener)
            .await
            .expect("query");
        let buffered = listener.next_buffered().expect("buffered notification");
        assert_eq!(buffered.payload(), "second");

        // Dropping the listener unsubscribes its connection before the pool reuses it.
        let pid = backend_pid(&mut listener).await;
        drop(listener);
        // The pool drains the queued `UNLISTEN *` in the background, then the connection is the
        // most recently released one.
        karmaio::time::sleep(Duration::from_millis(100)).await;
        let mut conn = pool.acquire().await.expect("acquire");
        assert_eq!(
            backend_pid(&mut *conn).await,
            pid,
            "expected the listener's connection back"
        );
        let channels: Vec<String> = query_scalar("SELECT pg_listening_channels()")
            .fetch_all(&mut *conn)
            .await
            .expect("query");
        assert!(channels.is_empty(), "still listening on {channels:?}");
    });
}

#[test]
fn advisory_locks_exclude_other_sessions() {
    let Some(url) = url() else { return };
    run(async {
        let pool = pool(&url);
        let lock = PgAdvisoryLock::new("samavaya-test-lock");

        let held = lock
            .acquire(pool.acquire().await.expect("acquire"))
            .await
            .expect("lock");

        let other = pool.acquire().await.expect("acquire");
        let other = match lock.try_acquire(other).await.expect("try lock") {
            Either::Left(_) => panic!("acquired a lock held by another session"),
            Either::Right(conn) => conn,
        };

        // Dropping the guard queues the unlock, which the pool sends before reuse.
        drop(held);
        let conn = pool.acquire().await.expect("acquire");
        assert!(!conn.should_flush());
        drop(conn);

        let guard = match lock.try_acquire(other).await.expect("try lock") {
            Either::Left(guard) => guard,
            Either::Right(_) => panic!("the lock was not released"),
        };
        guard.release_now().await.expect("release");
    });
}
