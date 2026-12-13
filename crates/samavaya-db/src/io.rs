// Ported from SQLx: sqlx-core/src/io/mod.rs

//! Encoding and decoding helpers for wire protocols.
//!
//! Outbound messages are encoded straight into the socket's write buffer, a [`BytesMut`], rather
//! than into a `Vec<u8>` as upstream does, so a message is never copied before it is written.

use std::str::from_utf8;

use bytes::{Buf, BufMut, Bytes, BytesMut};

use crate::error::Error;

/// Lowercase hexadecimal text for `bytes`.
#[cfg_attr(not(feature = "postgres"), allow(dead_code, reason = "used by Postgres and tests"))]
pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        text.push(char::from(DIGITS[usize::from(byte >> 4)]));
        text.push(char::from(DIGITS[usize::from(byte & 0xf)]));
    }
    text
}

/// The bytes hexadecimal text spells, in either case.
#[cfg_attr(not(feature = "postgres"), allow(dead_code, reason = "used by Postgres and tests"))]
pub(crate) fn hex_decode(text: &[u8]) -> Result<Vec<u8>, crate::error::BoxDynError> {
    fn digit(c: u8) -> Result<u8, crate::error::BoxDynError> {
        char::from(c)
            .to_digit(16)
            .map(|d| d as u8)
            .ok_or_else(|| format!("invalid hexadecimal digit {:?}", char::from(c)).into())
    }

    let (pairs, []) = text.as_chunks::<2>() else {
        return Err("hexadecimal text has an odd number of digits".into());
    };
    pairs
        .iter()
        .map(|&[high, low]| Ok((digit(high)? << 4) | digit(low)?))
        .collect()
}

/// Parses the unsigned decimal number at the start of `text`, as protocols send counts and
/// positions, ignoring what follows it, such as a terminating NUL. `None` if it has no digits.
#[cfg(feature = "postgres")]
pub(crate) fn parse_ascii<T: std::str::FromStr>(text: &[u8]) -> Option<T> {
    let digits = text.iter().take_while(|b| b.is_ascii_digit()).count();
    from_utf8(&text[..digits]).ok()?.parse().ok()
}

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
        let nul = self
            .iter()
            .position(|&b| b == b'\0')
            .ok_or_else(|| err_protocol!("expected NUL in byte sequence"))?;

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

#[cfg(test)]
mod helper_tests {
    use super::{hex_decode, hex_encode};

    #[test]
    fn hex_round_trips_and_reads_either_case() {
        assert_eq!(hex_encode(&[0x00, 0x7f, 0xab, 0xff]), "007fabff");
        assert_eq!(hex_decode(b"007fABff").unwrap(), [0x00, 0x7f, 0xab, 0xff]);
        assert!(hex_decode(b"abc").is_err());
        assert!(hex_decode(b"zz").is_err());
    }

    #[cfg(feature = "postgres")]
    #[test]
    fn parse_ascii_reads_the_leading_digits() {
        use super::parse_ascii;

        assert_eq!(parse_ascii::<u64>(b"4096"), Some(4096));
        assert_eq!(parse_ascii::<u64>(b"12\0"), Some(12));
        assert_eq!(parse_ascii::<u64>(b""), None);
        assert_eq!(parse_ascii::<u64>(b"x1"), None);
    }
}
