// Ported from SQLx: sqlx-postgres/src/types/void.rs

use crate::decode::Decode;
use crate::postgres::error::BoxDynError;
use crate::postgres::types::Type;
use crate::postgres::{PgTypeInfo, PgValueRef, Postgres};

impl Type<Postgres> for () {
    fn type_info() -> PgTypeInfo {
        PgTypeInfo::VOID
    }

    fn compatible(ty: &PgTypeInfo) -> bool {
        // RECORD is here so we can support the empty tuple
        *ty == PgTypeInfo::VOID || *ty == PgTypeInfo::RECORD
    }
}

impl<'r> Decode<'r, Postgres> for () {
    fn decode(_value: PgValueRef<'r>) -> Result<Self, BoxDynError> {
        Ok(())
    }
}
