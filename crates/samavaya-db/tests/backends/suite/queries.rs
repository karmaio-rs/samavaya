//! Binding parameters, fetching rows and decoding values.

use karmaio::stream::Stream;
use samavaya_db::{Column, Error, Row, query, query_as, query_scalar, raw_sql};

use super::DB;
use crate::{Backend, create_numbers, ddl, with_conn};

async fn create_people(conn: &mut <DB as samavaya_db::Database>::Connection) {
    raw_sql(ddl::<DB>(
        "CREATE TABLE people (id {id}, name VARCHAR(100) NOT NULL, age BIGINT)",
    ))
    .execute(&mut *conn)
    .await
    .expect("create");

    for (name, age) in [("ada", Some(36_i64)), ("grace", None), ("linus", Some(21))] {
        let done = query(DB::sql("INSERT INTO people (name, age) VALUES (?, ?)"))
            .bind(name)
            .bind(age)
            .execute(&mut *conn)
            .await
            .expect("insert");
        assert_eq!(DB::rows_affected(&done), 1);
    }
}

#[test]
fn binds_parameters_and_fetches_rows() {
    with_conn::<DB>(async |conn| {
        create_people(conn).await;

        let people: Vec<(i64, String, Option<i64>)> = query_as("SELECT id, name, age FROM people ORDER BY id")
            .fetch_all(&mut *conn)
            .await
            .expect("fetch all");
        assert_eq!(
            people,
            [
                (1, "ada".to_owned(), Some(36)),
                (2, "grace".to_owned(), None),
                (3, "linus".to_owned(), Some(21)),
            ]
        );

        let name: String = query_scalar(DB::sql("SELECT name FROM people WHERE age > ? ORDER BY age"))
            .bind(30_i64)
            .fetch_one(&mut *conn)
            .await
            .expect("fetch one");
        assert_eq!(name, "ada");

        let nobody: Option<String> = query_scalar(DB::sql("SELECT name FROM people WHERE id = ?"))
            .bind(99_i64)
            .fetch_optional(&mut *conn)
            .await
            .expect("fetch optional");
        assert_eq!(nobody, None);

        let mut names = Vec::new();
        let mut rows = query("SELECT name FROM people ORDER BY name DESC").fetch(&mut *conn);
        while let Some(row) = rows.next().await {
            names.push(row.expect("row").get::<String, _>("name"));
        }
        drop(rows);
        assert_eq!(names, ["linus", "grace", "ada"]);

        let done = query(DB::sql("UPDATE people SET age = ? WHERE age IS NOT NULL"))
            .bind(50_i64)
            .execute(&mut *conn)
            .await
            .expect("update");
        assert_eq!(DB::rows_affected(&done), 2);
    });
}

#[test]
fn rows_expose_columns_by_name_and_position() {
    with_conn::<DB>(async |conn| {
        create_people(conn).await;

        let row = query("SELECT id, name, age FROM people WHERE name = 'grace'")
            .fetch_one(&mut *conn)
            .await
            .expect("fetch");
        assert_eq!(row.len(), 3);
        let names: Vec<&str> = row.columns().iter().map(Column::name).collect();
        assert_eq!(names, ["id", "name", "age"]);
        assert_eq!(row.column("age").ordinal(), 2);

        assert_eq!(row.get::<String, _>(1), "grace");
        assert_eq!(row.get::<String, _>("name"), "grace");
        assert_eq!(row.get::<Option<i64>, _>("age"), None);

        let missing = row.try_get::<String, _>("email");
        assert!(
            matches!(missing, Err(Error::ColumnNotFound(ref name)) if name == "email"),
            "{missing:?}"
        );

        let out_of_bounds = row.try_get::<String, _>(3);
        assert!(
            matches!(out_of_bounds, Err(Error::ColumnIndexOutOfBounds { index: 3, len: 3 })),
            "{out_of_bounds:?}"
        );

        let mistyped = row.try_get::<i64, _>("name");
        assert!(matches!(mistyped, Err(Error::ColumnDecode { .. })), "{mistyped:?}");

        let null = row.try_get::<i64, _>("age");
        assert!(matches!(null, Err(Error::ColumnDecode { .. })), "{null:?}");
    });
}

