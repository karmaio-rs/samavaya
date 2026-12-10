use std::fmt;

use crate::any::{
    AnyArguments, AnyColumn, AnyConnection, AnyQueryResult, AnyRow, AnyStatement, AnyTransactionManager, AnyTypeInfo,
    AnyValue, AnyValueRef,
};
use crate::database::{Database, HasStatementCache};

/// The run-time backend: whichever enabled driver the connection's URL selects.
#[derive(Debug)]
pub struct Any;

impl Database for Any {
    type Connection = AnyConnection;
    type TransactionManager = AnyTransactionManager;
    type Row = AnyRow;
    type QueryResult = AnyQueryResult;
    type Column = AnyColumn;
    type TypeInfo = AnyTypeInfo;
    type Value = AnyValue;
    type ValueRef<'r> = AnyValueRef<'r>;
    type Arguments = AnyArguments;
    type ArgumentBuffer = AnyArguments;
    type Statement = AnyStatement;
    // A `Pool` needs one sharing policy, but SQLite connections are pooled process-wide and
    // Postgres and MySQL connections per core (decision 0003). `AnyPool` wraps the backend's own
    // pool instead.
    type PoolSharing = crate::pool::Unpooled;

    const NAME: &'static str = "Any";

    const URL_SCHEMES: &'static [&'static str] = &[];
}

// Every backend keeps a statement cache.
impl HasStatementCache for Any {}

/// Which concrete backend an `Any` value belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AnyKind {
    /// PostgreSQL.
    #[cfg(feature = "postgres")]
    Postgres,
    /// MySQL or MariaDB.
    #[cfg(feature = "mysql")]
    MySql,
    /// SQLite.
    #[cfg(feature = "_sqlite")]
    Sqlite,
}

impl fmt::Display for AnyKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match *self {
            #[cfg(feature = "postgres")]
            Self::Postgres => "PostgreSQL",
            #[cfg(feature = "mysql")]
            Self::MySql => "MySQL",
            #[cfg(feature = "_sqlite")]
            Self::Sqlite => "SQLite",
        })
    }
}
