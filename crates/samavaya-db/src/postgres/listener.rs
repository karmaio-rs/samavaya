// Ported from SQLx: sqlx-postgres/src/listener.rs

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fmt::{self, Debug};
use std::rc::Rc;
use std::str::from_utf8;

use karmaio::stream::Stream;

use crate::Either;
use crate::acquire::Acquire;
use crate::error::Error;
use crate::executor::{Execute, Executor};
use crate::pool::PoolOptions;
use crate::pool::{Pool, PoolConnection};
use crate::postgres::message::{BackendMessageFormat, Notification};
use crate::postgres::{PgConnection, PgQueryResult, PgRow, PgStatement, PgTypeInfo, Postgres};
use crate::sql_str::{AssertSqlSafe, SqlStr};
use crate::stream::{TryAsyncStream, try_stream};
use crate::transaction::Transaction;

/// Notifications received while a listener's connection runs other queries, kept for the
/// listener. Shared with the connection's stream, on the same thread.
pub(crate) type NotificationBuffer = Rc<RefCell<VecDeque<Notification>>>;

/// A stream of asynchronous notifications from Postgres.
///
/// This listener will auto-reconnect. If the active
/// connection being used ever dies, this listener will detect that event, create a
/// new connection, will re-subscribe to all of the originally specified channels, and will resume
/// operations as normal.
pub struct PgListener {
    pool: Pool<Postgres>,
    connection: Option<PoolConnection<Postgres>>,
    buffer: NotificationBuffer,
    channels: Vec<String>,
    eager_reconnect: bool,
}

/// An asynchronous notification from Postgres.
#[derive(Clone)]
pub struct PgNotification(Notification);

impl PgListener {
    pub async fn connect(url: &str) -> Result<Self, Error> {
        // Create a pool of 1 without timeouts (as they don't apply here)
        // We only use the pool to handle re-connections
        let pool = PoolOptions::<Postgres>::new()
            .max_connections(1)
            .max_lifetime(None)
            .idle_timeout(None)
            .connect(url)
            .await?;

        Self::connect_with(&pool).await
    }

    pub async fn connect_with(pool: &Pool<Postgres>) -> Result<Self, Error> {
        // Pull out an initial connection
        let mut connection = pool.acquire().await?;

        // Setup a notification buffer
        let buffer = NotificationBuffer::default();
        connection.inner.stream.notifications = Some(buffer.clone());

        Ok(Self {
            pool: pool.clone(),
            connection: Some(connection),
            buffer,
            channels: Vec::new(),
            eager_reconnect: true,
        })
    }

    /// Set whether a lost connection in `try_recv()` should be re-established before it returns
    /// `Ok(None)`, or on the next call to `try_recv()`.
    ///
    /// By default, this is `true` and the connection is re-established before returning `Ok(None)`.
    ///
    /// If this is set to `false` then notifications will continue to be lost until the next call
    /// to `try_recv()`. If your recovery logic uses a different database connection then
    /// notifications that occur after it completes may be lost without any way to tell that they
    /// have been.
    pub fn eager_reconnect(&mut self, val: bool) {
        self.eager_reconnect = val;
    }

