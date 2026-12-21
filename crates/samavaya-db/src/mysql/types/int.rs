// Ported from SQLx: sqlx-mysql/src/types/int.rs

use bytes::Buf;

use crate::decode::Decode;
use crate::encode::{Encode, IsNull};
use crate::mysql::error::BoxDynError;
use crate::mysql::protocol::text::{ColumnFlags, ColumnType};
use crate::mysql::types::Type;
use crate::mysql::{MySql, MySqlTypeInfo, MySqlValueFormat, MySqlValueRef};

// samavaya: unsigned columns decode into the signed types too, failing for a value that doesn't
// fit, so a column reads into the same Rust type on every backend (SQLx refuses them).
fn int_compatible(ty: &MySqlTypeInfo) -> bool {
    matches!(
        ty.r#type,
        ColumnType::Tiny | ColumnType::Short | ColumnType::Long | ColumnType::Int24 | ColumnType::LongLong
    )
}

impl Type<MySql> for i8 {
    fn type_info() -> MySqlTypeInfo {
        MySqlTypeInfo::binary(ColumnType::Tiny)
    }

    fn compatible(ty: &MySqlTypeInfo) -> bool {
        int_compatible(ty)
    }
}

impl Type<MySql> for i16 {
    fn type_info() -> MySqlTypeInfo {
        MySqlTypeInfo::binary(ColumnType::Short)
    }

    fn compatible(ty: &MySqlTypeInfo) -> bool {
        int_compatible(ty)
    }
}

impl Type<MySql> for i32 {
    fn type_info() -> MySqlTypeInfo {
        MySqlTypeInfo::binary(ColumnType::Long)
    }

    fn compatible(ty: &MySqlTypeInfo) -> bool {
        int_compatible(ty)
    }
}

impl Type<MySql> for i64 {
    fn type_info() -> MySqlTypeInfo {
        MySqlTypeInfo::binary(ColumnType::LongLong)
    }

    fn compatible(ty: &MySqlTypeInfo) -> bool {
        int_compatible(ty)
    }
}

impl Encode<MySql> for i8 {
    fn encode_by_ref(&self, buf: &mut Vec<u8>) -> Result<IsNull, BoxDynError> {
        buf.extend(&self.to_le_bytes());

        Ok(IsNull::No)
    }
}

impl Encode<MySql> for i16 {
    fn encode_by_ref(&self, buf: &mut Vec<u8>) -> Result<IsNull, BoxDynError> {
        buf.extend(&self.to_le_bytes());

        Ok(IsNull::No)
    }
}

impl Encode<MySql> for i32 {
    fn encode_by_ref(&self, buf: &mut Vec<u8>) -> Result<IsNull, BoxDynError> {
        buf.extend(&self.to_le_bytes());

        Ok(IsNull::No)
    }
}

impl Encode<MySql> for i64 {
    fn encode_by_ref(&self, buf: &mut Vec<u8>) -> Result<IsNull, BoxDynError> {
        buf.extend(&self.to_le_bytes());

        Ok(IsNull::No)
    }
}

/// Integer part of a textual `DECIMAL`, erroring if it has a nonzero fraction.
pub(super) fn integral_decimal_str(s: &str) -> Result<&str, BoxDynError> {
    let (int_part, frac_part) = s.split_once('.').unwrap_or((s, ""));

    if frac_part.bytes().any(|b| b != b'0') {
        return Err(format!("DECIMAL value `{s}` has a fractional part").into());
    }

    Ok(int_part)
}

fn int_decode(value: MySqlValueRef<'_>) -> Result<i64, BoxDynError> {
    // DECIMAL is ASCII text even over the binary protocol, so parse the digits
    // instead of reading the bytes as a little-endian integer.
    if matches!(value.type_info.r#type, ColumnType::Decimal | ColumnType::NewDecimal) {
        return integral_decimal_str(value.as_str()?)?.parse().map_err(Into::into);
    }

    Ok(match value.format() {
        MySqlValueFormat::Text => value.as_str()?.parse()?,
        MySqlValueFormat::Binary => {
            let buf = value.as_bytes()?;

            // Check conditions that could cause `read_int()` to panic.
            if buf.is_empty() {
                return Err("empty buffer".into());
            }

            if buf.len() > 8 {
                return Err(format!("expected no more than 8 bytes for integer value, got {}", buf.len()).into());
            }

            let mut buf = buf;
            if value.type_info.flags.contains(ColumnFlags::UNSIGNED) {
                let unsigned = buf.get_uint_le(buf.len());
                return i64::try_from(unsigned)
                    .map_err(|_| format!("unsigned value {unsigned} is too large for a signed integer").into());
            }
            buf.get_int_le(buf.len())
        }
    })
}

impl Decode<'_, MySql> for i8 {
    fn decode(value: MySqlValueRef<'_>) -> Result<Self, BoxDynError> {
        int_decode(value)?.try_into().map_err(Into::into)
    }
}

impl Decode<'_, MySql> for i16 {
    fn decode(value: MySqlValueRef<'_>) -> Result<Self, BoxDynError> {
        int_decode(value)?.try_into().map_err(Into::into)
    }
}

impl Decode<'_, MySql> for i32 {
    fn decode(value: MySqlValueRef<'_>) -> Result<Self, BoxDynError> {
        int_decode(value)?.try_into().map_err(Into::into)
    }
}

impl Decode<'_, MySql> for i64 {
    fn decode(value: MySqlValueRef<'_>) -> Result<Self, BoxDynError> {
        int_decode(value)
    }
}
