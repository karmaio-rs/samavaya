// Ported from SQLx: sqlx-postgres/src/message/sync.rs

use crate::Error;
use crate::postgres::message::{FrontendMessage, FrontendMessageFormat};
use bytes::BytesMut;
use std::num::Saturating;

#[derive(Debug)]
pub struct Sync;

impl FrontendMessage for Sync {
    const FORMAT: FrontendMessageFormat = FrontendMessageFormat::Sync;

    #[inline(always)]
    fn body_size_hint(&self) -> Saturating<usize> {
        Saturating(0)
    }

    #[inline(always)]
    fn encode_body(&self, _buf: &mut BytesMut) -> Result<(), Error> {
        Ok(())
    }
}
