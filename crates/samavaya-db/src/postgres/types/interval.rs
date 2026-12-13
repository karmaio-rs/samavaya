// Ported from SQLx: sqlx-postgres/src/types/interval.rs

use std::mem;

use bytes::Buf;

use crate::decode::Decode;
use crate::encode::{Encode, IsNull};
use crate::postgres::error::BoxDynError;
use crate::postgres::types::Type;
use crate::postgres::{PgArgumentBuffer, PgHasArrayType, PgTypeInfo, PgValueFormat, PgValueRef, Postgres};

// `PgInterval` is available for direct access to the INTERVAL type

#[derive(Debug, Eq, PartialEq, Clone, Copy, Hash, Default)]
pub struct PgInterval {
    pub months: i32,
    pub days: i32,
    pub microseconds: i64,
}

impl PgInterval {
    pub const INFINITY: Self = Self {
        months: i32::MAX,
        days: i32::MAX,
        microseconds: i64::MAX,
    };

    pub const NEG_INFINITY: Self = Self {
        months: i32::MIN,
        days: i32::MIN,
        microseconds: i64::MIN,
    };

    pub fn is_infinite(&self) -> bool {
        *self == Self::INFINITY || *self == Self::NEG_INFINITY
    }

    pub fn is_positive_infinity(&self) -> bool {
        *self == Self::INFINITY
    }

    pub fn is_negative_infinity(&self) -> bool {
        *self == Self::NEG_INFINITY
    }
}

impl Type<Postgres> for PgInterval {
    fn type_info() -> PgTypeInfo {
        PgTypeInfo::INTERVAL
    }
}

impl PgHasArrayType for PgInterval {
    fn array_type_info() -> PgTypeInfo {
        PgTypeInfo::INTERVAL_ARRAY
    }
}

impl<'de> Decode<'de, Postgres> for PgInterval {
    fn decode(value: PgValueRef<'de>) -> Result<Self, BoxDynError> {
        match value.format() {
            PgValueFormat::Binary => {
                let mut buf = value.as_bytes()?;
                let microseconds = buf.try_get_i64()?;
                let days = buf.try_get_i32()?;
                let months = buf.try_get_i32()?;

                Ok(PgInterval {
                    months,
                    days,
                    microseconds,
                })
            }

            // TODO: Implement parsing of text mode
            PgValueFormat::Text => Err("not implemented: decode `INTERVAL` in text mode (unprepared queries)".into()),
        }
    }
}

impl Encode<Postgres> for PgInterval {
    fn encode_by_ref(&self, buf: &mut PgArgumentBuffer) -> Result<IsNull, BoxDynError> {
        buf.extend(&self.microseconds.to_be_bytes());
        buf.extend(&self.days.to_be_bytes());
        buf.extend(&self.months.to_be_bytes());

        Ok(IsNull::No)
    }

    fn size_hint(&self) -> usize {
        2 * mem::size_of::<i64>()
    }
}

// We then implement Encode + Type for std Duration and, with `jiff`, `SignedDuration` and `Span`.
// This is to enable ease-of-use for encoding when its simple

impl Type<Postgres> for std::time::Duration {
    fn type_info() -> PgTypeInfo {
        PgTypeInfo::INTERVAL
    }
}

impl PgHasArrayType for std::time::Duration {
    fn array_type_info() -> PgTypeInfo {
        PgTypeInfo::INTERVAL_ARRAY
    }
}

impl Encode<Postgres> for std::time::Duration {
    fn encode_by_ref(&self, buf: &mut PgArgumentBuffer) -> Result<IsNull, BoxDynError> {
        PgInterval::try_from(*self)?.encode_by_ref(buf)
    }

    fn size_hint(&self) -> usize {
        2 * mem::size_of::<i64>()
    }
}

impl TryFrom<std::time::Duration> for PgInterval {
    type Error = BoxDynError;

