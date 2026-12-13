// Ported from SQLx: sqlx-postgres/src/types/time_tz.rs

use std::mem;

use bytes::Buf;
use jiff::civil::Time;
use jiff::tz::Offset;

use crate::decode::Decode;
use crate::encode::{Encode, IsNull};
use crate::postgres::error::BoxDynError;
use crate::postgres::types::Type;
use crate::postgres::types::jiff::{micros_since_midnight, time_from_micros};
use crate::postgres::{PgArgumentBuffer, PgHasArrayType, PgTypeInfo, PgValueFormat, PgValueRef, Postgres};

/// Represents a moment of time, in a specified timezone.
///
/// # Warning
///
/// `PgTimeTz` provides `TIMETZ` and is supported only for reading from legacy databases.
/// [PostgreSQL recommends] to use `TIMESTAMPTZ` instead.
///
/// [PostgreSQL recommends]: https://wiki.postgresql.org/wiki/Don't_Do_This#Don.27t_use_timetz
#[derive(Debug, PartialEq, Clone, Copy)]
pub struct PgTimeTz {
    pub time: Time,
    pub offset: Offset,
}

impl Type<Postgres> for PgTimeTz {
    fn type_info() -> PgTypeInfo {
        PgTypeInfo::TIMETZ
    }
}

impl PgHasArrayType for PgTimeTz {
    fn array_type_info() -> PgTypeInfo {
        PgTypeInfo::TIMETZ_ARRAY
    }
}

impl Encode<Postgres> for PgTimeTz {
    fn encode_by_ref(&self, buf: &mut PgArgumentBuffer) -> Result<IsNull, BoxDynError> {
        let _: IsNull = <i64 as Encode<Postgres>>::encode(micros_since_midnight(self.time), buf)?;
        // Postgres stores the offset as seconds west of UTC.
        let _: IsNull = <i32 as Encode<Postgres>>::encode(-self.offset.seconds(), buf)?;

        Ok(IsNull::No)
    }

    fn size_hint(&self) -> usize {
        mem::size_of::<i64>() + mem::size_of::<i32>()
    }
}

impl<'r> Decode<'r, Postgres> for PgTimeTz {
    fn decode(value: PgValueRef<'r>) -> Result<Self, BoxDynError> {
        match value.format() {
            PgValueFormat::Binary => {
                let mut buf = value.as_bytes()?;

                // TIME is encoded as the microseconds since midnight
                let time = time_from_micros(buf.try_get_i64()?)?;

                // OFFSET is encoded as seconds west of UTC
                let offset = Offset::from_seconds(-buf.try_get_i32()?)?;

                Ok(PgTimeTz { time, offset })
            }

            PgValueFormat::Text => parse_text(value.as_str()?),
        }
    }
}

/// Parses `HH:MM:SS[.ffffff]±HH[:MM[:SS]]`, the text form of `TIMETZ`.
fn parse_text(s: &str) -> Result<PgTimeTz, BoxDynError> {
    let split = s
        .rfind(['+', '-'])
        .ok_or_else(|| format!("expected an offset in the TIMETZ value {s:?}"))?;
    let (time, offset) = s.split_at(split);

    let sign = if offset.starts_with('-') { -1 } else { 1 };
    let mut seconds = 0;
    for (part, scale) in offset[1..].split(':').zip([3600, 60, 1]) {
        let value: i32 = part
            .parse()
            .map_err(|_| format!("invalid offset in the TIMETZ value {s:?}"))?;
        seconds += value * scale;
    }

    Ok(PgTimeTz {
        time: time.parse()?,
        offset: Offset::from_seconds(sign * seconds)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_text_reads_the_offset_forms_postgres_writes() {
        let tz = parse_text("13:45:01.5+05:30").unwrap();
        assert_eq!(tz.time, jiff::civil::time(13, 45, 1, 500_000_000));
        assert_eq!(tz.offset.seconds(), 5 * 3600 + 30 * 60);

        assert_eq!(parse_text("00:00:00-08").unwrap().offset.seconds(), -8 * 3600);
        assert_eq!(parse_text("00:00:00+00:00:15").unwrap().offset.seconds(), 15);
        assert!(parse_text("00:00:00").is_err());
    }
}
