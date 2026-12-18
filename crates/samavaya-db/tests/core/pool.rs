//! Pool behaviour, exercised through the in-memory driver.

use std::{
    sync::{Arc, atomic::Ordering},
    thread,
    time::Duration,
};

use karmaio::{runtime::spawn_local, time::sleep};
use samavaya_db::{Acquire, Connection, Error, Pool, PoolOptions, query};

use super::{
    mock::{Mock, MockOptions, MockStats},
    run,
};

fn pool(options: PoolOptions<Mock>) -> (Pool<Mock>, Arc<MockStats>) {
    let connect = MockOptions::default();
    let stats = connect.stats.clone();
    (options.connect_lazy_with(connect), stats)
}

fn options() -> PoolOptions<Mock> {
    PoolOptions::new().acquire_timeout(Duration::from_secs(2))
}

/// Lets queued pool jobs and other local tasks run.
async fn settle() {
    sleep(Duration::from_millis(20)).await;
}

#[test]
fn reuses_the_most_recently_released_connection() {
    run(async {
        let (pool, stats) = pool(options());

        let first = pool.acquire().await.expect("acquire");
        let second = pool.acquire().await.expect("acquire");
        let (first_id, second_id) = (first.id, second.id);
        drop(first);
        drop(second);
        assert_eq!(pool.num_idle(), 2);

        let again = pool.acquire().await.expect("acquire");
        assert_eq!(again.id, second_id, "the warmest connection is reused first");
        assert_ne!(first_id, second_id);
        assert_eq!(stats.opened(), 2);
        assert_eq!(pool.size(), 2);
    });
}

#[test]
fn waiters_are_served_in_order_when_the_pool_is_full() {
    run(async {
        let (pool, _) = pool(options().max_connections(1));
        let held = pool.acquire().await.expect("acquire");

        let order = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut tasks = Vec::new();
        for n in 0..3 {
            let (pool, order) = (pool.clone(), order.clone());
            tasks.push(spawn_local(async move {
                let conn = pool.acquire().await.expect("acquire");
                order.lock().expect("lock").push(n);
                sleep(Duration::from_millis(5)).await;
                drop(conn);
            }));
            // Queue the waiters in a known order.
            settle().await;
        }

        drop(held);
        for task in tasks {
            task.await.expect("task");
        }
        assert_eq!(*order.lock().expect("lock"), [0, 1, 2]);
        assert_eq!(pool.size(), 1);
    });
}

#[test]
fn acquire_times_out_when_no_connection_frees() {
    run(async {
        let (pool, _) = pool(options().max_connections(1).acquire_timeout(Duration::from_millis(50)));
        let _held = pool.acquire().await.expect("acquire");

        let error = pool.acquire().await.expect_err("the pool is full");
        assert!(matches!(error, Error::PoolTimedOut), "{error:?}");
    });
}

#[test]
fn a_cancelled_acquire_hands_its_connection_on() {
    run(async {
        let (pool, _) = pool(options().max_connections(1));
        let held = pool.acquire().await.expect("acquire");

        // This acquire queues first, then is cancelled after the connection is granted to it.
        let cancelled = {
            let pool = pool.clone();
            spawn_local(async move { karmaio::time::timeout(Duration::from_millis(30), pool.acquire()).await })
        };
        settle().await;
        let next = {
            let pool = pool.clone();
            spawn_local(async move { pool.acquire().await.map(|conn| conn.id) })
        };
        settle().await;

        // Granted to the first waiter, which may be cancelled before it runs.
        drop(held);
        let _ = cancelled.await.expect("task");
        let id = next.await.expect("task").expect("the connection was lost");
        assert_eq!(id, 0);
        assert_eq!(pool.size(), 1);
    });
}

#[test]
fn a_dropped_transaction_is_rolled_back_before_reuse() {
    run(async {
        let (pool, _) = pool(options().max_connections(1));

        let mut tx = pool.begin().await.expect("begin");
        query("DELETE FROM users").execute(&mut *tx).await.expect("delete");
        drop(tx);

        // The pool drains the queued rollback before handing the connection out again.
        let conn = pool.acquire().await.expect("acquire");
        assert!(!conn.should_flush());
        assert_eq!(conn.log, ["BEGIN", "DELETE FROM users []", "ROLLBACK"]);
        assert!(!conn.is_in_transaction());
    });
}

#[test]
fn queries_run_directly_on_the_pool() {
    run(async {
        let (pool, stats) = pool(options());

        query("DELETE FROM users").execute(&pool).await.expect("execute");
        let rows = query("SELECT id, name FROM users")
            .fetch_all(&pool)
            .await
            .expect("fetch");
        assert!(rows.is_empty());
        assert_eq!(stats.opened(), 1, "each query reused the same connection");

        // Acquire works generically over pools and connections.
        let mut conn = Acquire::acquire(&pool).await.expect("acquire");
        let tx = (&mut conn).begin().await.expect("begin");
        tx.commit().await.expect("commit");
    });
}

