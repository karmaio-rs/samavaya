// Ported from SQLx: sqlx-mysql/src/arguments.rs

pub(crate) use crate::arguments::*;
use crate::encode::{Encode, IsNull};
use crate::error::BoxDynError;
use crate::mysql::types::Type;
use crate::mysql::{MySql, MySqlTypeInfo};
use std::ops::Deref;

/// Implementation of [`Arguments`] for MySQL.
#[derive(Debug, Default, Clone)]
pub struct MySqlArguments {
    pub(crate) values: Vec<u8>,
    pub(crate) types: Vec<MySqlTypeInfo>,
    pub(crate) null_bitmap: NullBitMap,
}

impl MySqlArguments {
    /// Marks the current end of the arguments, for [`rollback`](Self::rollback).
    pub(crate) fn checkpoint(&self) -> MySqlArgumentsCheckpoint {
        MySqlArgumentsCheckpoint {
            values_length: self.values.len(),
            count: self.types.len(),
        }
    }

    /// Drops every argument added since `checkpoint`. The `Any` backend uses it to keep the
    /// backends' arguments in step when one fails to encode a value the others accepted.
    pub(crate) fn rollback(&mut self, checkpoint: MySqlArgumentsCheckpoint) {
        self.values.truncate(checkpoint.values_length);
        self.types.truncate(checkpoint.count);
        self.null_bitmap.truncate(checkpoint.count);
    }

    pub(crate) fn add<'q, T>(&mut self, value: T) -> Result<(), BoxDynError>
    where
        T: Encode<MySql> + Type<MySql>,
    {
        let ty = value.produces().unwrap_or_else(T::type_info);

        let value_length_before_encoding = self.values.len();
        let is_null = match value.encode(&mut self.values) {
            Ok(is_null) => is_null,
            Err(error) => {
                // reset the value buffer to its previous value if encoding failed so we don't leave a half-encoded value behind
                self.values.truncate(value_length_before_encoding);
                return Err(error);
            }
        };

        self.types.push(ty);
        self.null_bitmap.push(is_null);

        Ok(())
    }
}

impl Arguments for MySqlArguments {
    type Database = MySql;

    fn reserve(&mut self, len: usize, size: usize) {
        self.types.reserve(len);
        self.values.reserve(size);
    }

    fn add<'t, T>(&mut self, value: T) -> Result<(), BoxDynError>
    where
        T: Encode<Self::Database> + Type<Self::Database>,
    {
        self.add(value)
    }

    fn len(&self) -> usize {
        self.types.len()
    }
}

/// A mark in [`MySqlArguments`], from [`MySqlArguments::checkpoint`].
pub(crate) struct MySqlArgumentsCheckpoint {
    values_length: usize,
    count: usize,
}

#[derive(Debug, Default, Clone)]
pub(crate) struct NullBitMap {
    bytes: Vec<u8>,
    length: usize,
}

impl NullBitMap {
    /// Keeps the first `length` bits.
    fn truncate(&mut self, length: usize) {
        self.bytes.truncate(length.div_ceil(u8::BITS as usize));
        let bit_offset = length % (u8::BITS as usize);
        if bit_offset != 0
            && let Some(last) = self.bytes.last_mut()
        {
            *last &= (1 << bit_offset) - 1;
        }
        self.length = length;
    }

    fn push(&mut self, is_null: IsNull) {
        let byte_index = self.length / (u8::BITS as usize);
        let bit_offset = self.length % (u8::BITS as usize);

        if bit_offset == 0 {
            self.bytes.push(0);
        }

        self.bytes[byte_index] |= u8::from(is_null.is_null()) << bit_offset;
        self.length += 1;
    }
}

impl Deref for NullBitMap {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        &self.bytes
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn null_bit_map_should_push_is_null() {
        let mut bit_map = NullBitMap::default();

        bit_map.push(IsNull::Yes);
        bit_map.push(IsNull::No);
        bit_map.push(IsNull::Yes);
        bit_map.push(IsNull::No);
        bit_map.push(IsNull::Yes);
        bit_map.push(IsNull::No);
        bit_map.push(IsNull::Yes);
        bit_map.push(IsNull::No);
        bit_map.push(IsNull::Yes);

        assert_eq!([0b01010101, 0b1].as_slice(), bit_map.deref());
    }

    #[test]
    fn null_bit_map_truncate_keeps_the_first_bits() {
        let mut bit_map = NullBitMap::default();
        for _ in 0..10 {
            bit_map.push(IsNull::Yes);
        }

        bit_map.truncate(3);
        assert_eq!([0b111].as_slice(), bit_map.deref());

        bit_map.push(IsNull::No);
        bit_map.push(IsNull::Yes);
        assert_eq!([0b10111].as_slice(), bit_map.deref());

        bit_map.truncate(0);
        assert!(bit_map.deref().is_empty());
    }
}
