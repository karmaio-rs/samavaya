// Ported from SQLx: sqlx-mysql/src/protocol/statement/prepare.rs

use crate::mysql::io::ProtocolEncode;
use crate::mysql::protocol::Capabilities;
use bytes::{BufMut, BytesMut};

// https://dev.mysql.com/doc/internals/en/com-stmt-prepare.html#packet-COM_STMT_PREPARE

pub struct Prepare<'a> {
    pub query: &'a str,
}

impl ProtocolEncode<Capabilities> for Prepare<'_> {
    fn encode_with(&self, buf: &mut BytesMut, _: Capabilities) -> Result<(), crate::Error> {
        buf.put_u8(0x16); // COM_STMT_PREPARE
        buf.extend(self.query.as_bytes());
        Ok(())
    }
}
