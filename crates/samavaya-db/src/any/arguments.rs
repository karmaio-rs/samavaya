use std::fmt::{self, Write};

use crate::any::{Any, AnyKind, AnyTypeInfo};
use crate::arguments::Arguments;
use crate::database::Database;
use crate::encode::{Encode, IsNull};
use crate::error::BoxDynError;
#[cfg(feature = "mysql")]
use crate::mysql::{MySql, MySqlArguments};
#[cfg(feature = "postgres")]
use crate::postgres::{PgArguments, Postgres};
#[cfg(feature = "_sqlite")]
use crate::sqlite::{Sqlite, SqliteArguments};
use crate::types::Type;

/// Arguments for the run-time backend.
///
/// Holds the concrete arguments of each backend they may run on. A query built for a known
/// backend ([`AnyArguments::for_kind`]) encodes only into that backend's arguments.
/// [`Default`] encodes into every enabled backend's, for raw SQL whose connection is not known
/// yet.
#[derive(Debug, Clone)]
pub struct AnyArguments {
    #[cfg(feature = "postgres")]
    pub(crate) postgres: Option<PgArguments>,
    #[cfg(feature = "mysql")]
    pub(crate) mysql: Option<MySqlArguments>,
    #[cfg(feature = "_sqlite")]
    pub(crate) sqlite: Option<SqliteArguments>,
}

impl Default for AnyArguments {
    fn default() -> Self {
        Self {
            #[cfg(feature = "postgres")]
            postgres: Some(PgArguments::default()),
            #[cfg(feature = "mysql")]
            mysql: Some(MySqlArguments::default()),
            #[cfg(feature = "_sqlite")]
            sqlite: Some(SqliteArguments::default()),
        }
    }
}

impl AnyArguments {
    /// Arguments that encode only for `kind`.
    pub fn for_kind(kind: AnyKind) -> Self {
        Self {
            #[cfg(feature = "postgres")]
            postgres: matches!(kind, AnyKind::Postgres).then(PgArguments::default),
            #[cfg(feature = "mysql")]
            mysql: matches!(kind, AnyKind::MySql).then(MySqlArguments::default),
            #[cfg(feature = "_sqlite")]
            sqlite: matches!(kind, AnyKind::Sqlite).then(SqliteArguments::default),
        }
    }

    /// The only backend these arguments encode for, if there is exactly one.
    fn single_kind(&self) -> Option<AnyKind> {
        let mut kind = None;
        let mut count = 0;
        #[cfg(feature = "postgres")]
        if self.postgres.is_some() {
            kind = Some(AnyKind::Postgres);
            count += 1;
        }
        #[cfg(feature = "mysql")]
        if self.mysql.is_some() {
            kind = Some(AnyKind::MySql);
            count += 1;
        }
        #[cfg(feature = "_sqlite")]
        if self.sqlite.is_some() {
            kind = Some(AnyKind::Sqlite);
            count += 1;
        }
        if count == 1 { kind } else { None }
    }

    fn checkpoint(&self) -> Checkpoint {
        Checkpoint {
            #[cfg(feature = "postgres")]
            postgres: self.postgres.as_ref().map(PgArguments::checkpoint),
            #[cfg(feature = "mysql")]
            mysql: self.mysql.as_ref().map(MySqlArguments::checkpoint),
            #[cfg(feature = "_sqlite")]
            sqlite: self.sqlite.as_ref().map(SqliteArguments::checkpoint),
        }
    }

    fn rollback(&mut self, checkpoint: Checkpoint) {
        #[cfg(feature = "postgres")]
        if let (Some(arguments), Some(mark)) = (&mut self.postgres, checkpoint.postgres) {
            arguments.rollback(mark);
        }
        #[cfg(feature = "mysql")]
        if let (Some(arguments), Some(mark)) = (&mut self.mysql, checkpoint.mysql) {
            arguments.rollback(mark);
        }
        #[cfg(feature = "_sqlite")]
        if let (Some(arguments), Some(mark)) = (&mut self.sqlite, checkpoint.sqlite) {
            arguments.rollback(mark);
        }
        let _ = checkpoint;
    }

