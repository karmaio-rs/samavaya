use std::fmt;
use std::ops::{Deref, DerefMut};
use std::rc::Rc;
use std::str::FromStr;
use std::time::Duration;

use karmaio::stream::Stream;
use tracing::level_filters::LevelFilter;

use crate::Either;
use crate::any::row::AnyRowKind;
use crate::any::{Any, AnyColumn, AnyKind, AnyQueryResult, AnyRow, AnyStatement, AnyTypeInfo};
use crate::connection::{ConnectOptions, Connection};
use crate::database::Database;
use crate::error::Error;
use crate::executor::{Execute, Executor};
#[cfg(feature = "mysql")]
use crate::mysql::{MySql, MySqlConnectOptions, MySqlConnection};
use crate::pool::PoolConnection;
#[cfg(feature = "postgres")]
use crate::postgres::{PgConnectOptions, PgConnection, Postgres};
use crate::sql_str::SqlStr;
#[cfg(feature = "_sqlite")]
use crate::sqlite::{Sqlite, SqliteConnectOptions, SqliteConnection};
use crate::stream::try_stream;

/// A connection to whichever backend its URL selected.
///
/// It owns its connection, or holds one checked out of the backend's pool by
/// [`AnyPool`](crate::any::AnyPool), which goes back to that pool when this is dropped.
pub struct AnyConnection {
    pub(crate) inner: AnyConnectionKind,
}

impl fmt::Debug for AnyConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnyConnection")
            .field("kind", &self.kind())
            .finish_non_exhaustive()
    }
}

pub(crate) enum AnyConnectionKind {
    #[cfg(feature = "postgres")]
    Postgres(Handle<Postgres>),
    #[cfg(feature = "mysql")]
    MySql(Handle<MySql>),
    #[cfg(feature = "_sqlite")]
    Sqlite(Handle<Sqlite>),
}

/// A backend's connection, owned or checked out of its pool.
pub(crate) enum Handle<DB: Database> {
    Owned(DB::Connection),
    Pooled(PoolConnection<DB>),
}

impl<DB: Database> Handle<DB> {
    async fn close(self) -> Result<(), Error> {
        match self {
            Self::Owned(c) => c.close().await,
            Self::Pooled(c) => c.close().await,
        }
    }

    async fn close_hard(self) -> Result<(), Error> {
        match self {
            Self::Owned(c) => c.close_hard().await,
            Self::Pooled(c) => c.detach().close_hard().await,
        }
    }
}

impl<DB: Database> Deref for Handle<DB> {
    type Target = DB::Connection;

    fn deref(&self) -> &DB::Connection {
        match self {
            Self::Owned(c) => c,
            Self::Pooled(c) => c,
        }
    }
}

impl<DB: Database> DerefMut for Handle<DB> {
    fn deref_mut(&mut self) -> &mut DB::Connection {
        match self {
            Self::Owned(c) => c,
            Self::Pooled(c) => c,
        }
    }
}

impl AnyConnection {
    /// The backend this connection talks to.
    pub fn kind(&self) -> AnyKind {
        match self.inner {
            #[cfg(feature = "postgres")]
            AnyConnectionKind::Postgres(_) => AnyKind::Postgres,
            #[cfg(feature = "mysql")]
            AnyConnectionKind::MySql(_) => AnyKind::MySql,
            #[cfg(feature = "_sqlite")]
            AnyConnectionKind::Sqlite(_) => AnyKind::Sqlite,
        }
    }

    /// Whether this is a MySQL-protocol connection to MariaDB rather than MySQL.
    pub fn is_mariadb(&self) -> bool {
        match &self.inner {
            #[cfg(feature = "mysql")]
            AnyConnectionKind::MySql(c) => c.is_mariadb(),
            #[allow(unreachable_patterns, reason = "the only arm when only MySQL is enabled")]
            _ => false,
        }
    }

    /// The Postgres connection inside, if this is one.
    #[cfg(feature = "postgres")]
    pub fn as_postgres(&mut self) -> Option<&mut PgConnection> {
        #[allow(irrefutable_let_patterns, reason = "irrefutable when only Postgres is enabled")]
        if let AnyConnectionKind::Postgres(c) = &mut self.inner {
            Some(&mut **c)
        } else {
            None
        }
    }

    /// The MySQL connection inside, if this is one.
    #[cfg(feature = "mysql")]
    pub fn as_mysql(&mut self) -> Option<&mut MySqlConnection> {
        #[allow(irrefutable_let_patterns, reason = "irrefutable when only MySQL is enabled")]
        if let AnyConnectionKind::MySql(c) = &mut self.inner {
            Some(&mut **c)
        } else {
            None
        }
    }

