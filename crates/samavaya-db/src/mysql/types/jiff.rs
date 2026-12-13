//! `DATE`, `TIME`, `DATETIME` and `TIMESTAMP` as jiff's civil types, [`Timestamp`] and
//! [`SignedDuration`].
//!
//! Adapted from SQLx's `time` integration (sqlx-mysql/src/types/time.rs).

use bytes::Buf;
use jiff::civil::{Date, DateTime, Time};
use jiff::tz::Offset;
use jiff::{SignedDuration, Timestamp};

use crate::database::Database;
use crate::decode::Decode;
use crate::encode::{Encode, IsNull};
use crate::mysql::error::{BoxDynError, UnexpectedNullError};
use crate::mysql::protocol::text::ColumnType;
use crate::mysql::type_info::MySqlTypeInfo;
use crate::mysql::types::{MySqlTime, MySqlTimeSign, Type};
use crate::mysql::{MySql, MySqlValueFormat, MySqlValueRef};

impl Type<MySql> for Timestamp {
    fn type_info() -> MySqlTypeInfo {
        MySqlTypeInfo::binary(ColumnType::Timestamp)
    }

    fn compatible(ty: &MySqlTypeInfo) -> bool {
        matches!(ty.r#type, ColumnType::Datetime | ColumnType::Timestamp)
    }
}

impl Encode<MySql> for Timestamp {
    fn encode_by_ref(&self, buf: &mut Vec<u8>) -> Result<IsNull, BoxDynError> {
        // Written as the date and time in UTC.
        Encode::<MySql>::encode(Offset::UTC.to_datetime(*self), buf)
    }
}

impl<'r> Decode<'r, MySql> for Timestamp {
    fn decode(value: MySqlValueRef<'r>) -> Result<Self, BoxDynError> {
        let datetime: DateTime = Decode::<MySql>::decode(value)?;
        Ok(Offset::UTC.to_timestamp(datetime)?)
    }
}

impl Type<MySql> for Time {
    fn type_info() -> MySqlTypeInfo {
        MySqlTypeInfo::binary(ColumnType::Time)
    }
}

impl Encode<MySql> for Time {
    fn encode_by_ref(&self, buf: &mut Vec<u8>) -> Result<IsNull, BoxDynError> {
        let len = time_encoded_len(*self);
        buf.push(len);

        // sign byte: Time is never negative
        buf.push(0);

        // Number of days in the interval; always 0 for time-of-day values.
        // https://mariadb.com/kb/en/resultset-row/#teimstamp-binary-encoding
        buf.extend_from_slice(&[0_u8; 4]);

        encode_time(*self, len > 8, buf);

        Ok(IsNull::No)
    }

    fn size_hint(&self) -> usize {
        time_encoded_len(*self) as usize + 1 // plus length byte
    }
}

impl<'r> Decode<'r, MySql> for Time {
    fn decode(value: MySqlValueRef<'r>) -> Result<Self, BoxDynError> {
        match value.format() {
            MySqlValueFormat::Binary => MySqlTime::decode(value)?.try_into(),
            MySqlValueFormat::Text => Ok(value.as_str()?.parse()?),
        }
    }
}

impl TryFrom<MySqlTime> for Time {
    type Error = BoxDynError;

    fn try_from(time: MySqlTime) -> Result<Self, Self::Error> {
        if !time.is_valid_time_of_day() {
            return Err(format!("MySqlTime value out of range for `jiff::civil::Time`: {time}").into());
        }

        // `is_valid_time_of_day()` ensures each field fits.
        #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
        Ok(Time::new(
            time.hours() as i8,
            time.minutes() as i8,
            time.seconds() as i8,
            time.microseconds() as i32 * 1000,
        )?)
    }
}

impl From<MySqlTime> for SignedDuration {
    fn from(time: MySqlTime) -> Self {
        // `subsec_nanos()` is below 10^9, so it fits in an `i32`.
        #[allow(clippy::cast_possible_wrap)]
        let magnitude = SignedDuration::new(i64::from(time.whole_seconds()), time.subsec_nanos() as i32);
        if time.is_negative() { -magnitude } else { magnitude }
    }
}

impl TryFrom<SignedDuration> for MySqlTime {
    type Error = BoxDynError;

    fn try_from(value: SignedDuration) -> Result<Self, Self::Error> {
        let sign = if value.is_negative() {
            MySqlTimeSign::Negative
        } else {
            MySqlTimeSign::Positive
        };

        Ok(MySqlTime::try_from(value.unsigned_abs())?.with_sign(sign))
    }
}

impl Type<MySql> for SignedDuration {
    fn type_info() -> MySqlTypeInfo {
        MySqlTime::type_info()
    }
}

impl Encode<MySql> for SignedDuration {
    fn encode_by_ref(&self, buf: &mut Vec<u8>) -> Result<IsNull, BoxDynError> {
        MySqlTime::try_from(*self)?.encode_by_ref(buf)
    }
}

impl<'r> Decode<'r, MySql> for SignedDuration {
    fn decode(value: <MySql as Database>::ValueRef<'r>) -> Result<Self, BoxDynError> {
        Ok(MySqlTime::decode(value)?.into())
    }
}

impl Type<MySql> for Date {
    fn type_info() -> MySqlTypeInfo {
        MySqlTypeInfo::binary(ColumnType::Date)
    }
}

impl Encode<MySql> for Date {
    fn encode_by_ref(&self, buf: &mut Vec<u8>) -> Result<IsNull, BoxDynError> {
        buf.push(4);

        encode_date(*self, buf)?;

        Ok(IsNull::No)
    }

