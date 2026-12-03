//! Transactions and savepoints.

use samavaya_db::{Connection, Error, error::ErrorKind, query, query_scalar, raw_sql};

use super::DB;
use crate::{Backend, count, error_kind, with_conn, with_db};

async fn create_items(conn: &mut <DB as samavaya_db::Database>::Connection) {
    raw_sql("CREATE TABLE items (n BIGINT NOT NULL UNIQUE)")
        .execute(&mut *conn)
        .await
        .expect("create");
}

async fn insert(conn: &mut <DB as samavaya_db::Database>::Connection, n: i64) -> Result<(), Error> {
    query(DB::sql("INSERT INTO items (n) VALUES (?)"))
        .bind(n)
        .execute(conn)
        .await
        .map(drop)
}

async fn items(conn: &mut <DB as samavaya_db::Database>::Connection) -> Vec<i64> {
    query_scalar("SELECT n FROM items ORDER BY n")
        .fetch_all(conn)
        .await
        .expect("items")
}

#[test]
fn commit_keeps_and_rollback_discards() {
    with_conn::<DB>(async |conn| {
        create_items(conn).await;

        let mut tx = conn.begin().await.expect("begin");
        assert!(tx.is_in_transaction());
        insert(&mut tx, 1).await.expect("insert");
        tx.commit().await.expect("commit");
        assert!(!conn.is_in_transaction());

        let mut tx = conn.begin().await.expect("begin");
        insert(&mut tx, 2).await.expect("insert");
        assert_eq!(items(&mut tx).await, [1, 2], "a transaction sees its own writes");
        tx.rollback().await.expect("rollback");

        assert_eq!(items(conn).await, [1]);
        assert!(!conn.is_in_transaction());
    });
}

#[test]
fn a_dropped_transaction_rolls_back() {
    with_conn::<DB>(async |conn| {
        create_items(conn).await;

        let mut tx = conn.begin().await.expect("begin");
        insert(&mut tx, 1).await.expect("insert");
        drop(tx);

        assert_eq!(items(conn).await, Vec::<i64>::new());
        assert!(!conn.is_in_transaction());
        insert(conn, 2).await.expect("insert");
        assert_eq!(items(conn).await, [2]);
    });
}

#[test]
fn nested_transactions_are_savepoints() {
    with_conn::<DB>(async |conn| {
        create_items(conn).await;

        let mut tx = conn.begin().await.expect("begin");
        insert(&mut tx, 1).await.expect("insert");
        {
            let mut inner = tx.begin().await.expect("savepoint");
            insert(&mut inner, 2).await.expect("insert");
            {
                let mut innermost = inner.begin().await.expect("savepoint");
                insert(&mut innermost, 3).await.expect("insert");
                innermost.commit().await.expect("release");
            }
            inner.rollback().await.expect("rollback to savepoint");
        }
        {
            let mut inner = tx.begin().await.expect("savepoint");
            insert(&mut inner, 4).await.expect("insert");
            inner.commit().await.expect("release");
        }
        {
            let mut dropped = tx.begin().await.expect("savepoint");
            insert(&mut dropped, 5).await.expect("insert");
        }
        assert!(
            tx.is_in_transaction(),
            "dropping a savepoint keeps the outer transaction"
        );
        insert(&mut tx, 6).await.expect("insert");
        tx.commit().await.expect("commit");

        assert_eq!(items(conn).await, [1, 4, 6]);
    });
}

#[test]
fn a_savepoint_recovers_from_a_failed_statement() {
    with_conn::<DB>(async |conn| {
        create_items(conn).await;

        let mut tx = conn.begin().await.expect("begin");
        insert(&mut tx, 1).await.expect("insert");
        {
            let mut savepoint = tx.begin().await.expect("savepoint");
            let duplicate = insert(&mut savepoint, 1).await;
            assert_eq!(error_kind(duplicate), ErrorKind::UniqueViolation);
            savepoint.rollback().await.expect("rollback to savepoint");
        }
        insert(&mut tx, 2).await.expect("insert after recovering");
        tx.commit().await.expect("commit");

        assert_eq!(items(conn).await, [1, 2]);
    });
}

#[test]
fn a_failed_transaction_can_be_rolled_back() {
    with_conn::<DB>(async |conn| {
        create_items(conn).await;

        let mut tx = conn.begin().await.expect("begin");
        insert(&mut tx, 1).await.expect("insert");
        let duplicate = insert(&mut tx, 1).await;
        assert_eq!(error_kind(duplicate), ErrorKind::UniqueViolation);
        tx.rollback().await.expect("rollback");

        assert_eq!(items(conn).await, Vec::<i64>::new());
        insert(conn, 1).await.expect("insert");
    });
}

#[test]
fn a_begin_that_fails_reports_its_error() {
    with_conn::<DB>(async |conn| {
        create_items(conn).await;

        let result = conn.begin_with("BEGIN NONSENSE").await.map(drop);
        assert_eq!(error_kind(result), ErrorKind::Other);
        assert!(!conn.is_in_transaction());

        // Nothing is left to roll back: the next statement commits on its own.
        insert(conn, 1).await.expect("insert");
        let tx = conn.begin().await.expect("begin");
        tx.rollback().await.expect("rollback");
        assert_eq!(items(conn).await, [1]);
    });
}

#[test]
fn transaction_closures_commit_on_ok_and_roll_back_on_err() {
    with_conn::<DB>(async |conn| {
        create_items(conn).await;

        let kept: Result<i64, Error> = conn
            .transaction(async |tx| {
                insert(tx, 1).await?;
                Ok(1)
            })
            .await;
        assert_eq!(kept.expect("committed"), 1);

        let abandoned: Result<(), Error> = conn
            .transaction(async |tx| {
                insert(tx, 2).await?;
                Err(Error::Protocol("abandon".to_owned()))
            })
            .await;
        assert!(abandoned.is_err());

        assert_eq!(items(conn).await, [1]);
        assert!(!conn.is_in_transaction());
    });
}

#[test]
fn uncommitted_writes_are_invisible_to_other_connections() {
    with_db::<DB>(async |db| {
        let mut writer = db.connect().await;
        let mut reader = db.connect().await;
        create_items(&mut writer).await;

        let mut tx = writer.begin().await.expect("begin");
        insert(&mut tx, 1).await.expect("insert");
        assert_eq!(count::<DB, _>(&mut reader, "items").await, 0);
        tx.commit().await.expect("commit");
        assert_eq!(count::<DB, _>(&mut reader, "items").await, 1);

        writer.close().await.expect("close");
        reader.close().await.expect("close");
    });
}
