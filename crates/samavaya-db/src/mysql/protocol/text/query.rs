// Ported from SQLx: sqlx-mysql/src/protocol/text/query.rs

use crate::mysql::io::ProtocolEncode;
use crate::mysql::protocol::Capabilities;
use bytes::{BufMut, BytesMut};

// https://dev.mysql.com/doc/internals/en/com-query.html

#[derive(Debug)]
pub(crate) struct Query<'q>(pub(crate) &'q str);

impl ProtocolEncode<Capabilities> for Query<'_> {
    fn encode_with(&self, buf: &mut BytesMut, _: Capabilities) -> Result<(), crate::Error> {
        buf.put_u8(0x03); // COM_QUERY
        buf.extend(self.0.as_bytes());
        Ok(())
    }
}
