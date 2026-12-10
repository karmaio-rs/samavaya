//! `Encode`, `Type` and `Decode` for `Any`, delegating to each backend's own impls.
//!
//! A type is portable, and implements these traits for `Any`, only when **all three** drivers
//! support it, whichever backends are enabled. Enabling another backend therefore never takes an
//! impl away. Types only some drivers support (Postgres arrays, ranges and network types,
//! unsigned integers, decimals, durations) are used through a static backend instead
//! ([decision 0008]).
//!
//! [decision 0008]: https://github.com/karmaio-rs/samavaya/blob/main/docs/decisions/0008-backend-selection.md

#[cfg(feature = "json")]
use serde::{Deserialize, Serialize};
use std::fmt::Display;
use std::str::FromStr;

use crate::any::{Any, AnyArguments, AnyTypeInfo, AnyValueRef};
use crate::decode::Decode;
use crate::encode::{Encode, IsNull};
use crate::error::BoxDynError;
#[cfg(feature = "mysql")]
use crate::mysql::MySql;
#[cfg(feature = "postgres")]
use crate::postgres::Postgres;
#[cfg(feature = "_sqlite")]
use crate::sqlite::Sqlite;
#[cfg(feature = "json")]
use crate::types::Json;
use crate::types::{Text, Type};

/// The body of `Type<Any>` for `$ty`: every enabled backend's type, and compatibility checked
/// against whichever backend a value came from.
macro_rules! any_type_body {
    ($ty:ty) => {
        fn type_info() -> AnyTypeInfo {
            AnyTypeInfo {
                #[cfg(feature = "postgres")]
                postgres: Some(<$ty as Type<Postgres>>::type_info()),
                #[cfg(feature = "mysql")]
                mysql: Some(<$ty as Type<MySql>>::type_info()),
                #[cfg(feature = "_sqlite")]
                sqlite: Some(<$ty as Type<Sqlite>>::type_info()),
            }
        }

        fn compatible(ty: &AnyTypeInfo) -> bool {
            #[cfg(feature = "postgres")]
            if let Some(ty) = &ty.postgres {
                return <$ty as Type<Postgres>>::compatible(ty);
            }
            #[cfg(feature = "mysql")]
            if let Some(ty) = &ty.mysql {
                return <$ty as Type<MySql>>::compatible(ty);
            }
            #[cfg(feature = "_sqlite")]
            if let Some(ty) = &ty.sqlite {
                return <$ty as Type<Sqlite>>::compatible(ty);
            }
            false
        }
    };
}

/// The body of `Encode<Any>`: adds the value to each backend's arguments directly, so each
/// backend records its own type and handles its own nulls. [`AnyArguments::add`] rolls every
/// backend back if one fails.
macro_rules! any_encode_body {
    () => {
        fn encode_by_ref(&self, buf: &mut AnyArguments) -> Result<IsNull, BoxDynError> {
            #[cfg(feature = "postgres")]
            if let Some(arguments) = &mut buf.postgres {
                crate::arguments::Arguments::add(arguments, self)?;
            }
            #[cfg(feature = "mysql")]
            if let Some(arguments) = &mut buf.mysql {
                crate::arguments::Arguments::add(arguments, self)?;
            }
            #[cfg(feature = "_sqlite")]
            if let Some(arguments) = &mut buf.sqlite {
                crate::arguments::Arguments::add(arguments, self)?;
            }
            Ok(IsNull::No)
        }
    };
}

/// The body of `Decode<Any>`: decodes with the value's backend.
macro_rules! any_decode_body {
    ($ty:ty) => {
        fn decode(value: AnyValueRef<'r>) -> Result<Self, BoxDynError> {
            match value {
                #[cfg(feature = "postgres")]
                AnyValueRef::Postgres(v) => <$ty as Decode<'r, Postgres>>::decode(v),
                #[cfg(feature = "mysql")]
                AnyValueRef::MySql(v) => <$ty as Decode<'r, MySql>>::decode(v),
                #[cfg(feature = "_sqlite")]
                AnyValueRef::Sqlite(v) => <$ty as Decode<'r, Sqlite>>::decode(v),
            }
        }
    };
}

/// `Type<Any>` and `Encode<Any>` for each type.
macro_rules! impl_any_encode {
    ($($ty:ty),* $(,)?) => {$(
        impl Type<Any> for $ty {
            any_type_body!($ty);
        }

        impl Encode<Any> for $ty {
            any_encode_body!();
        }
    )*};
}

/// `Decode<Any>` for each type.
macro_rules! impl_any_decode {
    ($($ty:ty),* $(,)?) => {$(
        impl<'r> Decode<'r, Any> for $ty {
            any_decode_body!($ty);
        }
    )*};
}

/// All three traits for each type.
macro_rules! impl_any {
    ($($ty:ty),* $(,)?) => {
        impl_any_encode!($($ty),*);
        impl_any_decode!($($ty),*);
    };
}

impl_any!(bool, i8, i16, i32, i64, f32, f64, String, Vec<u8>);
impl_any_encode!(crate::types::Untyped);

// The drivers implement `Encode` for `&str` and `&[u8]` directly: the blanket impl for `&T`
// covers only sized types.
impl Type<Any> for str {
    any_type_body!(str);
}

impl Type<Any> for [u8] {
    any_type_body!([u8]);
}

impl Encode<Any> for &'_ str {
    any_encode_body!();
}

impl Encode<Any> for &'_ [u8] {
    any_encode_body!();
}

impl_any_decode!(&'r str, &'r [u8]);

impl<const N: usize> Type<Any> for [u8; N] {
    any_type_body!([u8; N]);
}

impl<const N: usize> Encode<Any> for [u8; N] {
    any_encode_body!();
}

impl<T> Type<Any> for Text<T> {
    any_type_body!(Text<T>);
}

impl<T: Display> Encode<Any> for Text<T> {
    any_encode_body!();
}

impl<'r, T> Decode<'r, Any> for Text<T>
where
    T: FromStr,
    BoxDynError: From<<T as FromStr>::Err>,
{
    any_decode_body!(Text<T>);
}

#[cfg(feature = "json")]
impl<T> Type<Any> for Json<T> {
    any_type_body!(Json<T>);
}

#[cfg(feature = "json")]
impl<T: Serialize> Encode<Any> for Json<T> {
    any_encode_body!();
}

#[cfg(feature = "json")]
impl<'r, T: 'r + Deserialize<'r>> Decode<'r, Any> for Json<T> {
    any_decode_body!(Json<T>);
}

#[cfg(feature = "chrono")]
mod chrono_types {
    use super::*;
    use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, NaiveTime, Utc};

    impl_any!(NaiveDate, NaiveTime, NaiveDateTime, DateTime<Utc>, DateTime<Local>);
}

#[cfg(feature = "time")]
mod time_types {
    use super::*;
    use time::{Date, OffsetDateTime, PrimitiveDateTime, Time};

    impl_any!(Date, Time, PrimitiveDateTime, OffsetDateTime);
}

#[cfg(feature = "uuid")]
mod uuid_types {
    use super::*;
    use uuid::Uuid;

    impl_any!(Uuid);
}