    /// Adds a `NULL` typed as `ty` for each backend.
    fn add_null(&mut self, ty: AnyTypeInfo) -> Result<(), BoxDynError> {
        #[cfg(feature = "postgres")]
        if let Some(arguments) = &mut self.postgres {
            arguments.add(TypedNull::<Postgres>(
                ty.postgres.clone().unwrap_or(crate::postgres::PgTypeInfo::UNKNOWN),
            ))?;
        }
        #[cfg(feature = "mysql")]
        if let Some(arguments) = &mut self.mysql {
            arguments.add(TypedNull::<MySql>(
                ty.mysql.clone().unwrap_or_else(crate::mysql::MySqlTypeInfo::null),
            ))?;
        }
        #[cfg(feature = "_sqlite")]
        if let Some(arguments) = &mut self.sqlite {
            arguments.add(TypedNull::<Sqlite>(
                ty.sqlite.clone().unwrap_or_else(crate::sqlite::SqliteTypeInfo::null),
            ))?;
        }
        let _ = ty;
        Ok(())
    }
}

impl Arguments for AnyArguments {
    type Database = Any;

    fn reserve(&mut self, additional: usize, size: usize) {
        #[cfg(feature = "postgres")]
        if let Some(arguments) = &mut self.postgres {
            arguments.reserve(additional, size);
        }
        #[cfg(feature = "mysql")]
        if let Some(arguments) = &mut self.mysql {
            arguments.reserve(additional, size);
        }
        #[cfg(feature = "_sqlite")]
        if let Some(arguments) = &mut self.sqlite {
            arguments.reserve(additional, size);
        }
    }

    fn add<T>(&mut self, value: T) -> Result<(), BoxDynError>
    where
        T: Encode<Any> + Type<Any>,
    {
        // `Encode<Any>` impls add the value to each concrete backend's arguments themselves. A
        // `None` goes through the generic `Option` impl, which writes nothing and reports
        // `IsNull::Yes`, so the typed `NULL` is added here.
        // SPIKE FINDING: this is why `AnyTypeInfo` carries every backend's type at once.
        let checkpoint = self.checkpoint();
        let before = self.len();
        let result = match value.encode_by_ref(self) {
            Ok(is_null) if is_null.is_null() && self.len() == before => {
                self.add_null(value.produces().unwrap_or_else(T::type_info))
            }
            Ok(_) => Ok(()),
            Err(error) => Err(error),
        };
        // A value may encode for one backend and fail for another, leaving their arguments out
        // of step.
        if result.is_err() {
            self.rollback(checkpoint);
        }
        result
    }

    fn len(&self) -> usize {
        #[cfg(feature = "postgres")]
        if let Some(arguments) = &self.postgres {
            return arguments.len();
        }
        #[cfg(feature = "mysql")]
        if let Some(arguments) = &self.mysql {
            return arguments.len();
        }
        #[cfg(feature = "_sqlite")]
        if let Some(arguments) = &self.sqlite {
            return arguments.len();
        }
        0
    }

    fn format_placeholder<W: Write>(&self, writer: &mut W) -> fmt::Result {
        match self.single_kind() {
            #[cfg(feature = "postgres")]
            Some(AnyKind::Postgres) => self.postgres.as_ref().map_or(Ok(()), |a| a.format_placeholder(writer)),
            _ => writer.write_str("?"),
        }
    }
}

/// The end of each backend's arguments, to roll back to.
struct Checkpoint {
    #[cfg(feature = "postgres")]
    postgres: Option<crate::postgres::arguments::PgArgumentsCheckpoint>,
    #[cfg(feature = "mysql")]
    mysql: Option<crate::mysql::arguments::MySqlArgumentsCheckpoint>,
    #[cfg(feature = "_sqlite")]
    sqlite: Option<usize>,
}

/// A `NULL` with an explicit SQL type.
struct TypedNull<DB: Database>(DB::TypeInfo);

impl<DB: Database> Encode<DB> for TypedNull<DB> {
    fn encode_by_ref(&self, _: &mut DB::ArgumentBuffer) -> Result<IsNull, BoxDynError> {
        Ok(IsNull::Yes)
    }

    fn produces(&self) -> Option<DB::TypeInfo> {
        Some(self.0.clone())
    }
}

#[cfg(feature = "postgres")]
impl Type<Postgres> for TypedNull<Postgres> {
    fn type_info() -> crate::postgres::PgTypeInfo {
        crate::postgres::PgTypeInfo::UNKNOWN
    }
}

