use crate::any::connection::AnyConnectionKind;
use crate::any::{Any, AnyConnection};
use crate::error::Error;
#[cfg(feature = "mysql")]
use crate::mysql::MySqlTransactionManager;
#[cfg(feature = "postgres")]
use crate::postgres::PgTransactionManager;
use crate::sql_str::SqlStr;
#[cfg(feature = "_sqlite")]
use crate::sqlite::SqliteTransactionManager;
use crate::transaction::TransactionManager;

/// Transactions on the run-time backend, delegated to the connection's driver.
#[derive(Debug)]
pub struct AnyTransactionManager;

impl TransactionManager for AnyTransactionManager {
    type Database = Any;

    async fn begin(conn: &mut AnyConnection, statement: Option<SqlStr>) -> Result<(), Error> {
        match &mut conn.inner {
            #[cfg(feature = "postgres")]
            AnyConnectionKind::Postgres(c) => PgTransactionManager::begin(c, statement).await,
            #[cfg(feature = "mysql")]
            AnyConnectionKind::MySql(c) => MySqlTransactionManager::begin(c, statement).await,
            #[cfg(feature = "_sqlite")]
            AnyConnectionKind::Sqlite(c) => SqliteTransactionManager::begin(c, statement).await,
        }
    }

    async fn commit(conn: &mut AnyConnection) -> Result<(), Error> {
        match &mut conn.inner {
            #[cfg(feature = "postgres")]
            AnyConnectionKind::Postgres(c) => PgTransactionManager::commit(c).await,
            #[cfg(feature = "mysql")]
            AnyConnectionKind::MySql(c) => MySqlTransactionManager::commit(c).await,
            #[cfg(feature = "_sqlite")]
            AnyConnectionKind::Sqlite(c) => SqliteTransactionManager::commit(c).await,
        }
    }

    async fn rollback(conn: &mut AnyConnection) -> Result<(), Error> {
        match &mut conn.inner {
            #[cfg(feature = "postgres")]
            AnyConnectionKind::Postgres(c) => PgTransactionManager::rollback(c).await,
            #[cfg(feature = "mysql")]
            AnyConnectionKind::MySql(c) => MySqlTransactionManager::rollback(c).await,
            #[cfg(feature = "_sqlite")]
            AnyConnectionKind::Sqlite(c) => SqliteTransactionManager::rollback(c).await,
        }
    }

    fn start_rollback(conn: &mut AnyConnection) {
        match &mut conn.inner {
            #[cfg(feature = "postgres")]
            AnyConnectionKind::Postgres(c) => PgTransactionManager::start_rollback(c),
            #[cfg(feature = "mysql")]
            AnyConnectionKind::MySql(c) => MySqlTransactionManager::start_rollback(c),
            #[cfg(feature = "_sqlite")]
            AnyConnectionKind::Sqlite(c) => SqliteTransactionManager::start_rollback(c),
        }
    }

    fn get_transaction_depth(conn: &AnyConnection) -> usize {
        match &conn.inner {
            #[cfg(feature = "postgres")]
            AnyConnectionKind::Postgres(c) => PgTransactionManager::get_transaction_depth(c),
            #[cfg(feature = "mysql")]
            AnyConnectionKind::MySql(c) => MySqlTransactionManager::get_transaction_depth(c),
            #[cfg(feature = "_sqlite")]
            AnyConnectionKind::Sqlite(c) => SqliteTransactionManager::get_transaction_depth(c),
        }
    }
}
