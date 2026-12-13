//! `DATE`, `TIME`, `TIMESTAMP` and `TIMESTAMPTZ` as jiff's civil types and [`Timestamp`].
//!
//! Adapted from SQLx's `time` integration (sqlx-postgres/src/types/time).

use std::mem;

use jiff::civil::{Date, DateTime, Time, date};
use jiff::{SignedDuration, Timestamp};

use crate::decode::Decode;
use crate::encode::{Encode, IsNull};
use crate::postgres::error::BoxDynError;
use crate::postgres::types::Type;
use crate::postgres::{PgArgumentBuffer, PgHasArrayType, PgTypeInfo, PgValueFormat, PgValueRef, Postgres};

/// Postgres counts dates and timestamps from 2000-01-01.
const PG_EPOCH: Date = date(2000, 1, 1);

/// The Unix time of [`PG_EPOCH`], in microseconds.
const PG_EPOCH_UNIX_MICROS: i64 = 946_684_800_000_000;

/// The microseconds since midnight of `time`.
pub(super) fn micros_since_midnight(time: Time) -> i64 {
    time.duration_since(Time::midnight()).as_micros() as i64
}

/// The time `us` microseconds after midnight, rejecting Postgres's `24:00:00`, which would
/// otherwise wrap around to midnight.
pub(super) fn time_from_micros(us: i64) -> Result<Time, BoxDynError> {
    if !(0..86_400_000_000).contains(&us) {
        return Err(format!("Postgres TIME out of range for Time: {us} microseconds from midnight").into());
    }
    Ok(Time::midnight().checked_add(SignedDuration::from_micros(us))?)
}

impl Type<Postgres> for Date {
    fn type_info() -> PgTypeInfo {
        PgTypeInfo::DATE
    }
}

impl PgHasArrayType for Date {
    fn array_type_info() -> PgTypeInfo {
        PgTypeInfo::DATE_ARRAY
    }
}

impl Encode<Postgres> for Date {
    fn encode_by_ref(&self, buf: &mut PgArgumentBuffer) -> Result<IsNull, BoxDynError> {
        // DATE is encoded as the days since the epoch. jiff's dates span years -9999 to 9999,
        // so the count always fits.
        let days = (self.duration_since(PG_EPOCH).as_secs() / 86_400) as i32;
        Encode::<Postgres>::encode(days, buf)
    }

    fn size_hint(&self) -> usize {
        mem::size_of::<i32>()
    }
}

impl<'r> Decode<'r, Postgres> for Date {
    fn decode(value: PgValueRef<'r>) -> Result<Self, BoxDynError> {
        Ok(match value.format() {
            PgValueFormat::Binary => {
                let days: i32 = Decode::<Postgres>::decode(value)?;

                // `infinity`, `-infinity` and years beyond 9999 don't fit in `Date`
                PG_EPOCH
                    .checked_add(SignedDuration::from_hours(i64::from(days) * 24))
                    .map_err(|_| format!("Postgres DATE out of range for Date: {days} days from 2000-01-01"))?
            }

            PgValueFormat::Text => value.as_str()?.parse()?,
        })
    }
}

impl Type<Postgres> for Time {
    fn type_info() -> PgTypeInfo {
        PgTypeInfo::TIME
    }
}

impl PgHasArrayType for Time {
    fn array_type_info() -> PgTypeInfo {
        PgTypeInfo::TIME_ARRAY
    }
}

impl Encode<Postgres> for Time {
    fn encode_by_ref(&self, buf: &mut PgArgumentBuffer) -> Result<IsNull, BoxDynError> {
        // TIME is encoded as the microseconds since midnight.
        Encode::<Postgres>::encode(micros_since_midnight(*self), buf)
    }

    fn size_hint(&self) -> usize {
        mem::size_of::<i64>()
    }
}

impl<'r> Decode<'r, Postgres> for Time {
    fn decode(value: PgValueRef<'r>) -> Result<Self, BoxDynError> {
        Ok(match value.format() {
            PgValueFormat::Binary => time_from_micros(Decode::<Postgres>::decode(value)?)?,
            PgValueFormat::Text => value.as_str()?.parse()?,
        })
    }
}

impl Type<Postgres> for DateTime {
    fn type_info() -> PgTypeInfo {
        PgTypeInfo::TIMESTAMP
    }
}

impl PgHasArrayType for DateTime {
    fn array_type_info() -> PgTypeInfo {
        PgTypeInfo::TIMESTAMP_ARRAY
    }
}

