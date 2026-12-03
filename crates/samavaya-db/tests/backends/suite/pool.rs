//! Pools: reuse, limits, waiting, and cleaning up connections handed back mid-transaction.

use std::time::Duration;

use karmaio::{runtime::spawn_local, time::sleep};
use samavaya_db::{Error, query, raw_sql};

use super::DB;
use crate::{count, with_db};

#[test]
fn idle_connections_are_reused() {
    with_db::<DB>(async |db| {
        let pool = db.pool(4);
        for _ in 0..5 {
            query("SELECT 1").execute(&pool).await.expect("query");
        }
        assert_eq!(pool.size(), 1);
        assert_eq!(pool.num_idle(), 1);
    });
}

#[test]
fn the_pool_never_exceeds_max_connections() {
    with_db::<DB>(async |db| {
        let pool = db
            .pool_options()
            .max_connections(2)
            .acquire_timeout(Duration::from_millis(100))
            .connect_lazy_with(db.options());

        let first = pool.acquire().await.expect("acquire");
        let _second = pool.acquire().await.expect("acquire");
        assert_eq!(pool.size(), 2);

        let third = pool.acquire().await;
        assert!(matches!(third, Err(Error::PoolTimedOut)), "{third:?}");

        drop(first);
        let _third = pool.acquire().await.expect("acquire after a release");
        assert_eq!(pool.size(), 2);
    });
}

#[test]
fn a_release_wakes_a_waiting_acquire() {
    with_db::<DB>(async |db| {
        let pool = db.pool(1);
        let held = pool.acquire().await.expect("acquire");

        let waiter = {
            let pool = pool.clone();
            spawn_local(async move {
                let mut conn = pool.acquire().await.expect("acquire");
                query("SELECT 1").execute(&mut *conn).await.expect("query");
            })
        };
        sleep(Duration::from_millis(50)).await;
        drop(held);

        karmaio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("the waiter was not woken")
            .expect("task");
        assert_eq!(pool.size(), 1);
    });
}

#[test]
fn a_dropped_transaction_is_rolled_back_before_reuse() {
    with_db::<DB>(async |db| {
        let pool = db
            .pool_options()
            .max_connections(1)
            // A ping would clean up the connection itself, hiding whether the pool did.
            .test_before_acquire(false)
            .connect_lazy_with(db.options());
        raw_sql("CREATE TABLE items (n BIGINT)")
            .execute(&pool)
            .await
            .expect("create");

        let mut tx = pool.begin().await.expect("begin");
        query("INSERT INTO items (n) VALUES (1)")
            .execute(&mut *tx)
            .await
            .expect("insert");
        drop(tx);

        assert_eq!(count::<DB, _>(&pool, "items").await, 0);
        assert_eq!(pool.size(), 1);
    });
}

#[test]
fn committed_pool_transactions_are_visible_to_other_connections() {
    with_db::<DB>(async |db| {
        let pool = db.pool(2);
        raw_sql("CREATE TABLE items (n BIGINT)")
            .execute(&pool)
            .await
            .expect("create");

        let mut tx = pool.begin().await.expect("begin");
        query("INSERT INTO items (n) VALUES (1)")
            .execute(&mut *tx)
            .await
            .expect("insert");

        // The transaction holds one connection, so this count runs on the other.
        assert_eq!(count::<DB, _>(&pool, "items").await, 0);
        tx.commit().await.expect("commit");
        assert_eq!(count::<DB, _>(&pool, "items").await, 1);
        assert_eq!(pool.size(), 2);
    });
}

#[test]
fn a_closed_pool_refuses_to_hand_out_connections() {
    with_db::<DB>(async |db| {
        let pool = db.pool(2);
        query("SELECT 1").execute(&pool).await.expect("query");

        pool.close();
        assert!(pool.is_closed());
        let result = pool.acquire().await;
        assert!(matches!(result, Err(Error::PoolClosed)), "{result:?}");
    });
}
