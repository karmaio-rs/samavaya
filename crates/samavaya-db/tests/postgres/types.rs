//! Round trips of Rust values through Postgres types.

use std::fmt::Debug;

use samavaya_db::{
    Decode, Encode, Type,
    postgres::{PgConnection, Postgres},
    query_scalar,
};

use super::with_conn;

/// Binds `value` as `sql_type`, reads it back, and checks it is unchanged.
async fn round_trip<T>(conn: &mut PgConnection, sql_type: &str, value: T)
where
    T: for<'r> Decode<'r, Postgres> + Encode<Postgres> + Type<Postgres> + PartialEq + Debug + Clone,
{
    let sql = samavaya_db::AssertSqlSafe(format!("SELECT $1::{sql_type}"));
    let got: T = query_scalar(sql)
        .bind(value.clone())
        .fetch_one(&mut *conn)
        .await
        .unwrap_or_else(|error| panic!("{sql_type}: {error}"));
    assert_eq!(got, value, "{sql_type}");
}

/// Decodes the result of `expression`, written as SQL.
async fn select<T>(conn: &mut PgConnection, expression: &str) -> T
where
    T: for<'r> Decode<'r, Postgres> + Type<Postgres>,
{
    query_scalar(samavaya_db::AssertSqlSafe(format!("SELECT {expression}")))
        .fetch_one(&mut *conn)
        .await
        .unwrap_or_else(|error| panic!("{expression}: {error}"))
}

#[test]
fn scalars_round_trip() {
    with_conn(async |conn| {
        round_trip(conn, "bool", true).await;
        round_trip(conn, "int2", -12_i16).await;
        round_trip(conn, "int4", i32::MAX).await;
        round_trip(conn, "int8", i64::MIN).await;
        round_trip(conn, "float4", 1.5_f32).await;
        round_trip(conn, "float8", -2.25_f64).await;
        round_trip(conn, "text", "héllo wörld".to_owned()).await;
        round_trip(conn, "bytea", vec![0_u8, 1, 255]).await;
        round_trip(conn, "int4", Some(5_i32)).await;
        round_trip(conn, "int4", None::<i32>).await;
        round_trip(conn, "\"char\"", 7_i8).await;
    });
}

#[test]
fn arrays_round_trip() {
    with_conn(async |conn| {
        round_trip(conn, "int4[]", vec![1_i32, 2, 3]).await;
        round_trip(conn, "text[]", vec!["a".to_owned(), "b c".to_owned()]).await;
        round_trip(conn, "int8[]", Vec::<i64>::new()).await;
        round_trip(conn, "int4[]", vec![Some(1_i32), None]).await;
    });
}

#[test]
fn records_and_intervals_decode() {
    with_conn(async |conn| {
        let (id, name): (i32, String) = select(conn, "ROW(1, 'one')").await;
        assert_eq!((id, name.as_str()), (1, "one"));

        let interval: samavaya_db::postgres::types::PgInterval =
            select(conn, "INTERVAL '1 month 2 days 3 seconds'").await;
        assert_eq!(
            (interval.months, interval.days, interval.microseconds),
            (1, 2, 3_000_000)
        );
    });
}

#[test]
fn custom_types_are_resolved_by_name() {
    with_conn(async |conn| {
        samavaya_db::raw_sql("CREATE TYPE pg_temp.mood AS ENUM ('sad', 'ok', 'happy')")
            .execute(&mut *conn)
            .await
            .expect("create type");

        // An array of a type unknown to the driver is resolved through the catalog.
        let moods: Vec<String> = select(conn, "ARRAY['ok', 'happy']::mood[]::text[]").await;
        assert_eq!(moods, ["ok", "happy"]);

        let mood: String = select(conn, "'happy'::mood::text").await;
        assert_eq!(mood, "happy");
    });
}

#[cfg(feature = "json")]
#[test]
fn json_round_trips() {
    use samavaya_db::types::{Json, JsonValue};

    with_conn(async |conn| {
        round_trip(conn, "jsonb", Json(vec![1, 2, 3])).await;
        round_trip(conn, "json", Json(("a".to_owned(), 1))).await;

        let value: JsonValue = select(conn, "'{\"a\": [1, 2]}'::jsonb").await;
        assert_eq!(value["a"][1], 2);
    });
}

#[cfg(feature = "uuid")]
#[test]
fn uuids_round_trip() {
    with_conn(async |conn| {
        round_trip(conn, "uuid", samavaya_db::types::Uuid::from_u128(0x1234_5678_9abc_def0)).await;
    });
}

#[cfg(feature = "jiff")]
#[test]
fn jiff_values_round_trip() {
    use samavaya_db::postgres::types::{PgInterval, PgTimeTz};
    use samavaya_db::types::jiff::civil::{date, time};
    use samavaya_db::types::jiff::tz::Offset;
    use samavaya_db::types::jiff::{SignedDuration, Span, Timestamp};

    with_conn(async |conn| {
        let day = date(2024, 2, 29);
        round_trip(conn, "date", day).await;
        round_trip(conn, "time", time(13, 14, 15, 16_000)).await;
        round_trip(conn, "timestamp", day.at(13, 14, 15, 16_000)).await;

        let stamp: Timestamp = select(conn, "'2024-02-29 13:14:15+05:30'::timestamptz").await;
        assert_eq!(stamp.to_string(), "2024-02-29T07:44:15Z");
        round_trip(conn, "timestamptz", stamp).await;

        let tz = PgTimeTz {
            time: time(13, 14, 15, 0),
            offset: Offset::from_seconds(5 * 3600 + 1800).expect("offset"),
        };
        round_trip(conn, "timetz", tz).await;

        let span: Span = select(conn, "'1 year 2 months 3 days 04:05:06.5'::interval").await;
        assert_eq!(
            PgInterval::try_from(span).expect("interval"),
            PgInterval {
                months: 14,
                days: 3,
                microseconds: 14_706_500_000,
            }
        );
        let back: Span = query_scalar("SELECT $1::interval")
            .bind(span)
            .fetch_one(&mut *conn)
            .await
            .expect("query");
        assert_eq!(PgInterval::try_from(back).ok(), PgInterval::try_from(span).ok());

        let seconds: i64 = query_scalar("SELECT EXTRACT(EPOCH FROM $1::interval)::bigint")
            .bind(SignedDuration::from_secs(90))
            .fetch_one(&mut *conn)
            .await
            .expect("query");
        assert_eq!(seconds, 90);

        let infinity = query_scalar::<_, samavaya_db::types::jiff::civil::Date>("SELECT 'infinity'::date")
            .fetch_one(&mut *conn)
            .await;
        assert!(infinity.is_err());
    });
}

#[cfg(feature = "rust_decimal")]
#[test]
fn decimals_round_trip() {
    with_conn(async |conn| {
        round_trip(conn, "numeric", samavaya_db::types::Decimal::new(-123_456, 3)).await;
    });
}

#[cfg(feature = "bigdecimal")]
#[test]
fn big_decimals_round_trip() {
    with_conn(async |conn| {
        let value: samavaya_db::types::BigDecimal = "12345678901234567890.0123".parse().expect("decimal");
        round_trip(conn, "numeric", value).await;
    });
}

#[cfg(feature = "ipnet")]
#[test]
fn networks_round_trip() {
    with_conn(async |conn| {
        let network: samavaya_db::types::ipnet::IpNet = "10.1.0.0/16".parse().expect("network");
        round_trip(conn, "cidr", network).await;
    });
}
