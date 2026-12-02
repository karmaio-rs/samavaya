// Ported from SQLx: sqlx-mysql/src/protocol/statement/stmt_close.rs

use crate::mysql::io::ProtocolEncode;
use crate::mysql::protocol::Capabilities;
use bytes::{BufMut, BytesMut};

// https://dev.mysql.com/doc/internals/en/com-stmt-close.html

#[derive(Debug)]
pub struct StmtClose {
    pub statement: u32,
}

impl ProtocolEncode<Capabilities> for StmtClose {
    fn encode_with(&self, buf: &mut BytesMut, _: Capabilities) -> Result<(), crate::Error> {
        buf.put_u8(0x19); // COM_STMT_CLOSE
        buf.extend(&self.statement.to_le_bytes());
        Ok(())
    }
}