impl Encode<Postgres> for DateTime {
    fn encode_by_ref(&self, buf: &mut PgArgumentBuffer) -> Result<IsNull, BoxDynError> {
        // TIMESTAMP is encoded as the microseconds since the epoch; finer precision is dropped.
        // jiff's years -9999 to 9999 always fit.
        let micros = self.duration_since(PG_EPOCH.at(0, 0, 0, 0)).as_micros() as i64;
        Encode::<Postgres>::encode(micros, buf)
    }

    fn size_hint(&self) -> usize {
        mem::size_of::<i64>()
    }
}

impl<'r> Decode<'r, Postgres> for DateTime {
    fn decode(value: PgValueRef<'r>) -> Result<Self, BoxDynError> {
        Ok(match value.format() {
            PgValueFormat::Binary => {
                let us: i64 = Decode::<Postgres>::decode(value)?;

                // `infinity`, `-infinity` and years beyond 9999 don't fit in `DateTime`
                PG_EPOCH
                    .at(0, 0, 0, 0)
                    .checked_add(SignedDuration::from_micros(us))
                    .map_err(|_| {
                        format!("Postgres TIMESTAMP out of range for DateTime: {us} microseconds from 2000-01-01")
                    })?
            }

            PgValueFormat::Text => value.as_str()?.parse()?,
        })
    }
}

impl Type<Postgres> for Timestamp {
    fn type_info() -> PgTypeInfo {
        PgTypeInfo::TIMESTAMPTZ
    }
}

impl PgHasArrayType for Timestamp {
    fn array_type_info() -> PgTypeInfo {
        PgTypeInfo::TIMESTAMPTZ_ARRAY
    }
}

impl Encode<Postgres> for Timestamp {
    fn encode_by_ref(&self, buf: &mut PgArgumentBuffer) -> Result<IsNull, BoxDynError> {
        // TIMESTAMPTZ is encoded as the microseconds since the epoch, in UTC.
        Encode::<Postgres>::encode(self.as_microsecond() - PG_EPOCH_UNIX_MICROS, buf)
    }

    fn size_hint(&self) -> usize {
        mem::size_of::<i64>()
    }
}

impl<'r> Decode<'r, Postgres> for Timestamp {
    fn decode(value: PgValueRef<'r>) -> Result<Self, BoxDynError> {
        Ok(match value.format() {
            PgValueFormat::Binary => {
                let us: i64 = Decode::<Postgres>::decode(value)?;
                us.checked_add(PG_EPOCH_UNIX_MICROS)
                    .and_then(|unix| Timestamp::from_microsecond(unix).ok())
                    .ok_or_else(|| {
                        format!("Postgres TIMESTAMPTZ out of range for Timestamp: {us} microseconds from 2000-01-01")
                    })?
            }

            // Postgres writes the session's offset as `+HH`, or `+HH:MM` for a partial hour.
            PgValueFormat::Text => value.as_str()?.parse()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_epoch_constant_matches_the_date() {
        let epoch = jiff::tz::Offset::UTC.to_timestamp(PG_EPOCH.at(0, 0, 0, 0)).unwrap();
        assert_eq!(epoch.as_microsecond(), PG_EPOCH_UNIX_MICROS);
    }

    #[test]
    fn test_text_formats_postgres_writes_parse() {
        assert_eq!("2024-02-29".parse::<Date>().unwrap(), date(2024, 2, 29));
        assert_eq!(
            "13:45:01.5".parse::<Time>().unwrap(),
            jiff::civil::time(13, 45, 1, 500_000_000)
        );
        assert_eq!(
            "2024-02-29 13:45:01".parse::<DateTime>().unwrap(),
            date(2024, 2, 29).at(13, 45, 1, 0)
        );
        let expected = "2024-02-29T13:45:01.25Z".parse::<Timestamp>().unwrap();
        assert_eq!("2024-02-29 13:45:01.25+00".parse::<Timestamp>().unwrap(), expected);
        assert_eq!("2024-02-29 19:15:01.25+05:30".parse::<Timestamp>().unwrap(), expected);
    }

    #[test]
    fn test_time_rejects_twenty_four_hundred() {
        assert!(time_from_micros(86_400_000_000).is_err());
        assert!(time_from_micros(-1).is_err());
        assert_eq!(time_from_micros(1).unwrap(), jiff::civil::time(0, 0, 0, 1_000));
    }
}