#[test]
fn closing_the_pool_fails_new_acquires() {
    run(async {
        let (pool, stats) = pool(options());
        drop(pool.acquire().await.expect("acquire"));

        pool.close();
        assert!(pool.is_closed());
        let error = pool.acquire().await.expect_err("closed");
        assert!(matches!(error, Error::PoolClosed), "{error:?}");

        settle().await;
        assert_eq!(stats.closed(), 1, "the idle connection was closed");
        assert_eq!(pool.size(), 0);
    });
}

#[test]
fn a_per_core_cap_limits_this_core() {
    run(async {
        let (pool, _) = pool(
            options()
                .max_connections(10)
                .max_connections_per_core(1)
                .acquire_timeout(Duration::from_millis(50)),
        );
        let _held = pool.acquire().await.expect("acquire");

        let error = pool.acquire().await.expect_err("this core is at its cap");
        assert!(matches!(error, Error::PoolTimedOut), "{error:?}");
        assert_eq!(pool.local_size(), 1);
    });
}

#[test]
fn a_failed_ping_replaces_the_connection() {
    run(async {
        let (pool, stats) = pool(options().test_before_acquire_after(Duration::ZERO));
        drop(pool.acquire().await.expect("acquire"));

        stats.fail_pings.store(true, Ordering::SeqCst);
        let conn = pool.acquire().await.expect("acquire");
        assert_eq!(conn.id, 1, "the broken connection was replaced");
        assert_eq!(stats.pings(), 1);
        assert_eq!(pool.size(), 1);
    });
}

#[test]
fn recently_used_connections_are_not_pinged() {
    run(async {
        let (pool, stats) = pool(options());
        drop(pool.acquire().await.expect("acquire"));

        stats.fail_pings.store(true, Ordering::SeqCst);
        let conn = pool.acquire().await.expect("acquire");
        assert_eq!(conn.id, 0, "the connection was reused without a ping");
        assert_eq!(stats.pings(), 0);
    });
}

#[test]
fn hooks_run_around_each_connection() {
    run(async {
        let (pool, _) = pool(
            options()
                .max_connections(1)
                .after_connect(async |conn, _meta| {
                    conn.log.push("after_connect".to_owned());
                    Ok(())
                })
                .before_acquire(async |conn, _meta| {
                    conn.log.push("before_acquire".to_owned());
                    Ok(true)
                })
                .after_release(async |conn, _meta| {
                    conn.log.push("after_release".to_owned());
                    // Keep the connection only the first time.
                    Ok(conn.log.iter().filter(|entry| *entry == "after_release").count() < 2)
                }),
        );

        drop(pool.acquire().await.expect("acquire"));
        let conn = pool.acquire().await.expect("acquire");
        assert_eq!(conn.log, ["after_connect", "after_release", "before_acquire"]);
        assert_eq!(conn.id, 0);

        // The second release rejects the connection, so a new one is opened.
        drop(conn);
        let conn = pool.acquire().await.expect("acquire");
        assert_eq!(conn.id, 1);
    });
}

#[test]
fn idle_connections_past_their_lifetime_are_closed() {
    run(async {
        let (pool, stats) = pool(options().max_lifetime(Duration::from_millis(30)));
        drop(pool.acquire().await.expect("acquire"));

        sleep(Duration::from_millis(60)).await;
        let conn = pool.acquire().await.expect("acquire");
        assert_eq!(conn.id, 1, "the expired connection was not reused");
        settle().await;
        assert_eq!(stats.closed(), 1);
    });
}

#[test]
fn min_connections_are_opened_by_maintenance() {
    run(async {
        let (pool, stats) = pool(options().min_connections(2));
        drop(pool.acquire().await.expect("acquire"));

        settle().await;
        assert_eq!(stats.opened(), 2);
        assert_eq!(pool.num_idle(), 2);
    });
}

#[test]
fn each_runtime_gets_its_own_connections() {
    let (pool, stats) = pool(options());

    run(async {
        drop(pool.acquire().await.expect("acquire"));
        assert_eq!(pool.num_idle(), 1);
    });

    // The first runtime is gone, and its connection with it.
    assert_eq!(pool.size(), 0);

    run(async {
        let conn = pool.acquire().await.expect("acquire");
        assert_eq!(conn.id, 1, "a connection from a dropped runtime was reused");
    });
    assert_eq!(stats.opened(), 2);
}

#[test]
fn a_core_blocked_on_the_global_limit_wakes_when_another_core_closes_one() {
    let (pool, stats) = pool(options().max_connections(1));
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();

    let holder = {
        let pool = pool.clone();
        thread::spawn(move || {
            run(async {
                let conn = pool.acquire().await.expect("acquire");
                held_tx.send(()).expect("signal");
                // Hold the only connection until the other core is waiting, then close it.
                sleep(Duration::from_millis(100)).await;
                conn.close().await.expect("close");
                let _ = done_rx.recv_timeout(Duration::from_secs(2));
            });
        })
    };

    held_rx.recv().expect("held");
    run(async {
        let conn = pool
            .acquire()
            .await
            .expect("woken when the other core closed its connection");
        assert_eq!(conn.id, 1);
    });
    done_tx.send(()).expect("signal");
    holder.join().expect("holder");
    assert_eq!(stats.opened(), 2);
}
