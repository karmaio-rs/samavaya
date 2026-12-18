//! The ORM's error type.

use samavaya_db::error::BoxDynError;

use crate::backend::Dialect;
#[cfg(feature = "_backend")]
use crate::sql::CompileError;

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

    /// A query narrowed to one backend ran on a connection to another.
    #[error("the connection `{connection}` is not to {expected}")]
    WrongBackend {
        /// The connection's name.
        connection: String,
        /// The backend the query was narrowed to.
        expected: &'static str,
    },

    /// The query uses something the connection's SQL dialect lacks.
    #[error("{dialect} does not support {what}")]
    Unsupported {
        /// What is missing.
        what: &'static str,
        /// The connection's dialect.
        dialect: Dialect,
    },

    /// The query can't be built, such as an update of a query with joins.
    #[error("invalid query: {0}")]
    InvalidQuery(&'static str),

    /// A pagination cursor isn't one this query made: it doesn't decode, or has another number
    /// of ordered columns.
    #[error("invalid pagination cursor")]
    InvalidCursor,

    /// No model has the key, or matches the query.
    #[error("no `{model}` found{}", key.as_ref().map(|key| format!(" with the key `{key}`")).unwrap_or_default())]
    ModelNotFound {
        /// The model's struct name.
        model: &'static str,
        /// The key looked up, if the lookup was by key.
        key: Option<String>,
    },

    /// A create left out columns the model requires.
    #[error("can't create a `{model}` without {}", fields.iter().map(|f| format!("`{f}`")).collect::<Vec<_>>().join(", "))]
    MissingColumns {
        /// The model's struct name.
        model: &'static str,
        /// The fields left out.
        fields: Vec<&'static str>,
    },

    /// A create went through a through relation, which can't tell which intermediate row owns
    /// the new model.
    #[error("`{relation}` is read-only: create through `{through}` instead")]
    ReadOnlyRelation {
        /// The through relation: `Project::deployments`.
        relation: &'static str,
        /// The relation that creates its models: `Environment::deployments`.
        through: &'static str,
    },

    /// A query expected one row and found several.
    #[error("the query returned more than one row")]
    MultipleRows,

    /// A query ran on a transaction or savepoint that was already committed or rolled back.
    #[error("the transaction was already committed or rolled back")]
    TransactionFinished,

    /// A transaction or savepoint was committed while a savepoint begun inside it was still open.
    #[error("a savepoint begun inside this transaction is still open")]
    SavepointOpen,

    /// The transaction couldn't commit and was rolled back: a statement in it failed, and
    /// Postgres refuses everything after a failed statement until the transaction ends. Return
    /// the statement's error from the transaction's closure instead, or run the statement in a
    /// savepoint (a nested [`transaction`](crate::db::Transaction::transaction)) to recover from
    /// it.
    #[error("the transaction was rolled back: a statement in it failed, so the database refused the commit")]
    TransactionAborted,

    /// A savepoint was committed after a level around it was dropped, which rolled it back.
    #[error("the savepoint was rolled back with a level around it")]
    RolledBack,

    /// The transaction committed, but work registered with
    /// [`after_commit`](crate::db::after_commit) failed afterwards.
    ///
    /// The data is committed, so don't run the transaction again.
    #[error("the transaction committed, but an after-commit callback failed: {0}")]
    AfterCommit(#[source] Box<Error>),

    /// A schema change can't be made as asked, such as dropping a foreign key the table
    /// doesn't have.
    #[cfg(feature = "schema")]
    #[cfg_attr(docsrs, doc(cfg(feature = "schema")))]
    #[error("can't change the schema: {0}")]
    Schema(String),

    /// A migration failed; earlier migrations of the run stay applied.
    #[cfg(feature = "migrate")]
    #[cfg_attr(docsrs, doc(cfg(feature = "migrate")))]
    #[error("migration `{migration}` failed: {source}")]
    MigrationFailed {
        /// The migration's name.
        migration: String,
        /// Why it failed.
        #[source]
        source: Box<Error>,
    },

    /// Migrations changed since they were applied, so `migrate` refuses to run until they are
    /// reverted or the migrations table is [repaired](crate::migrate::Migrator::repair).
    #[cfg(feature = "migrate")]
    #[cfg_attr(docsrs, doc(cfg(feature = "migrate")))]
    #[error(
        "applied migrations changed since they ran: {}; revert them, or repair the migrations table",
        .0.join(", ")
    )]
    MigrationsChanged(Vec<String>),

    /// A migration to roll back has no `down`, or is no longer declared.
    #[cfg(feature = "migrate")]
    #[cfg_attr(docsrs, doc(cfg(feature = "migrate")))]
    #[error("migration `{migration}` can't be rolled back: {why}")]
    Irreversible {
        /// The migration's name.
        migration: String,
        /// Why not.
        why: &'static str,
    },

    /// An application error carried through samavaya.
    #[error(transparent)]
    Other(BoxDynError),
}

#[cfg(feature = "_backend")]
impl From<CompileError> for Error {
    fn from(error: CompileError) -> Self {
        match error {
            CompileError::Unsupported { what, dialect } => Self::Unsupported { what, dialect },
            CompileError::Invalid(why) => Self::InvalidQuery(why),
            CompileError::Encode(error) => Self::Database(samavaya_db::Error::Encode(error)),
        }
    }
}

impl Error {
    /// Wraps an application error, for example to return it from a transaction closure.
    pub fn other(error: impl Into<BoxDynError>) -> Self {
        Self::Other(error.into())
    }

    /// Whether the database cancelled a statement in a way that running its transaction again
    /// may get past: a deadlock or serialization failure on Postgres (`40P01`, `40001`), a
    /// deadlock or lock wait timeout on MySQL and MariaDB (1213, 1205, 1020), and a busy or
    /// locked database on SQLite. [`db::transaction_with_attempts`](crate::db::transaction_with_attempts)
    /// retries these.
    pub fn is_retryable(&self) -> bool {
        let Self::Database(samavaya_db::Error::Database(error)) = self else {
            return false;
        };
        #[cfg(feature = "postgres")]
        if let Some(error) = error.try_downcast_ref::<samavaya_db::postgres::PgDatabaseError>() {
            return matches!(error.code(), "40P01" | "40001");
        }
        #[cfg(feature = "mysql")]
        if let Some(error) = error.try_downcast_ref::<samavaya_db::mysql::MySqlDatabaseError>() {
            return matches!(error.number(), 1020 | 1205 | 1213);
        }
        #[cfg(feature = "_sqlite")]
        if let Some(error) = error.try_downcast_ref::<samavaya_db::sqlite::SqliteError>() {
            // The primary result code, under the extended one: `SQLITE_BUSY` or `SQLITE_LOCKED`.
            let code = samavaya_db::error::DatabaseError::code(error).and_then(|code| code.parse::<i32>().ok());
            return code.is_some_and(|code| matches!(code & 0xff, 5 | 6));
        }
        let _ = error;
        false
    }
}
