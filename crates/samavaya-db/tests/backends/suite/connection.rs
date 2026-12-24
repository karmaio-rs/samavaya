//! Connecting, closing, statement caching and raw SQL batches.

use samavaya_db::{Connection, Row, query_scalar, raw_sql};

use super::DB;
use crate::{Backend, ddl, with_conn, with_db, with_db_on};

#[test]
fn connects_pings_and_closes() {
    with_db::<DB>(async |db| {
        let mut conn = db.connect().await;
        conn.ping().await.expect("ping");
        conn.close().await.expect("close");

        let conn = db.connect().await;
        conn.close_hard().await.expect("close hard");
    });
}

#[test]
fn prepared_statements_are_cached_and_reused() {
    with_conn::<DB>(async |conn| {
        conn.clear_cached_statements().await.expect("clear");
        assert_eq!(conn.cached_statements_size(), 0);

        for n in 0..3_i64 {
            let got: i64 = query_scalar(DB::sql("SELECT ?"))
                .bind(n)
                .fetch_one(&mut *conn)
                .await
                .expect("query");
            assert_eq!(got, n);
        }
        assert_eq!(conn.cached_statements_size(), 1);

        // A statement that is not persistent is closed after use.
        let got: i64 = query_scalar(DB::sql("SELECT ? AS other"))
            .bind(9_i64)
            .persistent(false)
            .fetch_one(&mut *conn)
            .await
            .expect("query");
        assert_eq!(got, 9);
        assert_eq!(conn.cached_statements_size(), 1);

        conn.clear_cached_statements().await.expect("clear");
        assert_eq!(conn.cached_statements_size(), 0);
    });
}

#[test]
fn raw_sql_runs_every_statement_of_a_batch() {
    with_conn::<DB>(async |conn| {
        raw_sql(ddl::<DB>(
            "CREATE TABLE notes (id {id}, body VARCHAR(20) NOT NULL); \
             INSERT INTO notes (body) VALUES ('a'); \
             INSERT INTO notes (body) VALUES ('b'), ('c')",
        ))
        .execute(&mut *conn)
        .await
        .expect("batch");

        let done = raw_sql("UPDATE notes SET body = 'x' WHERE id = 1; DELETE FROM notes WHERE id = 2")
            .execute(&mut *conn)
            .await
            .expect("batch");
        assert_eq!(DB::rows_affected(&done), 2, "rows affected are summed");

        let rows = raw_sql("SELECT body FROM notes WHERE id = 1; SELECT body FROM notes WHERE id = 3")
            .fetch_all(&mut *conn)
            .await
            .expect("fetch");
        let bodies: Vec<String> = rows.iter().map(|row| row.get(0)).collect();
        assert_eq!(bodies, ["x", "c"]);
    });
}

/// On Linux, sockets receive into buffers from a pool that the whole runtime shares. More of them
/// can have input at once than it has buffers.
#[test]
fn many_connections_share_a_small_receive_buffer_pool() {
    with_db_on::<DB>(karmaio::RuntimeBuilder::new().buffer_pool_size(1), async |db| {
        let mut tasks = Vec::new();
        for id in 0..16_i64 {
            let mut conn = db.connect().await;
            tasks.push(karmaio::runtime::spawn_local(async move {
                for n in 0..50_i64 {
                    let got: i64 = query_scalar(DB::sql("SELECT ?"))
                        .bind(id * 1000 + n)
                        .fetch_one(&mut conn)
                        .await
                        .expect("query");
                    assert_eq!(got, id * 1000 + n);
                }
                conn.close().await.expect("close");
            }));
        }
        for task in tasks {
            task.await.expect("task");
        }
    });
}
