//! Futures and streams dropped part-way. On a completion runtime a dropped operation may still
//! be in flight, so the connection must recover on its next use.

use std::time::Duration;

use karmaio::{stream::Stream, time::timeout};
use samavaya_db::{Connection, Row, query, query_scalar, raw_sql};

use super::DB;
use crate::{Backend, count, create_numbers, poll_once, with_conn, with_db};

async fn answer(conn: &mut <DB as samavaya_db::Database>::Connection, n: i64) {
    let got: i64 = query_scalar(DB::sql("SELECT ?"))
        .bind(n)
        .fetch_one(conn)
        .await
        .expect("query after cancellation");
    assert_eq!(got, n);
}

#[test]
fn a_dropped_row_stream_is_drained_on_next_use() {
    with_conn::<DB>(async |conn| {
        create_numbers::<DB>(conn, 5_000).await;
        {
            let mut rows = query("SELECT n FROM numbers ORDER BY n").fetch(&mut *conn);
            let first = rows.next().await.expect("a row").expect("row");
            assert_eq!(first.get::<i64, _>(0), 1);
        }
        answer(conn, 7).await;
        assert_eq!(count::<DB, _>(&mut *conn, "numbers").await, 5_000);
    });
}

#[test]
fn a_query_dropped_mid_flight_is_drained_on_next_use() {
    with_conn::<DB>(async |conn| {
        let stalled = timeout(Duration::from_millis(50), query(DB::SLOW_QUERY).execute(&mut *conn)).await;
        assert!(stalled.is_err(), "the query finished before the timeout");
        answer(conn, 7).await;
    });
}

#[test]
fn a_dropped_query_that_fails_does_not_fail_the_next_one() {
    with_conn::<DB>(async |conn| {
        let failed = query(DB::SLOW_FAILING_QUERY).execute(&mut *conn).await;
        assert!(matches!(failed, Err(samavaya_db::Error::Database(_))), "{failed:?}");

        let stalled = timeout(
            Duration::from_millis(50),
            query(DB::SLOW_FAILING_QUERY).execute(&mut *conn),
        )
        .await;
        assert!(stalled.is_err(), "the query failed before the timeout");
        answer(conn, 7).await;
    });
}

#[test]
fn a_query_dropped_at_its_first_poll_leaves_the_connection_usable() {
    with_conn::<DB>(async |conn| {
        poll_once(
            query_scalar::<_, i64>(DB::sql("SELECT ?"))
                .bind(1_i64)
                .fetch_one(&mut *conn),
        )
        .await;
        answer(conn, 2).await;
        poll_once(query("SELECT 1").fetch_all(&mut *conn)).await;
        answer(conn, 3).await;
    });
}

#[test]
fn fetch_one_leaves_the_connection_usable() {
    with_conn::<DB>(async |conn| {
        create_numbers::<DB>(conn, 3_000).await;
        let first: i64 = query_scalar("SELECT n FROM numbers ORDER BY n")
            .fetch_one(&mut *conn)
            .await
            .expect("query");
        assert_eq!(first, 1);
        answer(conn, 7).await;
    });
}

#[test]
fn a_dropped_begin_leaves_no_transaction_open() {
    with_db::<DB>(async |db| {
        let mut conn = db.connect().await;
        let mut other = db.connect().await;
        raw_sql("CREATE TABLE items (n BIGINT)")
            .execute(&mut conn)
            .await
            .expect("create");

        poll_once(conn.begin()).await;

        // Were a transaction still open, this insert would be invisible to the other connection.
        query("INSERT INTO items (n) VALUES (1)")
            .execute(&mut conn)
            .await
            .expect("insert");
        assert!(!conn.is_in_transaction());
        assert_eq!(count::<DB, _>(&mut other, "items").await, 1);

        let tx = conn.begin().await.expect("begin after a dropped begin");
        tx.commit().await.expect("commit");

        conn.close().await.expect("close");
        other.close().await.expect("close");
    });
}

#[test]
fn a_transaction_dropped_mid_query_rolls_back() {
    with_conn::<DB>(async |conn| {
        raw_sql("CREATE TABLE items (n BIGINT)")
            .execute(&mut *conn)
            .await
            .expect("create");
        {
            let mut tx = conn.begin().await.expect("begin");
            query("INSERT INTO items (n) VALUES (1)")
                .execute(&mut *tx)
                .await
                .expect("insert");
            let stalled = timeout(Duration::from_millis(50), query(DB::SLOW_QUERY).execute(&mut *tx)).await;
            assert!(stalled.is_err(), "the query finished before the timeout");
        }
        assert_eq!(count::<DB, _>(&mut *conn, "items").await, 0);
        assert!(!conn.is_in_transaction());
    });
}

#[test]
fn a_stream_dropped_inside_a_transaction_does_not_end_it() {
    with_conn::<DB>(async |conn| {
        create_numbers::<DB>(conn, 3_000).await;
        raw_sql("CREATE TABLE items (n BIGINT)")
            .execute(&mut *conn)
            .await
            .expect("create");

        let mut tx = conn.begin().await.expect("begin");
        query("INSERT INTO items (n) VALUES (1)")
            .execute(&mut *tx)
            .await
            .expect("insert");
        {
            let mut rows = query("SELECT n FROM numbers").fetch(&mut *tx);
            rows.next().await.expect("a row").expect("row");
        }
        query("INSERT INTO items (n) VALUES (2)")
            .execute(&mut *tx)
            .await
            .expect("insert");
        tx.commit().await.expect("commit");

        assert_eq!(count::<DB, _>(&mut *conn, "items").await, 2);
    });
}
