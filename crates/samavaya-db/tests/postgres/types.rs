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

#[cfg(feature = "chrono")]
#[test]
fn chrono_values_round_trip() {
    use samavaya_db::types::chrono::{DateTime, NaiveDate, Utc};

    with_conn(async |conn| {
        let date = NaiveDate::from_ymd_opt(2024, 2, 29).expect("date");
        round_trip(conn, "date", date).await;
        round_trip(conn, "timestamp", date.and_hms_micro_opt(13, 14, 15, 16).expect("time")).await;

        let now: DateTime<Utc> = select(conn, "'2024-02-29 13:14:15+05:30'::timestamptz").await;
        assert_eq!(now.to_rfc3339(), "2024-02-29T07:44:15+00:00");
    });
}

#[cfg(feature = "time")]
#[test]
fn time_values_decode() {
    with_conn(async |conn| {
        let date: samavaya_db::types::time::Date = select(conn, "'2024-02-29'::date").await;
        assert_eq!((date.year(), u8::from(date.month()), date.day()), (2024, 2, 29));
        round_trip(conn, "date", date).await;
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