    /// Starts listening for notifications on a channel.
    /// The channel name is quoted here to ensure case sensitivity.
    pub async fn listen(&mut self, channel: &str) -> Result<(), Error> {
        self.connection()
            .await?
            .execute(AssertSqlSafe(format!(r#"LISTEN "{}""#, ident(channel))))
            .await?;

        self.channels.push(channel.to_owned());

        Ok(())
    }

    /// Starts listening for notifications on all channels.
    pub async fn listen_all(&mut self, channels: impl IntoIterator<Item = &str>) -> Result<(), Error> {
        let beg = self.channels.len();
        self.channels.extend(channels.into_iter().map(|s| s.into()));

        let query = build_listen_all_query(&self.channels[beg..]);
        self.connection().await?.execute(AssertSqlSafe(query)).await?;

        Ok(())
    }

    /// Stops listening for notifications on a channel.
    /// The channel name is quoted here to ensure case sensitivity.
    pub async fn unlisten(&mut self, channel: &str) -> Result<(), Error> {
        // use RAW connection and do NOT re-connect automatically, since this is not required for
        // UNLISTEN (we've disconnected anyways)
        if let Some(connection) = self.connection.as_mut() {
            connection
                .execute(AssertSqlSafe(format!(r#"UNLISTEN "{}""#, ident(channel))))
                .await?;
        }

        if let Some(pos) = self.channels.iter().position(|s| s == channel) {
            self.channels.remove(pos);
        }

        Ok(())
    }

    /// Stops listening for notifications on all channels.
    pub async fn unlisten_all(&mut self) -> Result<(), Error> {
        // use RAW connection and do NOT re-connect automatically, since this is not required for
        // UNLISTEN (we've disconnected anyways)
        if let Some(connection) = self.connection.as_mut() {
            connection.execute("UNLISTEN *").await?;
        }

        self.channels.clear();

        Ok(())
    }

    #[inline]
    async fn connect_if_needed(&mut self) -> Result<(), Error> {
        if self.connection.is_none() {
            let mut connection = self.pool.acquire().await?;
            connection.inner.stream.notifications = Some(self.buffer.clone());

            connection
                .execute(AssertSqlSafe(build_listen_all_query(&self.channels)))
                .await?;

            self.connection = Some(connection);
        }

        Ok(())
    }

    #[inline]
    async fn connection(&mut self) -> Result<&mut PgConnection, Error> {
        // Ensure we have an active connection to work with.
        self.connect_if_needed().await?;

        Ok(self.connection.as_mut().unwrap())
    }

    /// Receives the next notification available from any of the subscribed channels.
    ///
    /// If the connection to PostgreSQL is lost, it is automatically reconnected on the next
    /// call to `recv()`, and should be entirely transparent (as long as it was just an
    /// intermittent network failure or long-lived connection reaper).
    ///
    /// As notifications are transient, any received while the connection was lost, will not
    /// be returned. If you'd prefer the reconnection to be explicit and have a chance to
    /// do something before, please see [`try_recv`](Self::try_recv).
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// # use samavaya_db::postgres::PgListener;
    /// #
    /// # karmaio::Runtime::new().unwrap().block_on(async move {
    /// let mut listener = PgListener::connect("postgres:// ...").await?;
    /// loop {
    ///     // ask for next notification, re-connecting (transparently) if needed
    ///     let notification = listener.recv().await?;
    ///
    ///     // handle notification, do something interesting
    /// }
    /// # Result::<(), samavaya_db::Error>::Ok(())
    /// # }).unwrap();
    /// ```
    pub async fn recv(&mut self) -> Result<PgNotification, Error> {
        loop {
            if let Some(notification) = self.try_recv().await? {
                return Ok(notification);
            }
        }
    }

    /// Receives the next notification available from any of the subscribed channels.
    ///
    /// If the connection to PostgreSQL is lost, `None` is returned, and the connection is
    /// reconnected either immediately, or on the next call to `try_recv()`, depending on
    /// the value of [`eager_reconnect`].
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// # use samavaya_db::postgres::PgListener;
    /// #
    /// # karmaio::Runtime::new().unwrap().block_on(async move {
    /// # let mut listener = PgListener::connect("postgres:// ...").await?;
    /// loop {
    ///     // start handling notifications, connecting if needed
    ///     while let Some(notification) = listener.try_recv().await? {
    ///         // handle notification
    ///     }
    ///
    ///     // connection lost, do something interesting
    /// }
    /// # Result::<(), samavaya_db::Error>::Ok(())
    /// # }).unwrap();
    /// ```
    ///
    /// [`eager_reconnect`]: PgListener::eager_reconnect
    pub async fn try_recv(&mut self) -> Result<Option<PgNotification>, Error> {
        match self.recv_without_recovery().await {
            Ok(notification) => Ok(Some(notification)),

            // The connection is dead, ensure that it is dropped,
            // update self state
            Err(Error::Io(_)) => {
                if let Some(mut conn) = self.connection.take() {
                    conn.inner.stream.notifications = None;
                    // The pool closes the connection in the background, so we can continue.
                    conn.close_on_drop();
                }

                if self.eager_reconnect {
                    // If reconnecting fails due to an IO error - retry
                    // if the pool is unable to get a new working connection
                    // it will eventually error out with Error::PoolTimedOut and
                    // end this loop
                    loop {
                        match self.connection().await {
                            Ok(_) => break,
                            Err(Error::Io(_)) => continue,
                            Err(e) => return Err(e),
                        }
                    }
                }

                // lost connection
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    async fn recv_without_recovery(&mut self) -> Result<PgNotification, Error> {
        // Flush the buffer first, if anything
        // This would only fill up if this listener is used as a connection
        if let Some(notification) = self.next_buffered() {
            return Ok(notification);
        }

        if self.pool.is_closed() {
            return Err(Error::PoolClosed);
        }

        loop {
            let message = self.connection().await?.inner.stream.recv_unchecked().await?;

            match message.format {
                // We've received an async notification, return it.
                BackendMessageFormat::NotificationResponse => {
                    return Ok(PgNotification(message.decode()?));
                }

                // Mark the connection as ready for another query
                BackendMessageFormat::ReadyForQuery => {
                    self.connection().await?.inner.pending_ready_for_query_count -= 1;
                }

                // Ignore unexpected messages
                _ => {}
            }
        }
    }

    /// Receives the next notification that already exists in the connection buffer, if any.
    ///
    /// This is similar to `try_recv`, except it will not wait if the connection has not yet received a notification.
    ///
    /// This is helpful if you want to retrieve all buffered notifications and process them in batches.
    pub fn next_buffered(&mut self) -> Option<PgNotification> {
        self.buffer.borrow_mut().pop_front().map(PgNotification)
    }

    /// Consume this listener, returning a `Stream` of notifications.
    ///
    /// The backing connection will be automatically reconnected should it be lost.
    ///
    /// This has the same potential drawbacks as [`recv`](PgListener::recv).
    ///
    pub fn into_stream(mut self) -> impl Stream<Item = Result<PgNotification, Error>> {
        let stream: TryAsyncStream<'static, _> = try_stream! {
            loop {
                r#yield!(self.recv().await?);
            }
        };
        stream
    }
}

impl Drop for PgListener {
    fn drop(&mut self) {
        if let Some(mut conn) = self.connection.take() {
            conn.inner.stream.notifications = None;

            // Unsubscribe before the connection is reused. The pool sends the queued `UNLISTEN *`
            // and drains its reply before handing the connection out again; a connection that
            // cannot queue it is closed instead.
            if conn.queue_simple_query("UNLISTEN *").is_err() {
                conn.close_on_drop();
            }
        }
    }
}

impl<'c> Acquire<'c> for &'c mut PgListener {
    type Database = Postgres;
    type Connection = &'c mut PgConnection;

    async fn acquire(self) -> Result<Self::Connection, Error> {
        self.connection().await
    }

    async fn begin(self) -> Result<Transaction<'c, Self::Database>, Error> {
        Transaction::begin(self.connection().await?, None).await
    }
}

impl<'c> Executor<'c> for &'c mut PgListener {
    type Database = Postgres;

    fn fetch_many<'q, E>(self, query: E) -> impl Stream<Item = Result<Either<PgQueryResult, PgRow>, Error>>
    where
        E: 'q + Execute<'q, Self::Database>,
    {
        // The stream borrows the listener, so it must not also borrow the query.
        let query = OwnedQuery::new(query);

        try_stream! {
            let query = query?;
            let mut s = self.connection().await?.fetch_many(query);

            while let Some(v) = s.next().await.transpose()? {
                r#yield!(v);
            }

            Ok(())
        }
    }

    async fn fetch_optional<'q, E>(self, query: E) -> Result<Option<PgRow>, Error>
    where
        E: 'q + Execute<'q, Self::Database>,
    {
        self.connection().await?.fetch_optional(query).await
    }

    async fn prepare_with(self, query: SqlStr, parameters: &[PgTypeInfo]) -> Result<PgStatement, Error> {
        self.connection().await?.prepare_with(query, parameters).await
    }
}

/// A query detached from the lifetime of the value it was built from.
struct OwnedQuery {
    sql: SqlStr,
    statement: Option<PgStatement>,
    arguments: Option<crate::postgres::PgArguments>,
    persistent: bool,
}

impl OwnedQuery {
    fn new<'q, E: Execute<'q, Postgres>>(mut query: E) -> Result<Self, Error> {
        let statement = query.statement().cloned();
        let arguments = query.take_arguments().map_err(Error::Encode)?;
        let persistent = query.persistent();

        Ok(Self {
            sql: query.sql(),
            statement,
            arguments,
            persistent,
        })
    }
}

impl Execute<'_, Postgres> for OwnedQuery {
    fn sql(self) -> SqlStr {
        self.sql
    }

    fn statement(&self) -> Option<&PgStatement> {
        self.statement.as_ref()
    }

    fn take_arguments(&mut self) -> Result<Option<crate::postgres::PgArguments>, crate::error::BoxDynError> {
        Ok(self.arguments.take())
    }

    fn persistent(&self) -> bool {
        self.persistent
    }
}

impl PgNotification {
    /// The process ID of the notifying backend process.
    #[inline]
    pub fn process_id(&self) -> u32 {
        self.0.process_id
    }

    /// The channel that the notify has been raised on. This can be thought
    /// of as the message topic.
    #[inline]
    pub fn channel(&self) -> &str {
        from_utf8(&self.0.channel).unwrap()
    }

    /// The payload of the notification. An empty payload is received as an
    /// empty string.
    #[inline]
    pub fn payload(&self) -> &str {
        from_utf8(&self.0.payload).unwrap()
    }
}

impl Debug for PgListener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PgListener").finish()
    }
}

impl Debug for PgNotification {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PgNotification")
            .field("process_id", &self.process_id())
            .field("channel", &self.channel())
            .field("payload", &self.payload())
            .finish()
    }
}

fn ident(mut name: &str) -> String {
    // If the input string contains a NUL byte, we should truncate the
    // identifier.
    if let Some(index) = name.find('\0') {
        name = &name[..index];
    }

    // Any double quotes must be escaped
    name.replace('"', "\"\"")
}

fn build_listen_all_query(channels: impl IntoIterator<Item = impl AsRef<str>>) -> String {
    channels.into_iter().fold(String::new(), |mut acc, chan| {
        acc.push_str(r#"LISTEN ""#);
        acc.push_str(&ident(chan.as_ref()));
        acc.push_str(r#"";"#);
        acc
    })
}

#[test]
fn test_build_listen_all_query_with_single_channel() {
    let output = build_listen_all_query(["test"]);
    assert_eq!(output.as_str(), r#"LISTEN "test";"#);
}

#[test]
fn test_build_listen_all_query_with_multiple_channels() {
    let output = build_listen_all_query(["channel.0", "channel.1"]);
    assert_eq!(output.as_str(), r#"LISTEN "channel.0";LISTEN "channel.1";"#);
}
