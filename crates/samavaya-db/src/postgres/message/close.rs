// Ported from SQLx: sqlx-postgres/src/message/close.rs

use crate::postgres::io::{PgBufMutExt, PortalId, StatementId};
use crate::postgres::message::{FrontendMessage, FrontendMessageFormat};
use bytes::{BufMut, BytesMut};
use std::num::Saturating;

const CLOSE_PORTAL: u8 = b'P';
const CLOSE_STATEMENT: u8 = b'S';

#[derive(Debug)]
#[allow(dead_code)]
pub enum Close {
    Statement(StatementId),
    Portal(PortalId),
}

impl FrontendMessage for Close {
    const FORMAT: FrontendMessageFormat = FrontendMessageFormat::Close;

    fn body_size_hint(&self) -> Saturating<usize> {
        // Either `CLOSE_PORTAL` or `CLOSE_STATEMENT`
        let mut size = Saturating(1);

        match self {
            Close::Statement(id) => size += id.name_len(),
            Close::Portal(id) => size += id.name_len(),
        }

        size
    }

    fn encode_body(&self, buf: &mut BytesMut) -> Result<(), crate::Error> {
        match self {
            Close::Statement(id) => {
                buf.put_u8(CLOSE_STATEMENT);
                buf.put_statement_name(*id);
            }

            Close::Portal(id) => {
                buf.put_u8(CLOSE_PORTAL);
                buf.put_portal_name(*id);
            }
        }

        Ok(())
    }
}
