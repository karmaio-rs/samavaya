// Ported from SQLx: sqlx-mysql/src/protocol/text/quit.rs

use crate::mysql::io::ProtocolEncode;
use crate::mysql::protocol::Capabilities;
use bytes::{BufMut, BytesMut};

// https://dev.mysql.com/doc/internals/en/com-quit.html

#[derive(Debug)]
pub(crate) struct Quit;

impl ProtocolEncode<Capabilities> for Quit {
    fn encode_with(&self, buf: &mut BytesMut, _: Capabilities) -> Result<(), crate::Error> {
        buf.put_u8(0x01); // COM_QUIT
        Ok(())
    }
}
