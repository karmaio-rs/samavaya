//! The backends the ORM runs on, and the SQL dialects they speak.

use std::fmt;

use samavaya_db::Database;
use samavaya_db::error::BoxDynError;

/// The SQL syntax a connection speaks.
///
/// MySQL and MariaDB share a driver but differ in places the compiler cares about, such as
/// `RETURNING`, shared locks and JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Dialect {
    /// PostgreSQL.
    Postgres,
    /// MySQL.
    MySql,
    /// MariaDB.
    MariaDb,
    /// SQLite.
    Sqlite,
}

impl Dialect {
    /// Whether this is MySQL or MariaDB.
    pub(crate) fn is_mysql_family(self) -> bool {
        matches!(self, Dialect::MySql | Dialect::MariaDb)
    }
}

impl fmt::Display for Dialect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Dialect::Postgres => "PostgreSQL",
            Dialect::MySql => "MySQL",
            Dialect::MariaDb => "MariaDB",
            Dialect::Sqlite => "SQLite",
        })
    }
}

/// A backend the ORM runs queries on: one of the drivers, or the run-time `Any` backend
/// ([decision 0008]).
///
/// Sealed: samavaya implements it for its four backends.
///
/// [decision 0008]: https://github.com/karmaio-rs/samavaya/blob/main/docs/decisions/0008-backend-selection.md
pub trait Backend: sealed::Sealed {}

pub(crate) mod sealed {
    use super::*;

    /// What the ORM needs from a backend, kept out of the public API.
    pub trait Sealed: Database {
        /// The dialect `conn` speaks.
        fn dialect(conn: &Self::Connection) -> Dialect;

        /// Empty arguments for a query on `conn`.
        fn arguments(conn: &Self::Connection) -> Self::Arguments;

        /// Binds a string the compiler made, such as a `LIKE` pattern.
        fn bind_text(arguments: &mut Self::Arguments, text: String) -> Result<(), BoxDynError>;
    }
}

/// Implements `Backend` for a driver whose dialect does not depend on the connection.
#[cfg(any(feature = "postgres", feature = "_sqlite"))]
macro_rules! impl_backend {
    ($db:ty, $dialect:expr) => {
        impl Backend for $db {}

        impl sealed::Sealed for $db {
            fn dialect(_: &Self::Connection) -> Dialect {
                $dialect
            }

            fn arguments(_: &Self::Connection) -> Self::Arguments {
                Default::default()
            }

            fn bind_text(arguments: &mut Self::Arguments, text: String) -> Result<(), BoxDynError> {
                samavaya_db::Arguments::add(arguments, text)
            }
        }
    };
}

#[cfg(feature = "postgres")]
impl_backend!(samavaya_db::postgres::Postgres, Dialect::Postgres);

#[cfg(feature = "_sqlite")]
impl_backend!(samavaya_db::sqlite::Sqlite, Dialect::Sqlite);

#[cfg(feature = "mysql")]
impl Backend for samavaya_db::mysql::MySql {}

#[cfg(feature = "mysql")]
impl sealed::Sealed for samavaya_db::mysql::MySql {
    fn dialect(conn: &samavaya_db::mysql::MySqlConnection) -> Dialect {
        if conn.is_mariadb() {
            Dialect::MariaDb
        } else {
            Dialect::MySql
        }
    }

    fn arguments(_: &samavaya_db::mysql::MySqlConnection) -> samavaya_db::mysql::MySqlArguments {
        Default::default()
    }

    fn bind_text(arguments: &mut samavaya_db::mysql::MySqlArguments, text: String) -> Result<(), BoxDynError> {
        samavaya_db::Arguments::add(arguments, text)
    }
}

#[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
impl Backend for samavaya_db::any::Any {}

#[cfg(any(feature = "postgres", feature = "mysql", feature = "_sqlite"))]
impl sealed::Sealed for samavaya_db::any::Any {
    fn dialect(conn: &samavaya_db::any::AnyConnection) -> Dialect {
        use samavaya_db::any::AnyKind;

        match conn.kind() {
            #[cfg(feature = "postgres")]
            AnyKind::Postgres => Dialect::Postgres,
            #[cfg(feature = "mysql")]
            AnyKind::MySql if conn.is_mariadb() => Dialect::MariaDb,
            #[cfg(feature = "mysql")]
            AnyKind::MySql => Dialect::MySql,
            #[cfg(feature = "_sqlite")]
            AnyKind::Sqlite => Dialect::Sqlite,
            // `AnyKind` is non-exhaustive.
            #[allow(unreachable_patterns, reason = "every enabled backend is matched above")]
            _ => unreachable!("a connection is always to an enabled backend"),
        }
    }

    fn arguments(conn: &samavaya_db::any::AnyConnection) -> samavaya_db::any::AnyArguments {
        samavaya_db::any::AnyArguments::for_kind(conn.kind())
    }

    fn bind_text(arguments: &mut samavaya_db::any::AnyArguments, text: String) -> Result<(), BoxDynError> {
        samavaya_db::Arguments::add(arguments, text)
    }
}
