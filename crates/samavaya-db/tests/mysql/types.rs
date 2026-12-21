//! Round trips of Rust values through MySQL types.

use std::fmt::Debug;

use samavaya_db::{
    Decode, Encode, Type,
    mysql::{MySql, MySqlConnection},
    query_scalar,
};

use super::with_conn;

/// Binds `value`, casts it to `sql_type` on the server, reads it back, and checks it is unchanged.
async fn round_trip<T>(conn: &mut MySqlConnection, sql_type: &str, value: T)
where
    T: for<'r> Decode<'r, MySql> + Encode<MySql> + Type<MySql> + PartialEq + Debug + Clone,
{
    let sql = samavaya_db::AssertSqlSafe(format!("SELECT CAST(? AS {sql_type})"));
    let got: T = query_scalar(sql)
        .bind(value.clone())
        .fetch_one(&mut *conn)
        .await
        .unwrap_or_else(|error| panic!("{sql_type}: {error}"));
    assert_eq!(got, value, "{sql_type}");
}

/// Decodes the result of `expression`, written as SQL.
async fn select<T>(conn: &mut MySqlConnection, expression: &str) -> T
where
    T: for<'r> Decode<'r, MySql> + Type<MySql>,
{
    query_scalar(samavaya_db::AssertSqlSafe(format!("SELECT {expression}")))
        .fetch_one(&mut *conn)
        .await
        .unwrap_or_else(|error| panic!("{expression}: {error}"))
}

#[test]
fn scalars_round_trip() {
    with_conn(async |conn| {
        round_trip(conn, "SIGNED", i64::MIN).await;
        round_trip(conn, "UNSIGNED", u64::MAX).await;
        round_trip(conn, "DOUBLE", -2.25_f64).await;
        round_trip(conn, "CHAR", "héllo wörld".to_owned()).await;
        round_trip(conn, "BINARY", vec![0_u8, 1, 255]).await;
        round_trip(conn, "SIGNED", Some(5_i64)).await;
        round_trip(conn, "SIGNED", None::<i64>).await;

        let flag: bool = select(conn, "TRUE").await;
        assert!(flag);
        let small: i8 = select(conn, "CAST(-12 AS SIGNED)").await;
        assert_eq!(small, -12);
    });
}

#[test]
fn unsigned_columns_decode_into_signed_types() {
    with_conn(async |conn| {
        let big: i64 = select(conn, "CAST(9007199254740993 AS UNSIGNED)").await;
        assert_eq!(big, 9_007_199_254_740_993);
        let small: i16 = select(conn, "CAST(200 AS UNSIGNED)").await;
        assert_eq!(small, 200);

        // A value past the signed type's range is an error, not a wrapped number.
        let too_big = query_scalar::<MySql, i64>(samavaya_db::AssertSqlSafe(format!(
            "SELECT CAST({} AS UNSIGNED)",
            u64::MAX
        )))
        .fetch_one(&mut *conn)
        .await;
        assert!(too_big.is_err(), "{too_big:?}");
        let too_small = query_scalar::<MySql, i8>("SELECT CAST(200 AS UNSIGNED)")
            .fetch_one(&mut *conn)
            .await;
        assert!(too_small.is_err(), "{too_small:?}");
    });
}

#[test]
fn text_protocol_values_decode() {
    with_conn(async |conn| {
        // `raw_sql` uses the text protocol, so every value arrives as text.
        let row = samavaya_db::raw_sql("SELECT 12 AS n, 'text' AS s, NULL AS missing")
            .fetch_one(&mut *conn)
            .await
            .expect("row");
        use samavaya_db::Row;
        assert_eq!(row.get::<i64, _>("n"), 12);
        assert_eq!(row.get::<String, _>("s"), "text");
        assert_eq!(row.get::<Option<String>, _>("missing"), None);
    });
}

#[cfg(feature = "json")]
#[test]
fn json_round_trips() {
    use samavaya_db::types::{Json, JsonValue};

    with_conn(async |conn| {
        let value: JsonValue = select(conn, "JSON_OBJECT('a', JSON_ARRAY(1, 2))").await;
        assert_eq!(value["a"][1], 2);

        // MySQL returns a JSON column; MariaDB, where JSON is an alias of LONGTEXT, a text one.
        let got: Json<Vec<i32>> = query_scalar("SELECT JSON_EXTRACT(?, '$')")
            .bind(Json(vec![1, 2, 3]))
            .fetch_one(&mut *conn)
            .await
            .expect("query");
        assert_eq!(got.0, [1, 2, 3]);
    });
}

#[cfg(feature = "uuid")]
#[test]
fn uuids_round_trip() {
    with_conn(async |conn| {
        let uuid = samavaya_db::types::Uuid::from_u128(0x1234_5678_9abc_def0);
        let got: samavaya_db::types::Uuid = query_scalar("SELECT ?")
            .bind(uuid)
            .fetch_one(&mut *conn)
            .await
            .expect("query");
        assert_eq!(got, uuid);
    });
}

#[cfg(feature = "jiff")]
#[test]
fn jiff_values_round_trip() {
    use samavaya_db::types::jiff::civil::{date, time};
    use samavaya_db::types::jiff::{SignedDuration, Timestamp};

    with_conn(async |conn| {
        let day = date(2024, 2, 29);
        round_trip(conn, "DATE", day).await;
        round_trip(conn, "TIME(6)", time(13, 14, 15, 16_000)).await;
        round_trip(conn, "DATETIME(6)", day.at(13, 14, 15, 16_000)).await;

        let stamp: Timestamp = select(conn, "TIMESTAMP('2024-02-29 13:14:15')").await;
        assert_eq!(stamp.to_string(), "2024-02-29T13:14:15Z");

        // `TIME` holds signed intervals too.
        let interval: SignedDuration = select(conn, "CAST('-01:02:03.5' AS TIME(1))").await;
        assert_eq!(interval, -SignedDuration::from_millis(3_723_500));
        round_trip(conn, "TIME(6)", SignedDuration::from_secs(-90)).await;
    });
}

#[cfg(feature = "rust_decimal")]
#[test]
fn decimals_round_trip() {
    with_conn(async |conn| {
        round_trip(conn, "DECIMAL(12, 3)", samavaya_db::types::Decimal::new(-123_456, 3)).await;
    });
}

#[cfg(feature = "bigdecimal")]
#[test]
fn big_decimals_round_trip() {
    with_conn(async |conn| {
        let value: samavaya_db::types::BigDecimal = "12345678901234567890.0123".parse().expect("decimal");
        round_trip(conn, "DECIMAL(30, 4)", value).await;
    });
}
