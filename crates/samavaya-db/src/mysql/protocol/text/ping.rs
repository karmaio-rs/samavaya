// Ported from SQLx: sqlx-mysql/src/protocol/text/ping.rs

use crate::mysql::io::ProtocolEncode;
use crate::mysql::protocol::Capabilities;
use bytes::{BufMut, BytesMut};

// https://dev.mysql.com/doc/internals/en/com-ping.html

#[derive(Debug)]
pub(crate) struct Ping;

impl ProtocolEncode<Capabilities> for Ping {
    fn encode_with(&self, buf: &mut BytesMut, _: Capabilities) -> Result<(), crate::Error> {
        buf.put_u8(0x0e); // COM_PING
        Ok(())
    }
}
