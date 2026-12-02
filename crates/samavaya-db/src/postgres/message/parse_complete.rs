// Ported from SQLx: sqlx-postgres/src/message/parse_complete.rs

use crate::Error;
use crate::postgres::message::{BackendMessage, BackendMessageFormat};
use bytes::Bytes;

pub struct ParseComplete;

impl BackendMessage for ParseComplete {
    const FORMAT: BackendMessageFormat = BackendMessageFormat::ParseComplete;

    fn decode_body(_bytes: Bytes) -> Result<Self, Error> {
        Ok(ParseComplete)
    }
}
