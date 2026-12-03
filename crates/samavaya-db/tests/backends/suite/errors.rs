//! Database errors: their kinds, and the connection staying usable after them.

use samavaya_db::{Error, error::ErrorKind, query, query_scalar, raw_sql};

use super::DB;
use crate::{Backend, count, ddl, error_kind, with_conn};

#[test]
fn constraint_violations_report_their_kind() {
    with_conn::<DB>(async |conn| {
        raw_sql(ddl::<DB>(
            "CREATE TABLE parents (id {id}); \
             CREATE TABLE children ( \
                 id {id}, \
                 parent_id BIGINT NOT NULL, \
                 code VARCHAR(20) NOT NULL, \
                 qty INTEGER NOT NULL, \
                 UNIQUE (code), \
                 CHECK (qty > 0), \
                 FOREIGN KEY (parent_id) REFERENCES parents (id) \
             )",
        ))
        .execute(&mut *conn)
        .await
        .expect("create");

        raw_sql("INSERT INTO parents (id) VALUES (1), (2)")
            .execute(&mut *conn)
            .await
            .expect("parents");
        let insert = || DB::sql("INSERT INTO children (parent_id, code, qty) VALUES (?, ?, ?)");
        query(insert())
            .bind(1_i64)
            .bind("a")
            .bind(1_i32)
            .execute(&mut *conn)
            .await
            .expect("child");

        let duplicate = query(insert())
            .bind(1_i64)
            .bind("a")
            .bind(1_i32)
            .execute(&mut *conn)
            .await;
        assert_eq!(error_kind(duplicate), ErrorKind::UniqueViolation);

        let orphan = query(insert())
            .bind(99_i64)
            .bind("b")
            .bind(1_i32)
            .execute(&mut *conn)
            .await;
        assert_eq!(error_kind(orphan), ErrorKind::ForeignKeyViolation);

        let missing = query(insert())
            .bind(1_i64)
            .bind(None::<String>)
            .bind(1_i32)
            .execute(&mut *conn)
            .await;
        assert_eq!(error_kind(missing), ErrorKind::NotNullViolation);

        let negative = query(insert())
            .bind(1_i64)
            .bind("c")
            .bind(0_i32)
            .execute(&mut *conn)
            .await;
        assert_eq!(error_kind(negative), ErrorKind::CheckViolation);

        let referenced = query("DELETE FROM parents WHERE id = 1").execute(&mut *conn).await;
        assert_eq!(error_kind(referenced), ErrorKind::ForeignKeyViolation);

        // Nothing failed half-way, and the connection is still usable.
        assert_eq!(count::<DB, _>(&mut *conn, "children").await, 1);
        let done = query("DELETE FROM parents WHERE id = 2")
            .execute(&mut *conn)
            .await
            .expect("delete");
        assert_eq!(DB::rows_affected(&done), 1);
    });
}

#[test]
fn syntax_errors_leave_the_connection_usable() {
    with_conn::<DB>(async |conn| {
        let prepared = query("SELEC 1").execute(&mut *conn).await;
        assert_eq!(error_kind(prepared), ErrorKind::Other);

        let batch = raw_sql("SELECT 1; SELEC 2").execute(&mut *conn).await;
        assert_eq!(error_kind(batch), ErrorKind::Other);

        let missing_table = query("SELECT * FROM nowhere").fetch_all(&mut *conn).await;
        assert_eq!(error_kind(missing_table), ErrorKind::Other);

        let answer: i64 = query_scalar(DB::sql("SELECT ?"))
            .bind(42_i64)
            .fetch_one(&mut *conn)
            .await
            .expect("query");
        assert_eq!(answer, 42);
    });
}

#[test]
fn fetch_one_without_rows_is_row_not_found() {
    with_conn::<DB>(async |conn| {
        raw_sql("CREATE TABLE vacant (n BIGINT)")
            .execute(&mut *conn)
            .await
            .expect("create");

        let result = query("SELECT n FROM vacant").fetch_one(&mut *conn).await;
        assert!(matches!(result, Err(Error::RowNotFound)), "{result:?}");

        let result = query_scalar::<_, i64>("SELECT n FROM vacant")
            .fetch_one(&mut *conn)
            .await;
        assert!(matches!(result, Err(Error::RowNotFound)), "{result:?}");
    });
}
