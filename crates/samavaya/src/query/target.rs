//! Where a query runs: the default connection, a named one, a transaction, or a pool.

use std::cell::Cell;
use std::fmt;
use std::pin::pin;
use std::rc::Rc;
use std::sync::Arc;

use samavaya_db::any::{Any, AnyPool};

use crate::backend::Backend;
use crate::db::transaction::Shared;
use crate::db::{self, Connection, Transaction, listener, registry, scope};
use crate::error::{Error, Result};

/// Where a query runs, for [`Builder::on`](super::Builder::on): a [`Connection`], a
/// [`Transaction`], or a pool.
pub struct Target<DB: Backend = Any>(pub(crate) On<DB>);

impl<DB: Backend> fmt::Debug for Target<DB> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Target").field(&self.0).finish()
    }
}

pub(crate) enum On<DB: Backend> {
    /// The default connection of the scope, or of the registry.
    Default,
    Named(Arc<str>),
    Connection(Connection),
    /// A transaction level, which must still be open when the query runs.
    Transaction {
        shared: Rc<Shared>,
        depth: usize,
    },
    AnyPool(AnyPool),
    Pool(DB::Pool),
}

impl<DB: Backend> Clone for On<DB> {
    fn clone(&self) -> Self {
        match self {
            Self::Default => Self::Default,
            Self::Named(name) => Self::Named(name.clone()),
            Self::Connection(conn) => Self::Connection(conn.clone()),
            Self::Transaction { shared, depth } => Self::Transaction {
                shared: shared.clone(),
                depth: *depth,
            },
            Self::AnyPool(pool) => Self::AnyPool(pool.clone()),
            Self::Pool(pool) => Self::Pool(pool.clone()),
        }
    }
}

impl<DB: Backend> fmt::Debug for On<DB> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Default => f.write_str("Default"),
            Self::Named(name) => f.debug_tuple("Named").field(name).finish(),
            Self::Connection(conn) => f.debug_tuple("Connection").field(&conn.name()).finish(),
            Self::Transaction { shared, depth } => f
                .debug_struct("Transaction")
                .field("connection", &shared.name())
                .field("depth", depth)
                .finish(),
            Self::AnyPool(pool) => f.debug_tuple("Pool").field(pool).finish(),
            Self::Pool(pool) => f.debug_tuple("Pool").field(pool).finish(),
        }
    }
}

impl On<Any> {
    pub(crate) fn narrow<DB: Backend>(self) -> On<DB> {
        match self {
            Self::Default => On::Default,
            Self::Named(name) => On::Named(name),
            Self::Connection(conn) => On::Connection(conn),
            Self::Transaction { shared, depth } => On::Transaction { shared, depth },
            Self::AnyPool(pool) | Self::Pool(pool) => On::AnyPool(pool),
        }
    }
}

impl<DB: Backend> From<&Connection> for Target<DB> {
    fn from(conn: &Connection) -> Self {
        Self(On::Connection(conn.clone()))
    }
}

impl<DB: Backend> From<&Transaction<'_>> for Target<DB> {
    fn from(tx: &Transaction<'_>) -> Self {
        Self(On::Transaction {
            shared: tx.shared().clone(),
            depth: tx.depth(),
        })
    }
}

impl<DB: Backend> From<&mut Transaction<'_>> for Target<DB> {
    fn from(tx: &mut Transaction<'_>) -> Self {
        Self::from(&*tx)
    }
}

impl<DB: Backend> From<&AnyPool> for Target<DB> {
    fn from(pool: &AnyPool) -> Self {
        Self(On::AnyPool(pool.clone()))
    }
}

macro_rules! pool_targets {
    ($($feature:literal $db:ty),*) => {$(
        #[cfg(feature = $feature)]
        impl From<&samavaya_db::Pool<$db>> for Target<$db> {
            fn from(pool: &samavaya_db::Pool<$db>) -> Self {
                Self(On::Pool(pool.clone()))
            }
        }

        #[cfg(feature = $feature)]
        impl From<&samavaya_db::Pool<$db>> for Target<Any> {
            fn from(pool: &samavaya_db::Pool<$db>) -> Self {
                Self(On::AnyPool(pool.clone().into()))
            }
        }
    )*};
}

pool_targets!(
    "postgres" samavaya_db::postgres::Postgres,
    "mysql" samavaya_db::mysql::MySql,
    "_sqlite" samavaya_db::sqlite::Sqlite
);

/// Anything `query!` can take as its first argument, borrowed: a connection, transaction or pool,
/// or a reference to one. Not public API.
#[doc(hidden)]
pub trait TargetRef<DB: Backend> {
    fn target(&self) -> Target<DB>;
}

impl<DB: Backend, T: TargetRef<DB> + ?Sized> TargetRef<DB> for &T {
    fn target(&self) -> Target<DB> {
        (**self).target()
    }
}

impl<DB: Backend, T: TargetRef<DB> + ?Sized> TargetRef<DB> for &mut T {
    fn target(&self) -> Target<DB> {
        (**self).target()
    }
}

impl<DB: Backend> TargetRef<DB> for Connection {
    fn target(&self) -> Target<DB> {
        self.into()
    }
}

