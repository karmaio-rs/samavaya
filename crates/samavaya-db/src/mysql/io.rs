// Ported from SQLx: sqlx-mysql/src/io/mod.rs

mod buf;
mod buf_mut;

pub use buf::MySqlBufExt;
pub use buf_mut::MySqlBufMutExt;

pub(crate) use crate::io::*;