    /// The SQLite connection inside, if this is one.
    #[cfg(feature = "_sqlite")]
    pub fn as_sqlite(&mut self) -> Option<&mut SqliteConnection> {
        #[allow(irrefutable_let_patterns, reason = "irrefutable when only SQLite is enabled")]
        if let AnyConnectionKind::Sqlite(c) = &mut self.inner {
            Some(&mut **c)
        } else {
            None
        }
    }
}

impl Connection for AnyConnection {
    type Database = Any;
    type Options = AnyConnectOptions;

    async fn close(self) -> Result<(), Error> {
        dispatch!(self.inner, AnyConnectionKind, c => c.close().await)
    }

    async fn close_hard(self) -> Result<(), Error> {
        dispatch!(self.inner, AnyConnectionKind, c => c.close_hard().await)
    }

    async fn ping(&mut self) -> Result<(), Error> {
        dispatch!(&mut self.inner, AnyConnectionKind, c => c.ping().await)
    }

    async fn flush(&mut self) -> Result<(), Error> {
        dispatch!(&mut self.inner, AnyConnectionKind, c => c.flush().await)
    }

    fn cached_statements_size(&self) -> usize {
        dispatch!(&self.inner, AnyConnectionKind, c => c.cached_statements_size())
    }

    async fn clear_cached_statements(&mut self) -> Result<(), Error> {
        dispatch!(&mut self.inner, AnyConnectionKind, c => c.clear_cached_statements().await)
    }

    fn should_flush(&self) -> bool {
        dispatch!(&self.inner, AnyConnectionKind, c => c.should_flush())
    }
}

/// Connection options for whichever backend a URL selects.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum AnyConnectOptions {
    /// PostgreSQL options.
    #[cfg(feature = "postgres")]
    Postgres(PgConnectOptions),
    /// MySQL or MariaDB options.
    #[cfg(feature = "mysql")]
    MySql(MySqlConnectOptions),
    /// SQLite options.
    #[cfg(feature = "_sqlite")]
    Sqlite(SqliteConnectOptions),
}

impl AnyConnectOptions {
    /// Sets the server host to connect to, replacing the URL's: for example to reach a read
    /// replica with the rest of the primary's options.
    ///
    /// ```rust
    /// # fn example() -> Result<(), samavaya_db::Error> {
    /// # #[cfg(feature = "postgres")] {
    /// use samavaya_db::any::AnyConnectOptions;
    ///
    /// let primary: AnyConnectOptions = "postgres://app@db-1.internal/app".parse()?;
    /// let replica = primary.clone().host("db-2.internal")?;
    /// # }
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`Error::Configuration`] for SQLite, which has no host.
    pub fn host(self, host: &str) -> Result<Self, Error> {
        match self {
            #[cfg(feature = "postgres")]
            Self::Postgres(options) => Ok(Self::Postgres(options.host(host))),
            #[cfg(feature = "mysql")]
            Self::MySql(options) => Ok(Self::MySql(options.host(host))),
            #[cfg(feature = "_sqlite")]
            Self::Sqlite(_) => Err(Error::Configuration(
                format!("SQLite connections have no host, so `{host}` can't be set").into(),
            )),
        }
    }

    /// Sets the server port to connect to, replacing the URL's.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Configuration`] for SQLite, which has no port.
    pub fn port(self, port: u16) -> Result<Self, Error> {
        match self {
            #[cfg(feature = "postgres")]
            Self::Postgres(options) => Ok(Self::Postgres(options.port(port))),
            #[cfg(feature = "mysql")]
            Self::MySql(options) => Ok(Self::MySql(options.port(port))),
            #[cfg(feature = "_sqlite")]
            Self::Sqlite(_) => Err(Error::Configuration(
                format!("SQLite connections have no port, so `{port}` can't be set").into(),
            )),
        }
    }
}

impl FromStr for AnyConnectOptions {
    type Err = Error;

