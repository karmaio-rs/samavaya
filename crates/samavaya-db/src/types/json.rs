// Ported from SQLx: sqlx-core/src/types/json.rs

//! JSON values.

use std::ops::{Deref, DerefMut};

use serde::{Deserialize, Serialize};
pub use serde_json::Value as JsonValue;
pub use serde_json::value::RawValue as JsonRawValue;

use crate::database::Database;
use crate::decode::Decode;
use crate::encode::{Encode, IsNull};
use crate::error::BoxDynError;
use crate::types::Type;

/// A wrapper that encodes and decodes its value as JSON, for `json` and `jsonb` columns.
///
/// `T` is serialized with `serde_json` when bound, and deserialized when read from a row.
///
/// ```rust,ignore
/// use samavaya_db::types::Json;
///
/// #[derive(serde::Deserialize)]
/// struct Book {
///     name: String,
/// }
///
/// let Json(books): Json<Vec<Book>> = samavaya_db::query_scalar("SELECT books FROM authors")
///     .fetch_one(&mut conn)
///     .await?;
/// ```
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Json<T: ?Sized>(pub T);

impl<T> Json<T> {
    /// Extract the inner value.
    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T> From<T> for Json<T> {
    fn from(value: T) -> Self {
        Self(value)
    }
}

impl<T> Deref for Json<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> DerefMut for Json<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl<T> AsRef<T> for Json<T> {
    fn as_ref(&self) -> &T {
        &self.0
    }
}

impl<T> AsMut<T> for Json<T> {
    fn as_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

impl<T: Serialize> Json<T> {
    // The drivers that store JSON as text or bytes use these.
    #[cfg(feature = "_sqlite")]
    pub(crate) fn encode_to_string(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    #[cfg(feature = "mysql")]
    pub(crate) fn encode_to(&self, buf: &mut Vec<u8>) -> Result<(), serde_json::Error> {
        serde_json::to_writer(buf, self)
    }
}

impl<'a, T: 'a> Json<T>
where
    T: Deserialize<'a>,
{
    #[cfg(feature = "mysql")]
    pub(crate) fn decode_from_string(s: &'a str) -> Result<Self, BoxDynError> {
        serde_json::from_str(s).map_err(Into::into)
    }

    #[cfg(feature = "_sqlite")]
    pub(crate) fn decode_from_bytes(bytes: &'a [u8]) -> Result<Self, BoxDynError> {
        serde_json::from_slice(bytes).map_err(Into::into)
    }
}

impl<DB> Type<DB> for JsonValue
where
    Json<Self>: Type<DB>,
    DB: Database,
{
    fn type_info() -> DB::TypeInfo {
        <Json<Self> as Type<DB>>::type_info()
    }

    fn compatible(ty: &DB::TypeInfo) -> bool {
        <Json<Self> as Type<DB>>::compatible(ty)
    }
}

impl<DB> Encode<DB> for JsonValue
where
    for<'a> Json<&'a Self>: Encode<DB>,
    DB: Database,
{
    fn encode_by_ref(&self, buf: &mut <DB as Database>::ArgumentBuffer) -> Result<IsNull, BoxDynError> {
        <Json<&Self> as Encode<DB>>::encode(Json(self), buf)
    }
}

impl<'r, DB> Decode<'r, DB> for JsonValue
where
    Json<Self>: Decode<'r, DB>,
    DB: Database,
{
    fn decode(value: <DB as Database>::ValueRef<'r>) -> Result<Self, BoxDynError> {
        <Json<Self> as Decode<DB>>::decode(value).map(|item| item.0)
    }
}

impl<DB> Type<DB> for JsonRawValue
where
    for<'a> Json<&'a Self>: Type<DB>,
    DB: Database,
{
    fn type_info() -> DB::TypeInfo {
        <Json<&Self> as Type<DB>>::type_info()
    }

    fn compatible(ty: &DB::TypeInfo) -> bool {
        <Json<&Self> as Type<DB>>::compatible(ty)
    }
}

impl<DB> Encode<DB> for JsonRawValue
where
    for<'a> Json<&'a Self>: Encode<DB>,
    DB: Database,
{
    fn encode_by_ref(&self, buf: &mut <DB as Database>::ArgumentBuffer) -> Result<IsNull, BoxDynError> {
        <Json<&Self> as Encode<DB>>::encode(Json(self), buf)
    }
}

impl<DB> Encode<DB> for Box<JsonRawValue>
where
    for<'a> Json<&'a Self>: Encode<DB>,
    DB: Database,
{
    fn encode_by_ref(&self, buf: &mut <DB as Database>::ArgumentBuffer) -> Result<IsNull, BoxDynError> {
        <Json<&Self> as Encode<DB>>::encode(Json(self), buf)
    }
}

impl<'r, DB> Decode<'r, DB> for &'r JsonRawValue
where
    Json<Self>: Decode<'r, DB>,
    DB: Database,
{
    fn decode(value: <DB as Database>::ValueRef<'r>) -> Result<Self, BoxDynError> {
        <Json<Self> as Decode<DB>>::decode(value).map(|item| item.0)
    }
}

impl<'r, DB> Decode<'r, DB> for Box<JsonRawValue>
where
    Json<Self>: Decode<'r, DB>,
    DB: Database,
{
    fn decode(value: <DB as Database>::ValueRef<'r>) -> Result<Self, BoxDynError> {
        <Json<Self> as Decode<DB>>::decode(value).map(|item| item.0)
    }
}
