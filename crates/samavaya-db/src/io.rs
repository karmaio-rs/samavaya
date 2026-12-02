// Ported from SQLx: sqlx-core/src/io/mod.rs

//! Encoding and decoding helpers for wire protocols.
//!
//! Outbound messages are encoded straight into the socket's write buffer, a [`BytesMut`], rather
//! than into a `Vec<u8>` as upstream does, so a message is never copied before it is written.

use std::str::from_utf8;

use bytes::{Buf, BufMut, Bytes, BytesMut};
use memchr::memchr;

use crate::error::Error;

/// Reads protocol primitives from received bytes.
pub(crate) trait BufExt: Buf {
    /// Reads a nul-terminated byte sequence.
    fn get_bytes_nul(&mut self) -> Result<Bytes, Error>;

    /// Reads a byte sequence of the exact length.
    #[cfg_attr(not(feature = "mysql"), expect(dead_code, reason = "used by the MySQL protocol"))]
    fn get_bytes(&mut self, len: usize) -> Bytes;

    /// Reads a nul-terminated string.
    fn get_str_nul(&mut self) -> Result<String, Error>;

    /// Reads a string of the exact length.
    #[cfg_attr(not(feature = "mysql"), expect(dead_code, reason = "used by the MySQL protocol"))]
    fn get_str(&mut self, len: usize) -> Result<String, Error>;
}

impl BufExt for Bytes {
    fn get_bytes_nul(&mut self) -> Result<Bytes, Error> {
        let nul = memchr(b'\0', self).ok_or_else(|| err_protocol!("expected NUL in byte sequence"))?;

        let v = self.slice(0..nul);

        self.advance(nul + 1);

        Ok(v)
    }

    fn get_bytes(&mut self, len: usize) -> Bytes {
        let v = self.slice(..len);
        self.advance(len);

        v
    }

    fn get_str_nul(&mut self) -> Result<String, Error> {
        self.get_bytes_nul().and_then(|bytes| {
            from_utf8(&bytes)
                .map(ToOwned::to_owned)
                .map_err(|err| err_protocol!("{}", err))
        })
    }

    fn get_str(&mut self, len: usize) -> Result<String, Error> {
        let v = from_utf8(&self[..len])
            .map_err(|err| err_protocol!("{}", err))
            .map(ToOwned::to_owned)?;

        self.advance(len);

        Ok(v)
    }
}

/// Writes protocol primitives.
pub(crate) trait BufMutExt: BufMut {
    /// Writes `s` followed by a nul byte.
    fn put_str_nul(&mut self, s: &str);
}

impl BufMutExt for Vec<u8> {
    fn put_str_nul(&mut self, s: &str) {
        self.extend(s.as_bytes());
        self.push(0);
    }
}

impl BufMutExt for BytesMut {
    fn put_str_nul(&mut self, s: &str) {
        self.extend_from_slice(s.as_bytes());
        self.put_u8(0);
    }
}

/// A value that can be encoded as a protocol message.
pub(crate) trait ProtocolEncode<Context = ()> {
    /// Encodes `self` into `buf` with no context.
    #[cfg_attr(
        not(feature = "postgres"),
        expect(dead_code, reason = "used by the Postgres protocol")
    )]
    fn encode(&self, buf: &mut BytesMut) -> Result<(), Error>
    where
        Self: ProtocolEncode<()>,
    {
        self.encode_with(buf, ())
    }

    /// Encodes `self` into `buf`.
    fn encode_with(&self, buf: &mut BytesMut, context: Context) -> Result<(), Error>;
}

impl<C> ProtocolEncode<C> for &'_ [u8] {
    fn encode_with(&self, buf: &mut BytesMut, _context: C) -> Result<(), Error> {
        buf.extend_from_slice(self);
        Ok(())
    }
}

/// A value that can be decoded from a protocol message.
pub(crate) trait ProtocolDecode<'de, Context = ()>
where
    Self: Sized,
{
    /// Decodes a value from `buf` with no context.
    #[cfg_attr(
        not(feature = "postgres"),
        allow(dead_code, reason = "used by Postgres, and by MySQL only in some builds")
    )]
    fn decode(buf: Bytes) -> Result<Self, Error>
    where
        Self: ProtocolDecode<'de, ()>,
    {
        Self::decode_with(buf, ())
    }

    /// Decodes a value from `buf`.
    fn decode_with(buf: Bytes, context: Context) -> Result<Self, Error>;
}

impl ProtocolDecode<'_> for Bytes {
    fn decode_with(buf: Bytes, _: ()) -> Result<Self, Error> {
        Ok(buf)
    }
}

impl ProtocolDecode<'_> for () {
    fn decode_with(_: Bytes, _: ()) -> Result<(), Error> {
        Ok(())
    }
}