    fn from_str(url: &str) -> Result<Self, Error> {
        let scheme = url.split_once(':').map_or(url, |(scheme, _)| scheme);
        #[cfg(feature = "postgres")]
        if Postgres::URL_SCHEMES.contains(&scheme) {
            return url.parse().map(Self::Postgres);
        }
        #[cfg(feature = "mysql")]
        if MySql::URL_SCHEMES.contains(&scheme) {
            return url.parse().map(Self::MySql);
        }
        #[cfg(feature = "_sqlite")]
        if Sqlite::URL_SCHEMES.contains(&scheme) {
            return url.parse().map(Self::Sqlite);
        }
        Err(Error::Configuration(
            format!("no enabled backend handles `{scheme}:` URLs").into(),
        ))
    }
}

impl ConnectOptions for AnyConnectOptions {
    type Connection = AnyConnection;

    fn to_url_lossy(&self) -> String {
        dispatch!(self, AnyConnectOptions, o => o.to_url_lossy())
    }

    async fn connect(&self) -> Result<AnyConnection, Error> {
        let inner = match self {
            #[cfg(feature = "postgres")]
            Self::Postgres(o) => AnyConnectionKind::Postgres(Handle::Owned(o.connect().await?)),
            #[cfg(feature = "mysql")]
            Self::MySql(o) => AnyConnectionKind::MySql(Handle::Owned(o.connect().await?)),
            #[cfg(feature = "_sqlite")]
            Self::Sqlite(o) => AnyConnectionKind::Sqlite(Handle::Owned(o.connect().await?)),
        };
        Ok(AnyConnection { inner })
    }

    fn log_statements(self, level: LevelFilter) -> Self {
        dispatch_map!(self, AnyConnectOptions => AnyConnectOptions, o => o.log_statements(level))
    }

    fn log_slow_statements(self, level: LevelFilter, duration: Duration) -> Self {
        dispatch_map!(self, AnyConnectOptions => AnyConnectOptions, o => o.log_slow_statements(level, duration))
    }
}

/// Wraps a concrete row, converting its result set's columns on the first row.
fn any_row(inner: AnyRowKind, columns: &mut Option<Rc<[AnyColumn]>>) -> AnyRow {
    let columns = Rc::clone(columns.get_or_insert_with(|| AnyRow::convert_columns(&inner)));
    AnyRow { inner, columns }
}

