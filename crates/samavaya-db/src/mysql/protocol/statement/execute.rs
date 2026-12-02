// Ported from SQLx: sqlx-mysql/src/protocol/statement/execute.rs

use crate::mysql::MySqlArguments;
use crate::mysql::io::ProtocolEncode;
use crate::mysql::protocol::Capabilities;
use crate::mysql::protocol::text::ColumnFlags;
use bytes::{BufMut, BytesMut};

// https://dev.mysql.com/doc/dev/mysql-server/8.0.12/page_protocol_com_stmt_execute.html

#[derive(Debug)]
pub struct Execute<'q> {
    pub statement: u32,
    pub arguments: &'q MySqlArguments,
}

impl ProtocolEncode<Capabilities> for Execute<'_> {
    fn encode_with(&self, buf: &mut BytesMut, _: Capabilities) -> Result<(), crate::Error> {
        buf.put_u8(0x17); // COM_STMT_EXECUTE
        buf.extend(&self.statement.to_le_bytes());
        buf.put_u8(0); // NO_CURSOR
        buf.extend(&1_u32.to_le_bytes()); // iterations (always 1): int<4>

        if !self.arguments.types.is_empty() {
            buf.extend_from_slice(&self.arguments.null_bitmap);
            buf.put_u8(1); // send type to server

            for ty in &self.arguments.types {
                buf.put_u8(ty.r#type as u8);

                buf.put_u8(if ty.flags.contains(ColumnFlags::UNSIGNED) {
                    0x80
                } else {
                    0
                });
            }

            buf.extend(&*self.arguments.values);
        }

        Ok(())
    }
}