    /// Convert a `std::time::Duration` to a `PgInterval`
    ///
    /// This returns an error if there is a loss of precision using nanoseconds or if there is a
    /// microsecond overflow.
    fn try_from(value: std::time::Duration) -> Result<Self, BoxDynError> {
        if !value.as_nanos().is_multiple_of(1000) {
            return Err("PostgreSQL `INTERVAL` does not support nanoseconds precision".into());
        }

        Ok(Self {
            months: 0,
            days: 0,
            microseconds: value.as_micros().try_into()?,
        })
    }
}

#[test]
fn test_encode_interval() {
    let mut buf = PgArgumentBuffer::default();

    let interval = PgInterval {
        months: 0,
        days: 0,
        microseconds: 0,
    };
    assert!(matches!(Encode::<Postgres>::encode(interval, &mut buf), Ok(IsNull::No)));
    assert_eq!(&**buf, [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    buf.clear();

    let interval = PgInterval {
        months: 0,
        days: 0,
        microseconds: 1_000,
    };
    assert!(matches!(Encode::<Postgres>::encode(interval, &mut buf), Ok(IsNull::No)));
    assert_eq!(&**buf, [0, 0, 0, 0, 0, 0, 3, 232, 0, 0, 0, 0, 0, 0, 0, 0]);
    buf.clear();

    let interval = PgInterval {
        months: 0,
        days: 0,
        microseconds: 1_000_000,
    };
    assert!(matches!(Encode::<Postgres>::encode(interval, &mut buf), Ok(IsNull::No)));
    assert_eq!(&**buf, [0, 0, 0, 0, 0, 15, 66, 64, 0, 0, 0, 0, 0, 0, 0, 0]);
    buf.clear();

    let interval = PgInterval {
        months: 0,
        days: 0,
        microseconds: 3_600_000_000,
    };
    assert!(matches!(Encode::<Postgres>::encode(interval, &mut buf), Ok(IsNull::No)));
    assert_eq!(&**buf, [0, 0, 0, 0, 214, 147, 164, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    buf.clear();

    let interval = PgInterval {
        months: 0,
        days: 1,
        microseconds: 0,
    };
    assert!(matches!(Encode::<Postgres>::encode(interval, &mut buf), Ok(IsNull::No)));
    assert_eq!(&**buf, [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0]);
    buf.clear();

    let interval = PgInterval {
        months: 1,
        days: 0,
        microseconds: 0,
    };
    assert!(matches!(Encode::<Postgres>::encode(interval, &mut buf), Ok(IsNull::No)));
    assert_eq!(&**buf, [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
    buf.clear();

    assert_eq!(
        PgInterval::default(),
        PgInterval {
            months: 0,
            days: 0,
            microseconds: 0,
        }
    );
}

#[test]
fn test_pginterval_std() {
    // Case for positive duration
    let interval = PgInterval {
        days: 0,
        months: 0,
        microseconds: 27_000,
    };
    assert_eq!(
        &PgInterval::try_from(std::time::Duration::from_micros(27_000)).unwrap(),
        &interval
    );

    // Case when precision loss occurs
    assert!(PgInterval::try_from(std::time::Duration::from_nanos(27_000_001)).is_err());

    // Case when microsecond overflow occurs
    assert!(PgInterval::try_from(std::time::Duration::from_secs(20_000_000_000_000)).is_err());
}

#[test]
fn test_pginterval_infinity() {
    assert!(PgInterval::INFINITY.is_infinite());
    assert!(PgInterval::NEG_INFINITY.is_infinite());
    assert!(PgInterval::INFINITY.is_positive_infinity());
    assert!(!PgInterval::NEG_INFINITY.is_positive_infinity());
    assert!(!PgInterval::INFINITY.is_negative_infinity());
    assert!(PgInterval::NEG_INFINITY.is_negative_infinity());
    assert!(!PgInterval::default().is_infinite());

    // verify values match what PostgreSQL expects
    assert_eq!(PgInterval::INFINITY.microseconds, i64::MAX);
    assert_eq!(PgInterval::INFINITY.days, i32::MAX);
    assert_eq!(PgInterval::INFINITY.months, i32::MAX);
    assert_eq!(PgInterval::NEG_INFINITY.microseconds, i64::MIN);
    assert_eq!(PgInterval::NEG_INFINITY.days, i32::MIN);
    assert_eq!(PgInterval::NEG_INFINITY.months, i32::MIN);
}

#[cfg(feature = "jiff")]
mod jiff {
    use std::mem;

    use jiff::{SignedDuration, Span};

    use super::PgInterval;
    use crate::decode::Decode;
    use crate::encode::{Encode, IsNull};
    use crate::postgres::error::BoxDynError;
    use crate::postgres::types::Type;
    use crate::postgres::{PgArgumentBuffer, PgHasArrayType, PgTypeInfo, PgValueRef, Postgres};

    impl Type<Postgres> for SignedDuration {
        fn type_info() -> PgTypeInfo {
            PgTypeInfo::INTERVAL
        }
    }

    impl PgHasArrayType for SignedDuration {
        fn array_type_info() -> PgTypeInfo {
            PgTypeInfo::INTERVAL_ARRAY
        }
    }

    impl Encode<Postgres> for SignedDuration {
        fn encode_by_ref(&self, buf: &mut PgArgumentBuffer) -> Result<IsNull, BoxDynError> {
            PgInterval::try_from(*self)?.encode_by_ref(buf)
        }

        fn size_hint(&self) -> usize {
            2 * mem::size_of::<i64>()
        }
    }

    impl TryFrom<SignedDuration> for PgInterval {
        type Error = BoxDynError;

        /// Convert a `jiff::SignedDuration` to a `PgInterval`.
        ///
        /// This returns an error if there is a loss of precision using nanoseconds or if there is a
        /// microsecond overflow.
        fn try_from(value: SignedDuration) -> Result<Self, BoxDynError> {
            if value.subsec_nanos() % 1000 != 0 {
                return Err("PostgreSQL `INTERVAL` does not support nanoseconds precision".into());
            }

            Ok(Self {
                months: 0,
                days: 0,
                microseconds: value.as_micros().try_into()?,
            })
        }
    }

    // A `Span` keeps calendar units apart, as `INTERVAL` does, so it also decodes.

    impl Type<Postgres> for Span {
        fn type_info() -> PgTypeInfo {
            PgTypeInfo::INTERVAL
        }
    }

    impl PgHasArrayType for Span {
        fn array_type_info() -> PgTypeInfo {
            PgTypeInfo::INTERVAL_ARRAY
        }
    }

    impl Encode<Postgres> for Span {
        fn encode_by_ref(&self, buf: &mut PgArgumentBuffer) -> Result<IsNull, BoxDynError> {
            PgInterval::try_from(*self)?.encode_by_ref(buf)
        }

        fn size_hint(&self) -> usize {
            2 * mem::size_of::<i64>()
        }
    }

    impl<'r> Decode<'r, Postgres> for Span {
        fn decode(value: PgValueRef<'r>) -> Result<Self, BoxDynError> {
            Span::try_from(PgInterval::decode(value)?)
        }
    }

    impl TryFrom<Span> for PgInterval {
        type Error = BoxDynError;

        /// Convert a `jiff::Span` to a `PgInterval`: years and months become months, weeks and days
        /// become days, and the rest becomes microseconds.
        ///
        /// This returns an error if there is a loss of precision using nanoseconds or if a field
        /// overflows.
        fn try_from(span: Span) -> Result<Self, BoxDynError> {
            let overflow = || -> BoxDynError { "the span overflows PostgreSQL `INTERVAL`".into() };
            if span.get_nanoseconds() % 1000 != 0 {
                return Err("PostgreSQL `INTERVAL` does not support nanoseconds precision".into());
            }

            let months = i32::from(span.get_years())
                .checked_mul(12)
                .and_then(|months| months.checked_add(span.get_months()))
                .ok_or_else(overflow)?;
            let days = span
                .get_weeks()
                .checked_mul(7)
                .and_then(|days| days.checked_add(span.get_days()))
                .ok_or_else(overflow)?;
            let microseconds = [
                (i64::from(span.get_hours()), 3_600_000_000),
                (span.get_minutes(), 60_000_000),
                (span.get_seconds(), 1_000_000),
                (span.get_milliseconds(), 1_000),
                (span.get_microseconds(), 1),
                (span.get_nanoseconds() / 1000, 1),
            ]
            .into_iter()
            .try_fold(0_i64, |total, (value, scale)| {
                total.checked_add(value.checked_mul(scale)?)
            })
            .ok_or_else(overflow)?;

            Ok(Self {
                months,
                days,
                microseconds,
            })
        }
    }

    impl TryFrom<PgInterval> for Span {
        type Error = BoxDynError;

        /// Convert a `PgInterval` to a `jiff::Span` of months, days and microseconds.
        ///
        /// This returns an error for `infinity`, `-infinity` and intervals whose fields have
        /// different signs, such as `1 month -2 days`, which a `Span` can't hold.
        fn try_from(interval: PgInterval) -> Result<Self, BoxDynError> {
            if interval == PgInterval::INFINITY || interval == PgInterval::NEG_INFINITY {
                return Err("an infinite `INTERVAL` has no `Span`".into());
            }

            let signs = [
                i64::from(interval.months).signum(),
                i64::from(interval.days).signum(),
                interval.microseconds.signum(),
            ];
            if signs.contains(&1) && signs.contains(&-1) {
                return Err(format!("the `INTERVAL` {interval:?} mixes signs, which a `Span` can't hold").into());
            }

            let span = Span::new()
                .try_months(interval.months.unsigned_abs())?
                .try_days(interval.days.unsigned_abs())?
                .try_microseconds(
                    interval
                        .microseconds
                        .checked_abs()
                        .ok_or("the `INTERVAL` overflows a `Span`")?,
                )?;
            Ok(if signs.contains(&-1) { span.negate() } else { span })
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn test_pginterval_signed_duration() {
            let interval = |microseconds| PgInterval {
                days: 0,
                months: 0,
                microseconds,
            };
            assert_eq!(
                PgInterval::try_from(SignedDuration::from_micros(27_000)).unwrap(),
                interval(27_000)
            );
            assert_eq!(
                PgInterval::try_from(SignedDuration::from_micros(-27_000)).unwrap(),
                interval(-27_000)
            );

            // Case when precision loss occurs
            assert!(PgInterval::try_from(SignedDuration::from_nanos(27_000_001)).is_err());
            assert!(PgInterval::try_from(SignedDuration::from_nanos(-27_000_001)).is_err());

            // Case when microsecond overflow occurs
            assert!(PgInterval::try_from(SignedDuration::from_secs(10_000_000_000_000)).is_err());
            assert!(PgInterval::try_from(SignedDuration::from_secs(-10_000_000_000_000)).is_err());
        }

        #[test]
        fn test_pginterval_span_round_trips() {
            let span = Span::new().years(1).months(2).weeks(1).days(3).hours(4).milliseconds(5);
            let interval = PgInterval::try_from(span).unwrap();
            assert_eq!(
                interval,
                PgInterval {
                    months: 14,
                    days: 10,
                    microseconds: 4 * 3_600_000_000 + 5_000,
                }
            );

            let back = Span::try_from(interval).unwrap();
            assert_eq!(
                (back.get_months(), back.get_days(), back.get_microseconds()),
                (14, 10, 14_400_005_000)
            );

            let negative = Span::try_from(PgInterval {
                months: -1,
                days: -2,
                microseconds: -3,
            })
            .unwrap();
            assert_eq!(
                (negative.get_months(), negative.get_days(), negative.get_microseconds()),
                (-1, -2, -3)
            );
        }

        #[test]
        fn test_pginterval_span_rejects_what_it_cannot_hold() {
            let mixed = PgInterval {
                months: 1,
                days: -2,
                microseconds: 0,
            };
            assert!(Span::try_from(mixed).is_err());
            assert!(Span::try_from(PgInterval::INFINITY).is_err());
            assert!(PgInterval::try_from(Span::new().nanoseconds(1)).is_err());
        }
    }
}