impl<DB: Backend> TargetRef<DB> for Transaction<'_> {
    fn target(&self) -> Target<DB> {
        self.into()
    }
}

impl<DB: Backend> TargetRef<DB> for AnyPool {
    fn target(&self) -> Target<DB> {
        self.into()
    }
}

/// A resolved target.
pub(crate) enum Resolved<DB: Backend> {
    /// A transaction's connection; the level, if the query was given the transaction itself.
    Shared(Rc<Shared>, Option<usize>),
    /// A pool, and the registry name of its connection, if it has one.
    Pool(DB::Pool, Option<Arc<str>>),
}

fn wrong_backend<DB: Backend>(connection: &str) -> Error {
    Error::WrongBackend {
        connection: connection.to_owned(),
        expected: <DB as samavaya_db::Database>::NAME,
    }
}

impl<DB: Backend> On<DB> {
    /// Finds where the query runs now: a transaction the scope has open on its connection, or
    /// the connection's pool: a read replica's for a `read`, unless the scope reads from the
    /// writer, and the writer's otherwise.
    pub(crate) fn resolve(&self, read: bool) -> Result<Resolved<DB>> {
        let entry = match self {
            Self::Default => db::default_entry()?,
            Self::Named(name) => registry::lookup(name)?,
            Self::Connection(conn) => conn.entry().clone(),
            Self::Transaction { shared, depth } => return Ok(Resolved::Shared(shared.clone(), Some(*depth))),
            Self::AnyPool(pool) => {
                return DB::pool(pool)
                    .map(|pool| Resolved::Pool(pool, None))
                    .ok_or_else(|| wrong_backend::<DB>("(pool)"));
            }
            Self::Pool(pool) => return Ok(Resolved::Pool(pool.clone(), None)),
        };

        if let Some(shared) = scope::transaction_for(&entry.name) {
            return Ok(Resolved::Shared(shared, None));
        }

        DB::pool(entry.pool_for(read))
            .map(|pool| Resolved::Pool(pool, Some(entry.name.clone())))
            .ok_or_else(|| wrong_backend::<DB>(&entry.name))
    }

    /// The fractional digits of seconds the target's connection keeps
    /// ([`Pools::time_precision`](crate::db::Pools::time_precision)): 6 for a pool or a
    /// connection that isn't registered.
    pub(crate) fn time_precision(&self) -> u8 {
        let entry = match self {
            Self::Default => db::default_entry(),
            Self::Named(name) => registry::lookup(name),
            Self::Connection(conn) => return conn.entry().time_precision,
            Self::Transaction { shared, .. } => registry::lookup(shared.name()),
            Self::AnyPool(_) | Self::Pool(_) => return 6,
        };
        entry.map_or(6, |entry| entry.time_precision)
    }

    /// Runs `f`, a write, on a connection of the target.
    pub(crate) async fn run<R>(&self, f: impl AsyncFnOnce(&mut DB::Connection) -> Result<R>) -> Result<R> {
        self.run_in(async |conn, _| f(conn).await).await
    }

    /// Runs `f`, a read, on a connection of the target: a read replica's, if it has them. If the
    /// connection is lost outside a transaction, `f` runs once more on another connection.
    pub(crate) async fn read<R>(&self, f: impl AsyncFn(&mut DB::Connection) -> Result<R>) -> Result<R> {
        let in_transaction = Cell::new(false);
        let attempt = async |conn: &mut DB::Connection, shared: bool| {
            in_transaction.set(shared);
            f(conn).await
        };
        match self.run_on(true, &attempt).await {
            Err(error) if !in_transaction.get() && error.is_lost_connection() => self.run_on(true, &attempt).await,
            result => result,
        }
    }

    /// Runs `f`, a write, on a connection of the target, telling it whether a transaction is
    /// open there.
    pub(crate) async fn run_in<R>(&self, f: impl AsyncFnOnce(&mut DB::Connection, bool) -> Result<R>) -> Result<R> {
        self.run_on(false, f).await
    }

    async fn run_on<R>(&self, read: bool, f: impl AsyncFnOnce(&mut DB::Connection, bool) -> Result<R>) -> Result<R> {
        match self.resolve(read)? {
            Resolved::Shared(shared, depth) => {
                let mut conn = shared.lock().await?;
                if depth.is_some_and(|depth| !shared.is_open(depth)) {
                    return Err(Error::TransactionFinished);
                }
                let conn = DB::connection(&mut conn).ok_or_else(|| wrong_backend::<DB>(shared.name()))?;
                listener::on_connection(Some(shared.shared_name()), pin!(f(conn, true))).await
            }
            Resolved::Pool(pool, name) => {
                let mut conn = acquire::<DB>(&pool).await?;
                listener::on_connection(name, pin!(f(&mut conn, false))).await
            }
        }
    }
}

/// Acquires a connection from `pool`, trying once more if the connection is lost on the way: no
/// statement has been sent yet, so this is safe for writes too.
pub(crate) async fn acquire<DB: Backend>(pool: &DB::Pool) -> Result<DB::PoolConnection, samavaya_db::Error> {
    match DB::acquire(pool).await {
        Err(error) if crate::error::is_lost(&error) => DB::acquire(pool).await,
        result => result,
    }
}
