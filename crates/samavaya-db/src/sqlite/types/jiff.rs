//! `DATETIME`, `DATE` and `TIME` as jiff's [`Timestamp`] and civil types, stored as text.
//!
//! Adapted from SQLx's `time` integration (sqlx-sqlite/src/types/time.rs).

use jiff::Timestamp;
use jiff::civil::{Date, DateTime, Time};
use jiff::tz::Offset;

use crate::decode::Decode;
use crate::encode::{Encode, IsNull};
use crate::error::BoxDynError;
use crate::sqlite::arguments::SqliteArgumentsBuffer;
use crate::sqlite::type_info::DataType;
use crate::sqlite::value::ValueRef;
use crate::sqlite::{Sqlite, SqliteTypeInfo, SqliteValueRef};
use crate::types::Type;

impl Type<Sqlite> for Timestamp {
    fn type_info() -> SqliteTypeInfo {
        SqliteTypeInfo(DataType::Datetime)
    }

    fn compatible(ty: &SqliteTypeInfo) -> bool {
        <DateTime as Type<Sqlite>>::compatible(ty)
    }
}

impl Type<Sqlite> for DateTime {
    fn type_info() -> SqliteTypeInfo {
        SqliteTypeInfo(DataType::Datetime)
    }

    fn compatible(ty: &SqliteTypeInfo) -> bool {
        matches!(
            ty.0,
            DataType::Datetime | DataType::Text | DataType::Integer | DataType::Int4
        )
    }
}

impl Type<Sqlite> for Date {
    fn type_info() -> SqliteTypeInfo {
        SqliteTypeInfo(DataType::Date)
    }

    fn compatible(ty: &SqliteTypeInfo) -> bool {
        matches!(ty.0, DataType::Date | DataType::Text)
    }
}

impl Type<Sqlite> for Time {
    fn type_info() -> SqliteTypeInfo {
        SqliteTypeInfo(DataType::Time)
    }

    fn compatible(ty: &SqliteTypeInfo) -> bool {
        matches!(ty.0, DataType::Time | DataType::Text)
    }
}

impl Encode<Sqlite> for Timestamp {
    fn encode_by_ref(&self, buf: &mut SqliteArgumentsBuffer) -> Result<IsNull, BoxDynError> {
        // RFC 3339 in UTC, which SQLite's date functions read.
        let utc = Offset::UTC.to_datetime(*self);
        Encode::<Sqlite>::encode(format!("{}+00:00", utc.strftime("%Y-%m-%dT%H:%M:%S%.f")), buf)
    }
}

impl Encode<Sqlite> for DateTime {
    fn encode_by_ref(&self, buf: &mut SqliteArgumentsBuffer) -> Result<IsNull, BoxDynError> {
        Encode::<Sqlite>::encode(self.strftime("%Y-%m-%d %H:%M:%S%.f").to_string(), buf)
    }
}

impl Encode<Sqlite> for Date {
    fn encode_by_ref(&self, buf: &mut SqliteArgumentsBuffer) -> Result<IsNull, BoxDynError> {
        Encode::<Sqlite>::encode(self.strftime("%Y-%m-%d").to_string(), buf)
    }
}

impl Encode<Sqlite> for Time {
    fn encode_by_ref(&self, buf: &mut SqliteArgumentsBuffer) -> Result<IsNull, BoxDynError> {
        Encode::<Sqlite>::encode(self.strftime("%H:%M:%S%.f").to_string(), buf)
    }
}

impl<'r> Decode<'r, Sqlite> for Timestamp {
    fn decode(value: SqliteValueRef<'r>) -> Result<Self, BoxDynError> {
        match value.type_info().0 {
            DataType::Int4 | DataType::Integer => Ok(Timestamp::from_second(value.int64()?)?),
            _ => timestamp_from_text(value.text_borrowed()?),
        }
    }
}

impl<'r> Decode<'r, Sqlite> for DateTime {
    fn decode(value: SqliteValueRef<'r>) -> Result<Self, BoxDynError> {
        match value.type_info().0 {
            DataType::Int4 | DataType::Integer => Ok(Offset::UTC.to_datetime(Timestamp::from_second(value.int64()?)?)),
            _ => {
                let text = value.text_borrowed()?;
                // A value with an offset reads as its date and time in UTC.
                text.parse()
                    .or_else(|_| timestamp_from_text(text).map(|timestamp| Offset::UTC.to_datetime(timestamp)))
                    .map_err(|_| format!("invalid datetime: {text}").into())
            }
        }
    }
}

impl<'r> Decode<'r, Sqlite> for Date {
    fn decode(value: SqliteValueRef<'r>) -> Result<Self, BoxDynError> {
        Ok(value.text_borrowed()?.parse()?)
    }
}

impl<'r> Decode<'r, Sqlite> for Time {
    fn decode(value: SqliteValueRef<'r>) -> Result<Self, BoxDynError> {
        let text = value.text_borrowed()?;
        text.parse().map_err(|_| format!("invalid time: {text}").into())
    }
}

/// Reads a timestamp with an offset or `Z`, or a date and time without one as UTC.
fn timestamp_from_text(text: &str) -> Result<Timestamp, BoxDynError> {
    text.parse()
        .or_else(|_| {
            text.parse::<DateTime>()
                .and_then(|datetime| Offset::UTC.to_timestamp(datetime))
        })
        .map_err(|_| format!("invalid timestamp: {text}").into())
}

#[cfg(test)]
mod tests {
    use jiff::civil::date;

    use super::*;

    #[test]
    fn test_timestamp_reads_the_forms_sqlite_stores() {
        let expected = Offset::UTC.to_timestamp(date(2024, 2, 29).at(13, 45, 1, 0)).unwrap();
        for text in [
            "2024-02-29T13:45:01+00:00",
            "2024-02-29T13:45:01Z",
            "2024-02-29 13:45:01",
            "2024-02-29 19:15:01+05:30",
        ] {
            assert_eq!(timestamp_from_text(text).unwrap(), expected, "{text}");
        }
    }

    #[test]
    fn test_civil_values_read_short_forms() {
        assert_eq!(
            "2024-02-29 13:45".parse::<DateTime>().unwrap(),
            date(2024, 2, 29).at(13, 45, 0, 0)
        );
        assert_eq!("13:45".parse::<Time>().unwrap(), jiff::civil::time(13, 45, 0, 0));
    }

    #[test]
    fn test_encoding_keeps_the_fraction_only_when_present() {
        assert_eq!(
            date(2024, 2, 29)
                .at(13, 45, 1, 0)
                .strftime("%Y-%m-%d %H:%M:%S%.f")
                .to_string(),
            "2024-02-29 13:45:01"
        );
        assert_eq!(
            date(2024, 2, 29)
                .at(13, 45, 1, 250_000_000)
                .strftime("%Y-%m-%d %H:%M:%S%.f")
                .to_string(),
            "2024-02-29 13:45:01.25"
        );
    }
}