impl<'c> Executor<'c> for &'c mut AnyConnection {
    type Database = Any;

    fn fetch_many<'q, E>(self, mut query: E) -> impl Stream<Item = Result<Either<AnyQueryResult, AnyRow>, Error>>
    where
        E: 'q + Execute<'q, Any>,
    {
        let arguments = query.take_arguments().map_err(Error::Encode);
        let persistent = query.persistent();
        let sql = query.sql();

        try_stream! {
            let arguments = arguments?;
            // Result sets reset the shared columns: a statement batch may return several.
            let mut columns = None;
            match &mut self.inner {
                #[cfg(feature = "postgres")]
                AnyConnectionKind::Postgres(c) => {
                    let arguments = arguments.map(|a| a.postgres.ok_or_else(|| not_bound_for(AnyKind::Postgres))).transpose()?;
                    let mut s = c.fetch_many(Forwarded::<Postgres>::new(sql, arguments, persistent));
                    while let Some(step) = s.next().await.transpose()? {
                        r#yield!(match step {
                            Either::Left(result) => { columns = None; Either::Left(result.into()) }
                            Either::Right(row) => Either::Right(any_row(AnyRowKind::Postgres(row), &mut columns)),
                        });
                    }
                }
                #[cfg(feature = "mysql")]
                AnyConnectionKind::MySql(c) => {
                    let arguments = arguments.map(|a| a.mysql.ok_or_else(|| not_bound_for(AnyKind::MySql))).transpose()?;
                    let mut s = c.fetch_many(Forwarded::<MySql>::new(sql, arguments, persistent));
                    while let Some(step) = s.next().await.transpose()? {
                        r#yield!(match step {
                            Either::Left(result) => { columns = None; Either::Left(result.into()) }
                            Either::Right(row) => Either::Right(any_row(AnyRowKind::MySql(row), &mut columns)),
                        });
                    }
                }
                #[cfg(feature = "_sqlite")]
                AnyConnectionKind::Sqlite(c) => {
                    let arguments = arguments.map(|a| a.sqlite.ok_or_else(|| not_bound_for(AnyKind::Sqlite))).transpose()?;
                    let mut s = c.fetch_many(Forwarded::<Sqlite>::new(sql, arguments, persistent));
                    while let Some(step) = s.next().await.transpose()? {
                        r#yield!(match step {
                            Either::Left(result) => { columns = None; Either::Left(result.into()) }
                            Either::Right(row) => Either::Right(any_row(AnyRowKind::Sqlite(row), &mut columns)),
                        });
                    }
                }
            }
            Ok(())
        }
    }

    async fn fetch_optional<'q, E>(self, mut query: E) -> Result<Option<AnyRow>, Error>
    where
        E: 'q + Execute<'q, Any>,
    {
        let arguments = query.take_arguments().map_err(Error::Encode)?;
        let persistent = query.persistent();
        let sql = query.sql();
        let mut columns = None;
        Ok(match &mut self.inner {
            #[cfg(feature = "postgres")]
            AnyConnectionKind::Postgres(c) => {
                let arguments = arguments
                    .map(|a| a.postgres.ok_or_else(|| not_bound_for(AnyKind::Postgres)))
                    .transpose()?;
                c.fetch_optional(Forwarded::<Postgres>::new(sql, arguments, persistent))
                    .await?
                    .map(|row| any_row(AnyRowKind::Postgres(row), &mut columns))
            }
            #[cfg(feature = "mysql")]
            AnyConnectionKind::MySql(c) => {
                let arguments = arguments
                    .map(|a| a.mysql.ok_or_else(|| not_bound_for(AnyKind::MySql)))
                    .transpose()?;
                c.fetch_optional(Forwarded::<MySql>::new(sql, arguments, persistent))
                    .await?
                    .map(|row| any_row(AnyRowKind::MySql(row), &mut columns))
            }
            #[cfg(feature = "_sqlite")]
            AnyConnectionKind::Sqlite(c) => {
                let arguments = arguments
                    .map(|a| a.sqlite.ok_or_else(|| not_bound_for(AnyKind::Sqlite)))
                    .transpose()?;
                c.fetch_optional(Forwarded::<Sqlite>::new(sql, arguments, persistent))
                    .await?
                    .map(|row| any_row(AnyRowKind::Sqlite(row), &mut columns))
            }
        })
    }

    async fn prepare_with(self, sql: SqlStr, parameters: &[AnyTypeInfo]) -> Result<AnyStatement, Error> {
        match &mut self.inner {
            #[cfg(feature = "postgres")]
            AnyConnectionKind::Postgres(c) => {
                let parameters: Vec<_> = parameters.iter().filter_map(|p| p.postgres.clone()).collect();
                let statement = c.prepare_with(sql, &parameters).await?;
                Ok(AnyStatement::from_concrete(statement, |t| {
                    AnyTypeInfo::from_postgres(t.clone())
                }))
            }
            #[cfg(feature = "mysql")]
            AnyConnectionKind::MySql(c) => {
                let parameters: Vec<_> = parameters.iter().filter_map(|p| p.mysql.clone()).collect();
                let statement = c.prepare_with(sql, &parameters).await?;
                Ok(AnyStatement::from_concrete(statement, |t| {
                    AnyTypeInfo::from_mysql(t.clone())
                }))
            }
            #[cfg(feature = "_sqlite")]
            AnyConnectionKind::Sqlite(c) => {
                let parameters: Vec<_> = parameters.iter().filter_map(|p| p.sqlite.clone()).collect();
                let statement = c.prepare_with(sql, &parameters).await?;
                Ok(AnyStatement::from_concrete(statement, |t| {
                    AnyTypeInfo::from_sqlite(t.clone())
                }))
            }
        }
    }
}

/// A query passed on to the connection's driver, keeping whether its statement is cached.
///
/// A query built from a prepared [`AnyStatement`] is passed on by its SQL, so the driver finds the
/// statement in its cache by text instead.
struct Forwarded<DB: Database> {
    sql: SqlStr,
    arguments: Option<DB::Arguments>,
    persistent: bool,
}

impl<DB: Database> Forwarded<DB> {
    fn new(sql: SqlStr, arguments: Option<DB::Arguments>, persistent: bool) -> Self {
        Self {
            sql,
            arguments,
            persistent,
        }
    }
}

impl<DB: Database> Execute<'_, DB> for Forwarded<DB> {
    fn sql(self) -> SqlStr {
        self.sql
    }

    fn statement(&self) -> Option<&DB::Statement> {
        None
    }

    fn take_arguments(&mut self) -> Result<Option<DB::Arguments>, crate::error::BoxDynError> {
        Ok(self.arguments.take())
    }

    fn persistent(&self) -> bool {
        self.persistent
    }
}

/// The error for arguments built for other backends than the connection's.
fn not_bound_for(kind: AnyKind) -> Error {
    Error::Encode(format!("the arguments were not encoded for {kind}").into())
}
