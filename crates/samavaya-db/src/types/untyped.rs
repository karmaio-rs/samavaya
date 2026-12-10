//! Text whose SQL type the database infers from where it is used.

/// Text bound without a SQL type, so the database infers the parameter's type from where it is
/// used, as it would for a string literal.
///
/// On Postgres, the parameter is declared without a type and sent as text, so comparing it with
/// a native enum, `citext`, `char(n)`, date or UUID column parses it as that type. A `String`
/// would be bound as `text`, and `status = $1` fails against an enum column. Where nothing gives
/// the parameter a type, as in `concat('%', $1, '%')`, cast it in SQL (`$1::text`). MySQL and
/// SQLite bind it as ordinary text.
///
/// It can only be bound, not decoded.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct Untyped(pub String);

#[cfg(feature = "postgres")]
mod postgres {
    use super::Untyped;
    use crate::encode::{Encode, IsNull};
    use crate::error::BoxDynError;
    use crate::postgres::types::Oid;
    use crate::postgres::{PgArgumentBuffer, PgTypeInfo, Postgres};
    use crate::types::Type;

    impl Type<Postgres> for Untyped {
        /// No type: the server infers it, and the value is sent in text format.
        fn type_info() -> PgTypeInfo {
            PgTypeInfo::with_oid(Oid(0))
        }

        fn compatible(_: &PgTypeInfo) -> bool {
            true
        }
    }

    impl Encode<Postgres> for Untyped {
        fn encode_by_ref(&self, buf: &mut PgArgumentBuffer) -> Result<IsNull, BoxDynError> {
            buf.extend_from_slice(self.0.as_bytes());
            Ok(IsNull::No)
        }
    }
}

#[cfg(feature = "mysql")]
mod mysql {
    use super::Untyped;
    use crate::encode::{Encode, IsNull};
    use crate::error::BoxDynError;
    use crate::mysql::{MySql, MySqlTypeInfo};
    use crate::types::Type;

    impl Type<MySql> for Untyped {
        fn type_info() -> MySqlTypeInfo {
            <str as Type<MySql>>::type_info()
        }

        fn compatible(ty: &MySqlTypeInfo) -> bool {
            <str as Type<MySql>>::compatible(ty)
        }
    }

    impl Encode<MySql> for Untyped {
        fn encode_by_ref(&self, buf: &mut Vec<u8>) -> Result<IsNull, BoxDynError> {
            <&str as Encode<MySql>>::encode_by_ref(&self.0.as_str(), buf)
        }
    }
}

#[cfg(feature = "_sqlite")]
mod sqlite {
    use super::Untyped;
    use crate::encode::{Encode, IsNull};
    use crate::error::BoxDynError;
    use crate::sqlite::{Sqlite, SqliteArgumentsBuffer, SqliteTypeInfo};
    use crate::types::Type;

    impl Type<Sqlite> for Untyped {
        fn type_info() -> SqliteTypeInfo {
            <str as Type<Sqlite>>::type_info()
        }

        fn compatible(ty: &SqliteTypeInfo) -> bool {
            <str as Type<Sqlite>>::compatible(ty)
        }
    }

    impl Encode<Sqlite> for Untyped {
        fn encode_by_ref(&self, buf: &mut SqliteArgumentsBuffer) -> Result<IsNull, BoxDynError> {
            <String as Encode<Sqlite>>::encode_by_ref(&self.0, buf)
        }
    }
}
