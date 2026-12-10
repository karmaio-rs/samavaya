use std::fmt;

#[cfg(feature = "mysql")]
use crate::mysql::MySqlTypeInfo;
#[cfg(feature = "postgres")]
use crate::postgres::PgTypeInfo;
#[cfg(feature = "_sqlite")]
use crate::sqlite::SqliteTypeInfo;
use crate::type_info::TypeInfo;

/// SQL type information for the run-time backend.
///
/// A Rust type's [`Type<Any>`](crate::Type) fills in its SQL type for every enabled backend,
/// because the backend is not known when the value is bound. A value read from a row carries
/// only its own backend's type.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AnyTypeInfo {
    #[cfg(feature = "postgres")]
    pub(crate) postgres: Option<PgTypeInfo>,
    #[cfg(feature = "mysql")]
    pub(crate) mysql: Option<MySqlTypeInfo>,
    #[cfg(feature = "_sqlite")]
    pub(crate) sqlite: Option<SqliteTypeInfo>,
}

impl AnyTypeInfo {
    #[cfg(feature = "postgres")]
    pub(crate) fn from_postgres(info: PgTypeInfo) -> Self {
        #[allow(
            clippy::needless_update,
            reason = "the other backends' fields exist when their features are on"
        )]
        Self {
            postgres: Some(info),
            ..Self::default()
        }
    }

    #[cfg(feature = "mysql")]
    pub(crate) fn from_mysql(info: MySqlTypeInfo) -> Self {
        #[allow(
            clippy::needless_update,
            reason = "the other backends' fields exist when their features are on"
        )]
        Self {
            mysql: Some(info),
            ..Self::default()
        }
    }

    #[cfg(feature = "_sqlite")]
    pub(crate) fn from_sqlite(info: SqliteTypeInfo) -> Self {
        #[allow(
            clippy::needless_update,
            reason = "the other backends' fields exist when their features are on"
        )]
        Self {
            sqlite: Some(info),
            ..Self::default()
        }
    }
}

impl TypeInfo for AnyTypeInfo {
    fn is_null(&self) -> bool {
        #[cfg(feature = "postgres")]
        if let Some(info) = &self.postgres {
            return info.is_null();
        }
        #[cfg(feature = "mysql")]
        if let Some(info) = &self.mysql {
            return info.is_null();
        }
        #[cfg(feature = "_sqlite")]
        if let Some(info) = &self.sqlite {
            return info.is_null();
        }
        false
    }

    fn name(&self) -> &str {
        #[cfg(feature = "postgres")]
        if let Some(info) = &self.postgres {
            return info.name();
        }
        #[cfg(feature = "mysql")]
        if let Some(info) = &self.mysql {
            return info.name();
        }
        #[cfg(feature = "_sqlite")]
        if let Some(info) = &self.sqlite {
            return info.name();
        }
        "UNKNOWN"
    }

    // Compatible when the two agree on a backend both know.
    fn type_compatible(&self, other: &Self) -> bool {
        #[cfg(feature = "postgres")]
        if let (Some(a), Some(b)) = (&self.postgres, &other.postgres) {
            return a.type_compatible(b);
        }
        #[cfg(feature = "mysql")]
        if let (Some(a), Some(b)) = (&self.mysql, &other.mysql) {
            return a.type_compatible(b);
        }
        #[cfg(feature = "_sqlite")]
        if let (Some(a), Some(b)) = (&self.sqlite, &other.sqlite) {
            return a.type_compatible(b);
        }
        false
    }
}

impl fmt::Display for AnyTypeInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}
