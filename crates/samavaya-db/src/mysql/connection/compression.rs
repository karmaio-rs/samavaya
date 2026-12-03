//! The zlib compressed protocol (decision 0006). Not in SQLx.
//!
//! Once negotiated, every MySQL packet travels inside compressed frames, each with a 7-byte
//! header: the payload length (3 bytes), a sequence id of its own (1 byte), and the length
//! before compression (3 bytes, or 0 if the payload was sent uncompressed). Frames and packets
//! do not line up: one frame may carry several packets, and one packet may span several frames.
//!
//! <https://dev.mysql.com/doc/dev/mysql-server/latest/page_protocol_basic_compression.html>

use std::io::Write;

use bytes::{Buf, BufMut, BytesMut};
use flate2::write::ZlibEncoder;
use flate2::{Compression, Decompress, FlushDecompress, Status};

use crate::error::Error;

/// The length of a compressed frame header.
const HEADER_LEN: usize = 7;

/// The largest payload, compressed or not, one frame carries: a 3-byte length.
const MAX_FRAME_LEN: usize = 0xFF_FF_FF;

/// Payloads shorter than this are sent uncompressed, as libmysqlclient does: compressing them
/// costs more than it saves.
const MIN_COMPRESS_LEN: usize = 50;

/// Unwraps received frames. It lives in the codec, so frames and the packet bytes taken from
/// them survive a dropped receive.
#[derive(Default)]
pub(crate) struct Inflater {
    /// Packet bytes unwrapped from frames and not yet decoded.
    pub(crate) plain: BytesMut,
    /// The sequence id of the last frame received.
    pub(crate) sequence_id: u8,
}

impl Inflater {
    /// Unwraps the next frame of `raw` into [`plain`](Self::plain). Returns `false` if the frame
    /// has not fully arrived, after reserving room for the rest of it.
    pub(crate) fn read_frame(&mut self, raw: &mut BytesMut) -> Result<bool, Error> {
        let Some(header) = raw.get(..HEADER_LEN) else {
            raw.reserve(HEADER_LEN - raw.len());
            return Ok(false);
        };

        let payload_len = u24(&header[0..3]);
        let sequence_id = header[3];
        let plain_len = u24(&header[4..7]);

        if raw.len() < HEADER_LEN + payload_len {
            raw.reserve(HEADER_LEN + payload_len - raw.len());
            return Ok(false);
        }

        raw.advance(HEADER_LEN);
        let payload = raw.split_to(payload_len);
        self.sequence_id = sequence_id;

        if plain_len == 0 {
            self.plain.extend_from_slice(&payload);
            return Ok(true);
        }

        // The declared length bounds the output, so a hostile frame cannot inflate without limit.
        let start = self.plain.len();
        self.plain.resize(start + plain_len, 0);
        let mut inflater = Decompress::new(true);
        let status = inflater
            .decompress(&payload, &mut self.plain[start..], FlushDecompress::Finish)
            .map_err(|error| err_protocol!("invalid compressed frame: {error}"));

        let complete = matches!(status, Ok(Status::StreamEnd))
            && inflater.total_out() == plain_len as u64
            && inflater.total_in() == payload_len as u64;
        if !complete {
            self.plain.truncate(start);
            status?;
            return Err(err_protocol!(
                "compressed frame does not inflate to its declared {plain_len} bytes"
            ));
        }

        Ok(true)
    }
}

/// Compresses outgoing packets. Packets are written to [`staging`](Self::staging) and wrapped
/// into frames when the stream flushes.
#[derive(Default)]
pub(crate) struct Deflater {
    /// Packets written since the last flush.
    pub(crate) staging: BytesMut,
    /// The sequence id of the next frame sent.
    pub(crate) sequence_id: u8,
}

impl Deflater {
    /// Wraps the staged packets into frames appended to `out`.
    ///
    /// This runs synchronously before a flush, so a dropped flush cannot leave packets half
    /// wrapped.
    pub(crate) fn seal(&mut self, out: &mut BytesMut) {
        while !self.staging.is_empty() {
            let len = self.staging.len().min(MAX_FRAME_LEN);
            let chunk = self.staging.split_to(len);
            write_frame(out, &chunk, self.sequence_id);
            self.sequence_id = self.sequence_id.wrapping_add(1);
        }
    }
}