    fn size_hint(&self) -> usize {
        5
    }
}

impl<'r> Decode<'r, MySql> for Date {
    fn decode(value: MySqlValueRef<'r>) -> Result<Self, BoxDynError> {
        match value.format() {
            MySqlValueFormat::Binary => {
                let buf = value.as_bytes()?;

                // Row decoding should leave the length byte on the front.
                if buf.is_empty() {
                    return Err("empty buffer".into());
                }

                Ok(decode_date(&buf[1..])?.ok_or(UnexpectedNullError)?)
            }
            MySqlValueFormat::Text => Ok(value.as_str()?.parse()?),
        }
    }
}

impl Type<MySql> for DateTime {
    fn type_info() -> MySqlTypeInfo {
        MySqlTypeInfo::binary(ColumnType::Datetime)
    }
}

impl Encode<MySql> for DateTime {
    fn encode_by_ref(&self, buf: &mut Vec<u8>) -> Result<IsNull, BoxDynError> {
        let len = datetime_encoded_len(*self);
        buf.push(len);

        encode_date(self.date(), buf)?;

        if len > 4 {
            encode_time(self.time(), len > 7, buf);
        }

        Ok(IsNull::No)
    }

    fn size_hint(&self) -> usize {
        datetime_encoded_len(*self) as usize + 1 // plus length byte
    }
}

impl<'r> Decode<'r, MySql> for DateTime {
    fn decode(value: MySqlValueRef<'r>) -> Result<Self, BoxDynError> {
        match value.format() {
            MySqlValueFormat::Binary => {
                let mut buf = value.as_bytes()?;

                if buf.is_empty() {
                    return Err("empty buffer".into());
                }

                let len = buf.get_u8();

                let date = decode_date(buf)?.ok_or(UnexpectedNullError)?;

                let time = if len > 4 {
                    decode_time(&buf[4..])?
                } else {
                    Time::midnight()
                };

                Ok(date.to_datetime(time))
            }

            MySqlValueFormat::Text => Ok(value.as_str()?.parse()?),
        }
    }
}

fn encode_date(date: Date, buf: &mut Vec<u8>) -> Result<(), BoxDynError> {
    // MySQL supports years from 1000 - 9999
    let year = u16::try_from(date.year()).map_err(|_| format!("Date out of range for Mysql: {date}"))?;

    buf.extend_from_slice(&year.to_le_bytes());
    // Months and days are always positive.
    #[allow(clippy::cast_sign_loss)]
    buf.extend_from_slice(&[date.month() as u8, date.day() as u8]);

    Ok(())
}

fn decode_date(buf: &[u8]) -> Result<Option<Date>, BoxDynError> {
    if buf.is_empty() {
        // zero buffer means a zero date (null)
        return Ok(None);
    }

    let year = i16::try_from({ buf }.get_u16_le())?;
    let (month, day) = (i8::try_from(buf[2])?, i8::try_from(buf[3])?);
    Ok(Some(Date::new(year, month, day)?))
}

fn encode_time(time: Time, include_micros: bool, buf: &mut Vec<u8>) {
    // Each field is always positive.
    #[allow(clippy::cast_sign_loss)]
    buf.extend_from_slice(&[time.hour() as u8, time.minute() as u8, time.second() as u8]);

    if include_micros {
        #[allow(clippy::cast_sign_loss)]
        buf.extend(&(time.subsec_nanosecond() as u32 / 1000).to_le_bytes());
    }
}

fn decode_time(mut buf: &[u8]) -> Result<Time, BoxDynError> {
    let hour = buf.get_u8();
    let minute = buf.get_u8();
    let seconds = buf.get_u8();

    let micros = if !buf.is_empty() {
        // microseconds : int<EOF>
        buf.get_uint_le(buf.len())
    } else {
        0
    };

    let nanos = u32::try_from(micros)
        .ok()
        .filter(|micros| *micros < 1_000_000)
        .ok_or_else(|| format!("MySQL returned microseconds out of range: {micros}"))?
        * 1000;

    let field = |value: u8| i8::try_from(value).map_err(|_| format!("Time out of range for MySQL: {value}"));
    #[allow(clippy::cast_possible_wrap)]
    Ok(Time::new(field(hour)?, field(minute)?, field(seconds)?, nanos as i32)?)
}

#[inline(always)]
fn datetime_encoded_len(datetime: DateTime) -> u8 {
    // to save space the packet can be compressed:
    match (
        datetime.hour(),
        datetime.minute(),
        datetime.second(),
        datetime.subsec_nanosecond(),
    ) {
        // if hour, minutes, seconds and micro_seconds are all 0,
        // length is 4 and no other field is sent
        (0, 0, 0, 0) => 4,

        // if micro_seconds is 0, length is 7
        // and micro_seconds is not sent
        (_, _, _, 0) => 7,

        // otherwise length is 11
        (_, _, _, _) => 11,
    }
}

#[inline(always)]
fn time_encoded_len(time: Time) -> u8 {
    if time.subsec_nanosecond() == 0 {
        // if micro_seconds is 0, length is 8 and micro_seconds is not sent
        8
    } else {
        // otherwise length is 12
        12
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_negative_time_keeps_its_fraction() {
        let time = MySqlTime::new(MySqlTimeSign::Negative, 0, 0, 5, 500_000).unwrap();
        assert_eq!(SignedDuration::from(time), SignedDuration::from_millis(-5_500));

        let back = MySqlTime::try_from(SignedDuration::from_millis(-5_500)).unwrap();
        assert_eq!(back, time);
    }

    #[test]
    fn test_date_round_trips_through_the_binary_form() {
        let date = jiff::civil::date(2024, 2, 29);
        let mut buf = Vec::new();
        encode_date(date, &mut buf).unwrap();
        assert_eq!(decode_date(&buf).unwrap(), Some(date));
    }
}
