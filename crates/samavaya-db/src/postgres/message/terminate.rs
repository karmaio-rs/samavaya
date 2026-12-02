// Ported from SQLx: sqlx-postgres/src/message/terminate.rs

use crate::Error;
use crate::postgres::message::{FrontendMessage, FrontendMessageFormat};
use bytes::BytesMut;
use std::num::Saturating;

pub struct Terminate;

impl FrontendMessage for Terminate {
    const FORMAT: FrontendMessageFormat = FrontendMessageFormat::Terminate;

    #[inline(always)]
    fn body_size_hint(&self) -> Saturating<usize> {
        Saturating(0)
    }

    #[inline(always)]
    fn encode_body(&self, _buf: &mut BytesMut) -> Result<(), Error> {
        Ok(())
    }
}
