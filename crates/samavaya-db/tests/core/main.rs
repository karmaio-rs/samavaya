//! Exercises the core traits through an in-memory driver.

mod mock;
mod pool;

use std::{future::Future, time::Duration};

use karmaio::stream::Stream;
use samavaya_db::{
    Connection, Error, Executor, Row, SqlStr, Statement, query, query_as, query_scalar, raw_sql, types::Text,
};

use mock::{MockConnection, MockRow, MockValue};

pub(crate) fn run<F: Future>(future: F) -> F::Output {
    karmaio::Runtime::new().expect("runtime").block_on(future)
}

const USERS: &[(i64, &str)] = &[(1, "alice"), (2, "bob")];

#[test]
fn fetch_all_returns_every_row() {
    run(async {
        let mut conn = MockConnection::with_rows(USERS);
        let rows = query("SELECT id, name FROM users")
            .fetch_all(&mut conn)
            .await
            .expect("rows");

        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].get::<String, _>("name"), "bob");
        assert_eq!(rows[0].get::<i64, _>(0), 1);
    });
}

#[test]
fn fetch_streams_rows_in_order() {
    run(async {
        let mut conn = MockConnection::with_rows(USERS);
        let mut stream = query("SELECT id, name FROM users").fetch(&mut conn);

        let mut ids = Vec::new();
        while let Some(row) = stream.next().await {
            ids.push(row.expect("row").get::<i64, _>("id"));
        }
        assert_eq!(ids, [1, 2]);
    });
}

#[test]
fn query_as_decodes_rows_into_tuples() {
    run(async {
        let mut conn = MockConnection::with_rows(USERS);
        let users: Vec<(i64, String)> = query_as("SELECT id, name FROM users")
            .fetch_all(&mut conn)
            .await
            .expect("rows");

        assert_eq!(users, [(1, "alice".to_owned()), (2, "bob".to_owned())]);
    });
}

#[test]
fn query_scalar_decodes_the_first_column() {
    run(async {
        let mut conn = MockConnection::with_rows(USERS);
        let ids: Vec<i64> = query_scalar("SELECT id FROM users")
            .fetch_all(&mut conn)
            .await
            .expect("ids");
        let first: i64 = query_scalar("SELECT id FROM users")
            .fetch_one(&mut conn)
            .await
            .expect("id");

        assert_eq!(ids, [1, 2]);
        assert_eq!(first, 1);
    });
}

#[test]
fn fetch_one_reports_a_missing_row() {
    run(async {
        let mut conn = MockConnection::default();

        let error = query("SELECT id FROM users")
            .fetch_one(&mut conn)
            .await
            .expect_err("no rows");
        assert!(matches!(error, Error::RowNotFound));

        let none: Option<(i64,)> = query_as("SELECT id FROM users")
            .fetch_optional(&mut conn)
            .await
            .expect("query");
        assert!(none.is_none());
    });
}

#[test]
fn bound_values_are_encoded_in_order() {
    run(async {
        let mut conn = MockConnection::default();
        let result = query("INSERT INTO users (id, name, nickname) VALUES ($1, $2, $3)")
            .bind(7_i64)
            .bind("carol")
            .bind(None::<String>)
            .execute(&mut conn)
            .await
            .expect("insert");

        assert_eq!(result.rows_affected, 1);
        let expected = [MockValue::Int(7), MockValue::Text("carol".to_owned()), MockValue::Null];
        assert_eq!(
            conn.log,
            [format!(
                "INSERT INTO users (id, name, nickname) VALUES ($1, $2, $3) {expected:?}"
            )]
        );
    });
}

#[test]
fn raw_sql_runs_without_arguments() {
    run(async {
        let mut conn = MockConnection::default();
        raw_sql("CREATE TABLE users (id INT); CREATE INDEX users_id ON users (id)")
            .execute(&mut conn)
            .await
            .expect("raw sql");

        assert_eq!(
            conn.log,
            ["CREATE TABLE users (id INT); CREATE INDEX users_id ON users (id)"]
        );
    });
}

#[test]
fn decoding_a_mismatched_type_reports_the_column() {
    run(async {
        let mut conn = MockConnection::with_rows(USERS);
        let row = query("SELECT id, name FROM users")
            .fetch_one(&mut conn)
            .await
            .expect("row");

        let error = row.try_get::<i64, _>("name").expect_err("TEXT is not an integer");
        assert!(
            matches!(&error, Error::ColumnDecode { index, .. } if index == "\"name\""),
            "{error:?}"
        );

        let error = row.try_get::<i64, _>("missing").expect_err("no such column");
        assert!(matches!(error, Error::ColumnNotFound(name) if name == "missing"));
    });
}

#[test]
fn try_map_transforms_each_row() {
    run(async {
        let mut conn = MockConnection::with_rows(USERS);
        let names = query("SELECT id, name FROM users")
            .try_map(|row: MockRow| row.try_get::<String, _>("name"))
            .map(|name| name.to_uppercase())
            .fetch_all(&mut conn)
            .await
            .expect("names");

        assert_eq!(names, ["ALICE", "BOB"]);
    });
}

