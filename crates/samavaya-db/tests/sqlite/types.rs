//! Round trips of Rust values through SQLite.

use std::fmt::Debug;

use samavaya_db::{
    Decode, Encode, Type, query_scalar,
    sqlite::{Sqlite, SqliteConnection},
};

use super::with_conn;

/// Binds `value`, reads it back, and checks it is unchanged.
async fn round_trip<T>(conn: &mut SqliteConnection, value: T)
where
    T: for<'r> Decode<'r, Sqlite> + Encode<Sqlite> + Type<Sqlite> + PartialEq + Debug + Clone,
{
    let got: T = query_scalar("SELECT ?")
        .bind(value.clone())
        .fetch_one(&mut *conn)
        .await
        .unwrap_or_else(|error| panic!("{value:?}: {error}"));
    assert_eq!(got, value);
}

/// Decodes the result of `expression`, written as SQL.
async fn select<T>(conn: &mut SqliteConnection, expression: &str) -> T
where
    T: for<'r> Decode<'r, Sqlite> + Type<Sqlite>,
{
    query_scalar(samavaya_db::AssertSqlSafe(format!("SELECT {expression}")))
        .fetch_one(&mut *conn)
        .await
        .unwrap_or_else(|error| panic!("{expression}: {error}"))
}

#[test]
fn scalars_round_trip() {
    with_conn(async |conn| {
        round_trip(conn, true).await;
        round_trip(conn, i8::MIN).await;
        round_trip(conn, i16::MAX).await;
        round_trip(conn, i32::MIN).await;
        round_trip(conn, i64::MAX).await;
        round_trip(conn, u8::MAX).await;
        round_trip(conn, u16::MAX).await;
        round_trip(conn, u32::MAX).await;
        round_trip(conn, -2.5_f32).await;
        round_trip(conn, 1.0e300_f64).await;
        round_trip(conn, "héllo wörld".to_owned()).await;
        round_trip(conn, vec![0_u8, 1, 255]).await;
        round_trip(conn, Vec::<u8>::new()).await;
        round_trip(conn, Some(5_i64)).await;
        round_trip(conn, None::<String>).await;

        let text: String = select(conn, "'x' || 'y'").await;
        assert_eq!(text, "xy");
        let flag: bool = select(conn, "1 = 1").await;
        assert!(flag);
    });
}

#[test]
fn out_of_range_integers_fail_to_decode() {
    with_conn(async |conn| {
        let result: Result<i8, _> = query_scalar("SELECT 300").fetch_one(&mut *conn).await;
        assert!(result.is_err(), "300 does not fit in an i8");
    });
}

#[test]
fn text_adapter_round_trips() {
    use samavaya_db::types::Text;

    with_conn(async |conn| {
        let address: std::net::Ipv4Addr = "10.0.0.1".parse().expect("address");
        let got: Text<std::net::Ipv4Addr> = query_scalar("SELECT ?")
            .bind(Text(address))
            .fetch_one(&mut *conn)
            .await
            .expect("query");
        assert_eq!(got.0, address);
    });
}

#[cfg(feature = "json")]
#[test]
fn json_round_trips() {
    use samavaya_db::types::{Json, JsonValue};

    with_conn(async |conn| {
        let value: JsonValue = select(conn, "json_object('a', json_array(1, 2))").await;
        assert_eq!(value["a"][1], 2);

        let got: Json<Vec<i32>> = query_scalar("SELECT ?")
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
        round_trip(conn, samavaya_db::types::Uuid::from_u128(0x1234_5678_9abc_def0)).await;
    });
}

#[cfg(feature = "chrono")]
#[test]
fn chrono_values_round_trip() {
    use samavaya_db::types::chrono::{DateTime, NaiveDate, NaiveTime, Utc};

    with_conn(async |conn| {
        let date = NaiveDate::from_ymd_opt(2024, 2, 29).expect("date");
        round_trip(conn, date).await;
        round_trip(conn, date.and_hms_micro_opt(13, 14, 15, 16).expect("time")).await;
        round_trip(conn, NaiveTime::from_hms_opt(23, 59, 1).expect("time")).await;

        let stamp: DateTime<Utc> = select(conn, "'2024-02-29 13:14:15'").await;
        assert_eq!(stamp.to_rfc3339(), "2024-02-29T13:14:15+00:00");
        round_trip(conn, stamp).await;
    });
}

#[cfg(feature = "time")]
#[test]
fn time_values_round_trip() {
    use samavaya_db::types::time::{Date, OffsetDateTime, PrimitiveDateTime, Time};

    with_conn(async |conn| {
        let date = Date::from_ordinal_date(2024, 60).expect("date");
        round_trip(conn, date).await;
        let time = Time::from_hms_micro(13, 14, 15, 16).expect("time");
        round_trip(conn, time).await;
        round_trip(conn, PrimitiveDateTime::new(date, time)).await;
        round_trip(conn, PrimitiveDateTime::new(date, time).assume_utc()).await;

        let stamp: OffsetDateTime = select(conn, "'2024-02-29T13:14:15+02:00'").await;
        assert_eq!(stamp.offset().whole_hours(), 2);
    });
}