/// Appends one frame carrying `chunk`, compressed unless that would not make it smaller.
fn write_frame(out: &mut BytesMut, chunk: &[u8], sequence_id: u8) {
    let header_at = out.len();

    if chunk.len() >= MIN_COMPRESS_LEN {
        out.put_bytes(0, HEADER_LEN);
        let mut encoder = ZlibEncoder::new((&mut *out).writer(), Compression::default());
        // Writing to memory cannot fail.
        encoder.write_all(chunk).expect("compressing into memory");
        encoder.finish().expect("compressing into memory");

        let compressed_len = out.len() - header_at - HEADER_LEN;
        if compressed_len < chunk.len() {
            put_header(&mut out[header_at..], compressed_len, sequence_id, chunk.len());
            return;
        }

        // Incompressible: send it as is, which also keeps the length within 3 bytes.
        out.truncate(header_at);
    }

    out.put_bytes(0, HEADER_LEN);
    put_header(&mut out[header_at..], chunk.len(), sequence_id, 0);
    out.extend_from_slice(chunk);
}

fn put_header(header: &mut [u8], payload_len: usize, sequence_id: u8, plain_len: usize) {
    header[0..3].copy_from_slice(&u24_bytes(payload_len));
    header[3] = sequence_id;
    header[4..7].copy_from_slice(&u24_bytes(plain_len));
}

fn u24(bytes: &[u8]) -> usize {
    usize::from(bytes[0]) | (usize::from(bytes[1]) << 8) | (usize::from(bytes[2]) << 16)
}

fn u24_bytes(value: usize) -> [u8; 3] {
    debug_assert!(value <= MAX_FRAME_LEN);
    let bytes = u32::try_from(value)
        .expect("frame lengths fit in 3 bytes")
        .to_le_bytes();
    [bytes[0], bytes[1], bytes[2]]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sealed(packets: &[u8]) -> BytesMut {
        let mut deflater = Deflater::default();
        deflater.staging.extend_from_slice(packets);
        let mut out = BytesMut::new();
        deflater.seal(&mut out);
        out
    }

    fn inflate_all(mut raw: BytesMut) -> (BytesMut, usize) {
        let mut inflater = Inflater::default();
        let mut frames = 0;
        while inflater.read_frame(&mut raw).expect("frame") {
            frames += 1;
        }
        assert!(raw.is_empty());
        (inflater.plain, frames)
    }

    /// Bytes that zlib cannot shrink.
    fn noise(len: usize) -> Vec<u8> {
        let mut state = 0x2545_f491_u32;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state.to_le_bytes()[0]
            })
            .collect()
    }

    #[test]
    fn small_payloads_are_sent_uncompressed() {
        let raw = sealed(b"short");
        assert_eq!(&raw[..HEADER_LEN], &[5, 0, 0, 0, 0, 0, 0]);
        assert_eq!(inflate_all(raw).0, &b"short"[..]);
    }

    #[test]
    fn compressible_payloads_shrink_and_round_trip() {
        let payload = b"SELECT * FROM users WHERE name = 'x'; ".repeat(100);
        let raw = sealed(&payload);
        assert!(raw.len() < payload.len() / 4, "{} bytes", raw.len());
        assert_eq!(u24(&raw[4..7]), payload.len());
        assert_eq!(inflate_all(raw).0, payload);
    }

    #[test]
    fn incompressible_payloads_are_sent_as_is() {
        let payload = noise(4096);
        let raw = sealed(&payload);
        assert_eq!(u24(&raw[4..7]), 0);
        assert_eq!(inflate_all(raw).0, payload);
    }

    #[test]
    fn large_payloads_span_several_frames() {
        let payload = noise(MAX_FRAME_LEN + 10);
        let mut deflater = Deflater::default();
        deflater.staging.extend_from_slice(&payload);
        let mut out = BytesMut::new();
        deflater.seal(&mut out);
        assert_eq!(deflater.sequence_id, 2);

        let (plain, frames) = inflate_all(out);
        assert_eq!(frames, 2);
        assert_eq!(plain, payload);
    }

    #[test]
    fn a_frame_is_unwrapped_once_it_has_fully_arrived() {
        let payload = b"abcdefgh".repeat(20);
        let raw = sealed(&payload);

        // Delivered in two reads, as if a receive was dropped between them.
        let mut inflater = Inflater::default();
        let mut buf = BytesMut::from(&raw[..10]);
        assert!(!inflater.read_frame(&mut buf).expect("frame"));
        assert!(inflater.plain.is_empty());
        buf.extend_from_slice(&raw[10..]);
        assert!(inflater.read_frame(&mut buf).expect("frame"));
        assert_eq!(inflater.plain, payload);
    }

    #[test]
    fn frames_that_lie_about_their_length_are_rejected() {
        let payload = b"abcdefgh".repeat(20);
        let mut raw = sealed(&payload);
        // Claim one byte more than the payload inflates to.
        let lie = u24_bytes(payload.len() + 1);
        raw[4..7].copy_from_slice(&lie);
        assert!(Inflater::default().read_frame(&mut raw).is_err());

        let mut garbage = BytesMut::new();
        garbage.extend_from_slice(&[4, 0, 0, 0, 100, 0, 0, 1, 2, 3, 4]);
        assert!(Inflater::default().read_frame(&mut garbage).is_err());
    }
}