#[cfg(feature = "mysql")]
impl Type<MySql> for TypedNull<MySql> {
    fn type_info() -> crate::mysql::MySqlTypeInfo {
        crate::mysql::MySqlTypeInfo::null()
    }
}

#[cfg(feature = "_sqlite")]
impl Type<Sqlite> for TypedNull<Sqlite> {
    fn type_info() -> crate::sqlite::SqliteTypeInfo {
        crate::sqlite::SqliteTypeInfo::null()
    }
}

macro_rules! impl_concrete_arguments {
    ($feature:literal, $kind:ident, $field:ident, $args:ty, $into:ident) => {
        #[cfg(feature = $feature)]
        impl From<$args> for AnyArguments {
            fn from(arguments: $args) -> Self {
                let mut any = Self::for_kind(AnyKind::$kind);
                any.$field = Some(arguments);
                any
            }
        }

        #[cfg(feature = $feature)]
        impl AnyArguments {
            #[doc = concat!("The `", stringify!($args), "` inside, if these arguments encode for that backend.")]
            pub fn $into(self) -> Option<$args> {
                self.$field
            }
        }
    };
}

impl_concrete_arguments!("postgres", Postgres, postgres, PgArguments, into_postgres);
impl_concrete_arguments!("mysql", MySql, mysql, MySqlArguments, into_mysql);
impl_concrete_arguments!("_sqlite", Sqlite, sqlite, SqliteArguments, into_sqlite);

#[cfg(test)]
mod tests {
    use super::*;

    /// Encodes for every backend but the last one enabled, which rejects it.
    struct FailsOnLast;

    impl Type<Any> for FailsOnLast {
        fn type_info() -> AnyTypeInfo {
            <i64 as Type<Any>>::type_info()
        }
    }

    impl Encode<Any> for FailsOnLast {
        fn encode_by_ref(&self, buf: &mut AnyArguments) -> Result<IsNull, BoxDynError> {
            let mut present = 0;
            #[cfg(feature = "postgres")]
            if let Some(arguments) = &mut buf.postgres {
                arguments.add(1_i64)?;
                present += 1;
            }
            #[cfg(feature = "mysql")]
            if let Some(arguments) = &mut buf.mysql {
                arguments.add(1_i64)?;
                present += 1;
            }
            #[cfg(feature = "_sqlite")]
            if let Some(arguments) = &mut buf.sqlite {
                arguments.add(1_i64)?;
                present += 1;
            }
            let _ = present;
            Err("rejected by the last backend".into())
        }
    }

    fn lengths(arguments: &AnyArguments) -> Vec<usize> {
        let mut lengths = Vec::new();
        #[cfg(feature = "postgres")]
        lengths.extend(arguments.postgres.as_ref().map(|a| a.len()));
        #[cfg(feature = "mysql")]
        lengths.extend(arguments.mysql.as_ref().map(|a| a.len()));
        #[cfg(feature = "_sqlite")]
        lengths.extend(arguments.sqlite.as_ref().map(|a| a.len()));
        lengths
    }

    #[test]
    fn a_failed_value_is_rolled_back_for_every_backend() {
        let mut arguments = AnyArguments::default();
        arguments.add(7_i64).unwrap();
        arguments.add(None::<String>).unwrap();

        assert!(arguments.add(FailsOnLast).is_err());
        assert!(lengths(&arguments).iter().all(|&n| n == 2), "{:?}", lengths(&arguments));

        // The arguments stay usable.
        arguments.add("after").unwrap();
        assert!(lengths(&arguments).iter().all(|&n| n == 3), "{:?}", lengths(&arguments));
    }

    #[test]
    fn a_none_is_bound_as_a_typed_null() {
        let mut arguments = AnyArguments::default();
        arguments.add(None::<i64>).unwrap();
        arguments.add(Some(5_i64)).unwrap();
        assert!(lengths(&arguments).iter().all(|&n| n == 2), "{:?}", lengths(&arguments));
        #[cfg(feature = "postgres")]
        assert_eq!(
            arguments.postgres.as_ref().unwrap().types[0],
            <i64 as Type<Postgres>>::type_info()
        );
    }
}