#[test]
fn prepared_statements_can_be_executed() {
    run(async {
        let mut conn = MockConnection::with_rows(USERS);
        let statement = (&mut conn)
            .prepare(SqlStr::from_static("SELECT id, name FROM users"))
            .await
            .expect("prepare");

        assert_eq!(statement.columns().len(), 2);
        let users: Vec<(i64, String)> = statement.query_as().fetch_all(&mut conn).await.expect("rows");
        assert_eq!(users.len(), 2);
        assert_eq!(conn.log[0], "PREPARE SELECT id, name FROM users");
    });
}

#[test]
fn transaction_commits_when_the_callback_succeeds() {
    run(async {
        let mut conn = MockConnection::default();
        let affected = conn
            .transaction(async |tx| {
                query("DELETE FROM users")
                    .execute(&mut **tx)
                    .await
                    .map(|result| result.rows_affected)
            })
            .await
            .expect("transaction");

        assert_eq!(affected, 1);
        assert_eq!(conn.log, ["BEGIN", "DELETE FROM users []", "COMMIT"]);
        assert!(!conn.is_in_transaction());
    });
}

#[test]
fn transaction_rolls_back_when_the_callback_fails() {
    run(async {
        let mut conn = MockConnection::default();
        let result: Result<(), Error> = conn
            .transaction(async |tx| {
                query("DELETE FROM users").execute(&mut **tx).await?;
                Err(Error::Protocol("callback failed".to_owned()))
            })
            .await;

        assert!(matches!(result, Err(Error::Protocol(_))));
        assert_eq!(conn.log, ["BEGIN", "DELETE FROM users []", "ROLLBACK"]);
    });
}

#[test]
fn dropping_an_open_transaction_queues_a_rollback() {
    run(async {
        let mut conn = MockConnection::default();
        let tx = conn.begin().await.expect("begin");
        drop(tx);

        assert!(conn.should_flush());
        assert!(!conn.is_in_transaction());
        conn.flush().await.expect("flush");
        assert_eq!(conn.log, ["BEGIN", "ROLLBACK"]);
    });
}

#[test]
fn nested_transactions_use_savepoints() {
    run(async {
        let mut conn = MockConnection::default();
        let mut tx = conn.begin().await.expect("begin");
        let inner = tx.begin().await.expect("savepoint");
        inner.commit().await.expect("release");
        tx.commit().await.expect("commit");

        assert_eq!(conn.log, ["BEGIN", "SAVEPOINT sp1", "RELEASE sp1", "COMMIT"]);
    });
}

#[test]
fn begin_with_rejects_a_custom_statement_inside_a_transaction() {
    run(async {
        let mut conn = MockConnection::default();
        let mut tx = conn.begin_with("BEGIN IMMEDIATE").await.expect("begin");

        let error = tx
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect_err("already in a transaction");
        assert!(matches!(error, Error::InvalidSavePointStatement));
        tx.rollback().await.expect("rollback");
        assert_eq!(conn.log, ["BEGIN IMMEDIATE", "ROLLBACK"]);
    });
}

#[test]
fn a_failed_begin_leaves_the_enclosing_transaction_open() {
    run(async {
        let mut conn = MockConnection::default();
        let mut tx = conn.begin().await.expect("begin");

        assert!(tx.begin_with("BEGIN IMMEDIATE").await.is_err());
        assert!(
            tx.is_in_transaction(),
            "the failed begin rolled back the outer transaction"
        );
        assert!(!tx.should_flush());

        tx.commit().await.expect("commit");
        assert_eq!(conn.log, ["BEGIN", "COMMIT"]);
    });
}

#[test]
fn a_dropped_begin_queues_a_rollback() {
    run(async {
        let mut conn = MockConnection::default();

        let timed_out = karmaio::time::timeout(Duration::from_millis(10), conn.begin_with("BEGIN SLOW"))
            .await
            .is_err();
        assert!(timed_out, "the slow begin completed");

        // The transaction may have started on the server, so it is rolled back on next use.
        assert!(conn.should_flush());
        conn.flush().await.expect("flush");
        assert_eq!(conn.log, ["BEGIN SLOW", "ROLLBACK"]);
        assert!(!conn.is_in_transaction());
    });
}

#[test]
fn connect_parses_the_url() {
    run(async {
        assert!(MockConnection::connect("mock://localhost").await.is_ok());

        let Err(error) = MockConnection::connect("postgres://localhost").await else {
            panic!("connected with the wrong scheme");
        };
        assert!(matches!(error, Error::Configuration(_)));
    });
}

#[test]
fn text_wraps_and_unwraps_values() {
    let mut text = Text(5_u8);
    *text += 1;
    assert_eq!(text.into_inner(), 6);
}
