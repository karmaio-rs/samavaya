//! The process-wide SQLite pool, shared by threads that each run their own karmaio runtime.

use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use samavaya_db::{
    Error, query, raw_sql,
    sqlite::{SqlitePool, SqlitePoolOptions},
};

use super::{count, memory, run};

/// A pool of one connection to a private in-memory database.
fn single_connection_pool() -> SqlitePool {
    SqlitePoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(5))
        .connect_lazy_with(memory())
}

#[test]
fn idle_connections_are_shared_between_cores() {
    let pool = single_connection_pool();

    // A temporary table exists only on the connection that created it.
    run(async {
        let mut conn = pool.acquire().await.expect("acquire");
        raw_sql("CREATE TEMP TABLE marker (x INTEGER)")
            .execute(&mut *conn)
            .await
            .expect("create");
    });
    assert_eq!(pool.size(), 1);
    assert_eq!(pool.num_idle(), 1);

    // Another thread, with its own runtime, takes the same connection.
    let shared = pool.clone();
    thread::spawn(move || {
        run(async {
            let mut conn = shared.acquire().await.expect("acquire");
            assert_eq!(count(&mut conn, "temp.marker").await, 0);
        });
    })
    .join()
    .expect("thread");

    assert_eq!(pool.size(), 1);
}

#[test]
fn a_release_on_one_core_wakes_a_waiter_on_another() {
    let pool = single_connection_pool();
    let (acquired_tx, acquired_rx) = mpsc::channel();

    let holder = pool.clone();
    let handle = thread::spawn(move || {
        run(async {
            let conn = holder.acquire().await.expect("acquire");
            acquired_tx.send(()).expect("send");
            karmaio::time::sleep(Duration::from_millis(200)).await;
            drop(conn);
        });
    });

    acquired_rx.recv().expect("recv");
    run(async {
        let started = Instant::now();
        let _conn = pool.acquire().await.expect("acquire");
        let waited = started.elapsed();
        assert!(waited >= Duration::from_millis(100), "acquired while held: {waited:?}");
        assert!(waited < Duration::from_secs(2), "woken late: {waited:?}");
    });
    handle.join().expect("thread");
    assert_eq!(pool.size(), 1);
}

#[test]
fn a_dropped_transaction_is_rolled_back_before_reuse() {
    let pool = single_connection_pool();
    run(async {
        raw_sql("CREATE TABLE t (x INTEGER)")
            .execute(&pool)
            .await
            .expect("create");

        let mut tx = pool.begin().await.expect("begin");
        query("INSERT INTO t VALUES (1)")
            .execute(&mut *tx)
            .await
            .expect("insert");
        drop(tx);

        let mut conn = pool.acquire().await.expect("acquire");
        assert_eq!(count(&mut conn, "t").await, 0);
    });
}

#[test]
fn min_connections_counts_the_whole_pool() {
    let pool = SqlitePoolOptions::new()
        .max_connections(4)
        .min_connections(2)
        .connect_lazy_with(memory());
    run(async {
        drop(pool.acquire().await.expect("acquire"));
        // The maintenance task tops the pool up in the background. `size` also counts
        // connections still being opened, so wait until both are idle.
        for _ in 0..50 {
            if pool.num_idle() >= 2 {
                break;
            }
            karmaio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(pool.size(), 2);
        assert_eq!(pool.num_idle(), 2);
    });

    // Another core finds the pool already at its minimum, and opens nothing.
    let shared = pool.clone();
    thread::spawn(move || {
        run(async {
            drop(shared.acquire().await.expect("acquire"));
            karmaio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(shared.size(), 2);
        });
    })
    .join()
    .expect("thread");
}

#[test]
fn closing_the_pool_closes_parked_connections() {
    let pool = single_connection_pool();
    run(async {
        drop(pool.acquire().await.expect("acquire"));
        assert_eq!(pool.num_idle(), 1);

        pool.close();
        assert_eq!(pool.num_idle(), 0);
        assert!(matches!(pool.acquire().await, Err(Error::PoolClosed)));

        // Parked connections are closed by this core's maintenance task.
        for _ in 0..50 {
            if pool.size() == 0 {
                break;
            }
            karmaio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(pool.size(), 0);
    });
}