#[test]
fn values_round_trip_through_typed_columns() {
    type Values = (bool, i16, i32, i64, f64, String, Vec<u8>);
    type Nullable = (
        Option<bool>,
        Option<i16>,
        Option<i32>,
        Option<i64>,
        Option<f64>,
        Option<String>,
        Option<Vec<u8>>,
    );

    with_conn::<DB>(async |conn| {
        raw_sql(ddl::<DB>(
            "CREATE TABLE vals (id {id}, flag BOOLEAN, small SMALLINT, medium INTEGER, big BIGINT, \
             ratio DOUBLE PRECISION, label VARCHAR(100), data {blob})",
        ))
        .execute(&mut *conn)
        .await
        .expect("create");

        let rows: [Values; 3] = [
            (
                true,
                i16::MIN,
                i32::MAX,
                i64::MIN,
                1.5e300,
                "héllo wörld 世界 🦀".to_owned(),
                vec![0, 1, 255],
            ),
            (false, i16::MAX, i32::MIN, i64::MAX, -0.25, String::new(), Vec::new()),
            (
                true,
                0,
                0,
                0,
                0.0,
                "it's \"quoted\" \\ and\nmulti-line".to_owned(),
                vec![0; 100],
            ),
        ];
        let insert =
            || DB::sql("INSERT INTO vals (flag, small, medium, big, ratio, label, data) VALUES (?, ?, ?, ?, ?, ?, ?)");
        for row in &rows {
            query(insert())
                .bind(row.0)
                .bind(row.1)
                .bind(row.2)
                .bind(row.3)
                .bind(row.4)
                .bind(row.5.clone())
                .bind(row.6.clone())
                .execute(&mut *conn)
                .await
                .expect("insert");
        }
        query(insert())
            .bind(None::<bool>)
            .bind(None::<i16>)
            .bind(None::<i32>)
            .bind(None::<i64>)
            .bind(None::<f64>)
            .bind(None::<String>)
            .bind(None::<Vec<u8>>)
            .execute(&mut *conn)
            .await
            .expect("insert nulls");

        let select = "SELECT flag, small, medium, big, ratio, label, data FROM vals";
        let got: Vec<Values> = query_as(samavaya_db::AssertSqlSafe(format!(
            "{select} WHERE id <= 3 ORDER BY id"
        )))
        .fetch_all(&mut *conn)
        .await
        .expect("select");
        assert_eq!(got, rows);

        let nulls: Nullable = query_as(samavaya_db::AssertSqlSafe(format!("{select} WHERE id = 4")))
            .fetch_one(&mut *conn)
            .await
            .expect("select nulls");
        assert_eq!(nulls, (None, None, None, None, None, None, None));

        // Values are compared on the server as they were bound.
        let found: i64 = query_scalar(DB::sql("SELECT id FROM vals WHERE label = ? AND data = ?"))
            .bind("héllo wörld 世界 🦀")
            .bind(vec![0_u8, 1, 255])
            .fetch_one(&mut *conn)
            .await
            .expect("lookup");
        assert_eq!(found, 1);
    });
}

#[test]
fn large_values_round_trip() {
    with_conn::<DB>(async |conn| {
        raw_sql(ddl::<DB>("CREATE TABLE blobs (id {id}, body {text}, data {blob})"))
            .execute(&mut *conn)
            .await
            .expect("create");

        let text = "the quick brown fox jumps over the lazy dog ".repeat(100_000);
        let data: Vec<u8> = (0..4_000_000_u32)
            .map(|n| (n.wrapping_mul(2_654_435_761) >> 24) as u8)
            .collect();
        query(DB::sql("INSERT INTO blobs (body, data) VALUES (?, ?)"))
            .bind(text.clone())
            .bind(data.clone())
            .execute(&mut *conn)
            .await
            .expect("insert");

        let (got_text, got_data): (String, Vec<u8>) = query_as("SELECT body, data FROM blobs")
            .fetch_one(&mut *conn)
            .await
            .expect("select");
        assert!(
            got_text == text,
            "text of {} bytes came back as {} bytes",
            text.len(),
            got_text.len()
        );
        assert!(
            got_data == data,
            "blob of {} bytes came back as {} bytes",
            data.len(),
            got_data.len()
        );
    });
}

#[test]
fn streams_many_rows() {
    with_conn::<DB>(async |conn| {
        create_numbers::<DB>(conn, 20_000).await;

        let mut rows = query("SELECT n FROM numbers ORDER BY n").fetch(&mut *conn);
        let (mut seen, mut sum) = (0_i64, 0_i64);
        while let Some(row) = rows.next().await {
            let n: i64 = row.expect("row").get(0);
            seen += 1;
            assert_eq!(n, seen, "rows arrive in order");
            sum += n;
        }
        drop(rows);
        assert_eq!(seen, 20_000);
        assert_eq!(sum, 20_000 * 20_001 / 2);

        let all: Vec<i64> = query_scalar("SELECT n FROM numbers")
            .fetch_all(&mut *conn)
            .await
            .expect("all");
        assert_eq!(all.len(), 20_000);
    });
}
