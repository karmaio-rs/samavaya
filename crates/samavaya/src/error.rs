//! The ORM's error type.

use samavaya_db::error::BoxDynError;

/// A specialized `Result` type for samavaya.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// An error from samavaya: a driver error, or one of the ORM's own.
///
/// Application errors can travel through samavaya, for example out of a
/// [`db::transaction`](crate::db::transaction) closure, as [`Error::Other`]: build one with
/// [`Error::other`], or implement `From<YourError> for samavaya::Error`.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// An error from the driver: the database, the connection or the pool.
    #[error(transparent)]
    Database(#[from] samavaya_db::Error),

    /// No connection with this name is registered.
    #[error("no database connection named `{0}` is registered")]
    UnknownConnection(String),

    /// A query needed the default connection, but none is registered.
    #[error("no default database connection is registered")]
    NoDefaultConnection,

    /// A transaction or savepoint was committed while a savepoint begun inside it was still open.
    #[error("a savepoint begun inside this transaction is still open")]
    SavepointOpen,

    /// A savepoint was committed after a level around it was dropped, which rolled it back.
    #[error("the savepoint was rolled back with a level around it")]
    RolledBack,

    /// The transaction committed, but work registered with
    /// [`after_commit`](crate::db::after_commit) failed afterwards.
    ///
    /// The data is committed, so don't run the transaction again.
    #[error("the transaction committed, but an after-commit callback failed: {0}")]
    AfterCommit(#[source] Box<Error>),

    /// An application error carried through samavaya.
    #[error(transparent)]
    Other(BoxDynError),
}

impl Error {
    /// Wraps an application error, for example to return it from a transaction closure.
    pub fn other(error: impl Into<BoxDynError>) -> Self {
        Self::Other(error.into())
    }
}
