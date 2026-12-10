// Ported from SQLx: sqlx-core/src/pool/maybe.rs

//! A connection that is either borrowed or checked out of a pool.

use std::ops::{Deref, DerefMut};

use crate::database::Database;
use crate::pool::PoolConnection;

/// The connection a [`Transaction`](crate::transaction::Transaction) runs on.
pub(crate) enum MaybePoolConnection<'c, DB: Database> {
    Connection(&'c mut DB::Connection),
    PoolConnection(PoolConnection<DB>),
    /// An owned connection, such as an [`AnyConnection`](crate::any::AnyConnection) holding a
    /// connection checked out of a backend's pool.
    #[cfg_attr(
        not(any(feature = "postgres", feature = "mysql", feature = "_sqlite")),
        allow(dead_code)
    )]
    Owned(DB::Connection),
}

impl<DB: Database> Deref for MaybePoolConnection<'_, DB> {
    type Target = DB::Connection;

    #[inline]
    fn deref(&self) -> &Self::Target {
        match self {
            MaybePoolConnection::Connection(v) => v,
            MaybePoolConnection::PoolConnection(v) => v,
            MaybePoolConnection::Owned(v) => v,
        }
    }
}

impl<DB: Database> DerefMut for MaybePoolConnection<'_, DB> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        match self {
            MaybePoolConnection::Connection(v) => v,
            MaybePoolConnection::PoolConnection(v) => v,
            MaybePoolConnection::Owned(v) => v,
        }
    }
}

impl<DB: Database> From<PoolConnection<DB>> for MaybePoolConnection<'_, DB> {
    fn from(v: PoolConnection<DB>) -> Self {
        MaybePoolConnection::PoolConnection(v)
    }
}

impl<'c, DB: Database> From<&'c mut DB::Connection> for MaybePoolConnection<'c, DB> {
    fn from(v: &'c mut DB::Connection) -> Self {
        MaybePoolConnection::Connection(v)
    }
}
