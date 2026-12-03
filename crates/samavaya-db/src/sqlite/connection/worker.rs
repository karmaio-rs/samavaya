// Ported from SQLx: sqlx-sqlite/src/connection/worker.rs

use std::ops::{Deref, DerefMut};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use crate::sql_str::SqlStr;
use tracing::span::Span;

use crate::error::Error;
use crate::transaction::{commit_ansi_transaction_sql, rollback_ansi_transaction_sql};
use either::Either;

use crate::sqlite::connection::ConnectionState;
use crate::sqlite::connection::establish::EstablishParams;
use crate::sqlite::connection::execute;
use crate::sqlite::{SqliteArguments, SqliteQueryResult, SqliteRow, SqliteStatement};

#[cfg(feature = "sqlite-deserialize")]
use crate::sqlite::connection::deserialize::{SchemaName, SqliteOwnedBuf, deserialize, serialize};

// Each SQLite connection has a dedicated thread.

// TODO: Tweak this so that we can use a thread pool per pool of SQLite3 connections to reduce
//       OS resource usage. Low priority because a high concurrent load for SQLite3 is very
//       unlikely.

/// A reply channel for one command: a `flume` channel with room for its single message, so the
/// worker never blocks sending it.
type Reply<T> = flume::Sender<T>;

pub(crate) struct ConnectionWorker {
    command_tx: flume::Sender<(Command, tracing::Span)>,
    pub(crate) shared: Arc<WorkerSharedState>,
    /// Rollbacks queued by dropped transactions while the command channel was full. They are
    /// sent before the next command.
    pending_rollbacks: usize,
    /// Set while a `BEGIN` awaits its acknowledgement. If the caller's future is dropped, the
    /// worker undoes a `BEGIN` it ran, so the next [`start_rollback`](Self::start_rollback),
    /// from the dropped transaction, is skipped.
    begin_in_flight: bool,
}

pub(crate) struct WorkerSharedState {
    transaction_depth: AtomicUsize,
    cached_statements_size: AtomicUsize,
}

impl WorkerSharedState {
    pub(crate) fn get_transaction_depth(&self) -> usize {
        self.transaction_depth.load(Ordering::Acquire)
    }

    pub(crate) fn get_cached_statements_size(&self) -> usize {
        self.cached_statements_size.load(Ordering::Acquire)
    }
}

enum Command {
    Prepare {
        query: SqlStr,
        tx: Reply<Result<SqliteStatement, Error>>,
    },
    Execute {
        query: SqlStr,
        arguments: Option<SqliteArguments>,
        persistent: bool,
        tx: flume::Sender<Result<Either<SqliteQueryResult, SqliteRow>, Error>>,
        limit: Option<usize>,
    },
    #[cfg(feature = "sqlite-deserialize")]
    Serialize {
        schema: Option<SchemaName>,
        tx: Reply<Result<SqliteOwnedBuf, Error>>,
    },
    #[cfg(feature = "sqlite-deserialize")]
    Deserialize {
        schema: Option<SchemaName>,
        data: SqliteOwnedBuf,
        read_only: bool,
        tx: Reply<Result<(), Error>>,
    },
    Begin {
        tx: rendezvous_oneshot::Sender<Result<(), Error>>,
        statement: Option<SqlStr>,
    },
    Commit {
        tx: rendezvous_oneshot::Sender<Result<(), Error>>,
    },
    Rollback {
        tx: Option<rendezvous_oneshot::Sender<Result<(), Error>>>,
    },
    /// Lends the connection state to the caller until it sends it back.
    UnlockDb {
        /// A zero-capacity channel: the handover completes only once the caller has taken the
        /// state, and fails, returning it, if the caller has gone away.
        tx: flume::Sender<(ConnectionState, Reply<ConnectionState>)>,
    },
    ClearCache {
        tx: Reply<()>,
    },
    Ping {
        tx: Reply<()>,
    },
    Shutdown {
        tx: Reply<()>,
    },
}

impl ConnectionWorker {
    pub(crate) async fn establish(params: EstablishParams) -> Result<Self, Error> {
        let (establish_tx, establish_rx) = flume::bounded(1);

        let mut builder = thread::Builder::new().name(params.thread_name.clone());

        // Only set a custom stack size if explicitly configured
        if let Some(stack_size) = params.thread_stack_size {
            builder = builder.stack_size(stack_size);
        }

        builder.spawn(move || {
            let (command_tx, command_rx) = flume::bounded(params.command_channel_size);

            let mut conn = match params.establish() {
                Ok(conn) => conn,
                Err(e) => {
                    establish_tx.send(Err(e)).ok();
                    return;
                }
            };

            let shared = Arc::new(WorkerSharedState {
                transaction_depth: AtomicUsize::new(0),
                cached_statements_size: AtomicUsize::new(0),
            });

            if establish_tx
                .send(Ok(Self {
                    command_tx,
                    shared: Arc::clone(&shared),
                    pending_rollbacks: 0,
                    begin_in_flight: false,
                }))
                .is_err()
            {
                return;
            }

            // If COMMIT or ROLLBACK is processed but not acknowledged, there would be another
            // ROLLBACK sent when the `Transaction` drops. We need to ignore it otherwise we
            // would rollback an already completed transaction.
            let mut ignore_next_start_rollback = false;

            for (cmd, span) in command_rx {
                let _guard = span.enter();
                match cmd {
                    Command::Prepare { query, tx } => {
                        tx.send(prepare(&mut conn, query)).ok();

                        // This may issue an unnecessary write on failure,
                        // but it doesn't matter in the grand scheme of things.
                        update_cached_statements_size(&conn, &shared.cached_statements_size);
                    }
                    Command::Execute {
                        query,
                        arguments,
                        persistent,
                        tx,
                        limit,
                    } => {
                        let iter = match execute::iter(&mut conn, query, arguments, persistent) {
                            Ok(iter) => iter,
                            Err(e) => {
                                tx.send(Err(e)).ok();
                                continue;
                            }
                        };

                        match limit {
                            None => {
                                for res in iter {
                                    let has_error = res.is_err();
                                    if tx.send(res).is_err() || has_error {
                                        break;
                                    }
                                }
                            }
                            Some(limit) => {
                                let mut iter = iter;
                                let mut rows_returned = 0;

                                while let Some(res) = iter.next() {
                                    if let Ok(ok) = &res {
                                        if ok.is_right() {
                                            rows_returned += 1;
                                            if rows_returned >= limit {
                                                drop(iter);
                                                let _ = tx.send(res);
                                                break;
                                            }
                                        }
                                    }
                                    let has_error = res.is_err();
                                    if tx.send(res).is_err() || has_error {
                                        break;
                                    }
                                }
                            }
                        }

                        update_cached_statements_size(&conn, &shared.cached_statements_size);
                    }
                    Command::Begin { tx, statement } => {
                        let mut depth = shared.transaction_depth.load(Ordering::Acquire);

                        if depth > 0 && !conn.handle.in_transaction() {
                            shared.transaction_depth.store(0, Ordering::Release);
                            depth = 0;
                        }

                        let is_custom_statement = statement.is_some();
                        let statement = match statement {
                            // custom `BEGIN` statements are not allowed if
                            // we're already in a transaction (we need to
                            // issue a `SAVEPOINT` instead)
                            Some(_) if depth > 0 => {
                                if tx.blocking_send(Err(Error::InvalidSavePointStatement)).is_err() {
                                    break;
                                }
                                continue;
                            }
                            Some(statement) => statement,
                            None => begin_transaction_sql(&params, depth),
                        };
                        let res = conn.handle.exec(statement.as_str()).and_then(|res| {
                            if is_custom_statement && !conn.handle.in_transaction() {
                                return Err(Error::BeginFailed);
                            }

                            shared.transaction_depth.fetch_add(1, Ordering::Release);

                            Ok(res)
                        });
                        let res_ok = res.is_ok();

                        if tx.blocking_send(res).is_err() && res_ok {
                            // The BEGIN was processed but not acknowledged. This means no
                            // `Transaction` was created and so there is no way to commit /
                            // rollback this transaction. We need to roll it back
                            // immediately otherwise it would remain started forever.
                            if let Err(error) =
                                conn.handle
                                    .exec(rollback_ansi_transaction_sql(depth + 1).as_str())
                                    .map(|_| {
                                        shared.transaction_depth.fetch_sub(1, Ordering::Release);
                                    })
                            {
                                if !conn.handle.in_transaction() {
                                    shared.transaction_depth.store(0, Ordering::Release);
                                } else {
                                    // The rollback failed. To prevent leaving the connection
                                    // in an inconsistent state we shutdown this worker which
                                    // causes any subsequent operation on the connection to fail.
                                    tracing::error!(%error, "failed to rollback cancelled transaction");
                                    break;
                                }
                            }
                        }
                    }
                    Command::Commit { tx } => {
                        let depth = shared.transaction_depth.load(Ordering::Acquire);

                        let res = if depth > 0 {
                            let res = conn.handle.exec(commit_ansi_transaction_sql(depth).as_str()).map(|_| {
                                shared.transaction_depth.fetch_sub(1, Ordering::Release);
                            });

                            if res.is_err() && !conn.handle.in_transaction() {
                                shared.transaction_depth.store(0, Ordering::Release);
                            }

                            res
                        } else {
                            Ok(())
                        };
                        let res_ok = res.is_ok();

                        if tx.blocking_send(res).is_err() && res_ok {
                            // The COMMIT was processed but not acknowledged. This means that
                            // the `Transaction` doesn't know it was committed and will try to
                            // rollback on drop. We need to ignore that rollback.
                            ignore_next_start_rollback = true;
                        }
                    }
                    Command::Rollback { tx } => {
                        if ignore_next_start_rollback && tx.is_none() {
                            ignore_next_start_rollback = false;
                            continue;
                        }

                        let depth = shared.transaction_depth.load(Ordering::Acquire);

                        let res = if depth > 0 {
                            if !conn.handle.in_transaction() {
                                shared.transaction_depth.store(0, Ordering::Release);
                                Ok(())
                            } else {
                                let res = conn
                                    .handle
                                    .exec(rollback_ansi_transaction_sql(depth).as_str())
                                    .map(|_| {
                                        shared.transaction_depth.fetch_sub(1, Ordering::Release);
                                    });

                                if res.is_err() && !conn.handle.in_transaction() {
                                    shared.transaction_depth.store(0, Ordering::Release);
                                    Ok(())
                                } else {
                                    res
                                }
                            }
                        } else {
                            Ok(())
                        };

                        let res_ok = res.is_ok();

                        if let Some(tx) = tx {
                            if tx.blocking_send(res).is_err() && res_ok {
                                // The ROLLBACK was processed but not acknowledged. This means
                                // that the `Transaction` doesn't know it was rolled back and
                                // will try to rollback again on drop. We need to ignore that
                                // rollback.
                                ignore_next_start_rollback = true;
                            }
                        }
                    }
                    #[cfg(feature = "sqlite-deserialize")]
                    Command::Serialize { schema, tx } => {
                        tx.send(serialize(&mut conn, schema)).ok();
                    }
                    #[cfg(feature = "sqlite-deserialize")]
                    Command::Deserialize {
                        schema,
                        data,
                        read_only,
                        tx,
                    } => {
                        tx.send(deserialize(&mut conn, schema, data, read_only)).ok();
                    }
                    Command::ClearCache { tx } => {
                        conn.statements.clear();
                        update_cached_statements_size(&conn, &shared.cached_statements_size);
                        tx.send(()).ok();
                    }
                    Command::UnlockDb { tx } => {
                        let (return_tx, return_rx) = flume::bounded(1);

                        conn = match tx.send((conn, return_tx)) {
                            // Lent out: wait until the caller's handle is dropped.
                            Ok(()) => match return_rx.recv() {
                                Ok(conn) => conn,
                                // The handle was leaked with the state; nothing is left to run.
                                Err(_) => return,
                            },
                            // The caller gave up before taking it.
                            Err(flume::SendError((conn, _))) => conn,
                        };
                    }
                    Command::Ping { tx } => {
                        tx.send(()).ok();
                    }
                    Command::Shutdown { tx } => {
                        // drop the connection references before sending confirmation
                        // and ending the command loop
                        drop(conn);
                        drop(shared);
                        let _ = tx.send(());
                        return;
                    }
                }
            }
        })?;

        establish_rx.recv_async().await.map_err(|_| Error::WorkerCrashed)?
    }

    /// Sends a command, after any rollback held back by [`start_rollback`](Self::start_rollback).
    async fn send(&mut self, command: Command) -> Result<(), Error> {
        self.flush().await?;
        self.command_tx
            .send_async((command, Span::current()))
            .await
            .map_err(|_| Error::WorkerCrashed)
    }

    /// Returns `true` if a rollback is waiting to be sent.
    pub(crate) fn should_flush(&self) -> bool {
        self.pending_rollbacks > 0
    }

    /// Sends the rollbacks held back by [`start_rollback`](Self::start_rollback), if any.
    pub(crate) async fn flush(&mut self) -> Result<(), Error> {
        while self.pending_rollbacks > 0 {
            self.command_tx
                .send_async((Command::Rollback { tx: None }, Span::current()))
                .await
                .map_err(|_| Error::WorkerCrashed)?;
            self.pending_rollbacks -= 1;
        }
        Ok(())
    }

    pub(crate) async fn prepare(&mut self, query: SqlStr) -> Result<SqliteStatement, Error> {
        self.oneshot_cmd(|tx| Command::Prepare { query, tx }).await?
    }

    pub(crate) async fn execute(
        &mut self,
        query: SqlStr,
        args: Option<SqliteArguments>,
        chan_size: usize,
        persistent: bool,
        limit: Option<usize>,
    ) -> Result<flume::Receiver<Result<Either<SqliteQueryResult, SqliteRow>, Error>>, Error> {
        let (tx, rx) = flume::bounded(chan_size);

        self.send(Command::Execute {
            query,
            arguments: args,
            persistent,
            tx,
            limit,
        })
        .await?;

        Ok(rx)
    }

    pub(crate) async fn begin(&mut self, statement: Option<SqlStr>) -> Result<(), Error> {
        self.begin_in_flight = true;
        let result = self.oneshot_cmd_with_ack(|tx| Command::Begin { tx, statement }).await;
        self.begin_in_flight = false;
        result?
    }

    pub(crate) async fn commit(&mut self) -> Result<(), Error> {
        self.oneshot_cmd_with_ack(|tx| Command::Commit { tx }).await?
    }

    pub(crate) async fn rollback(&mut self) -> Result<(), Error> {
        self.oneshot_cmd_with_ack(|tx| Command::Rollback { tx: Some(tx) })
            .await?
    }

    /// Queues a rollback without waiting. Never blocks: if the command channel is full, the
    /// rollback is sent before the next command instead.
    pub(crate) fn start_rollback(&mut self) -> Result<(), Error> {
        // A cancelled `BEGIN` either never reached the worker or is rolled back by it.
        if std::mem::take(&mut self.begin_in_flight) {
            return Ok(());
        }

        // Keep rollbacks in order behind ones already held back.
        if self.pending_rollbacks > 0 {
            self.pending_rollbacks += 1;
            return Ok(());
        }

        match self
            .command_tx
            .try_send((Command::Rollback { tx: None }, Span::current()))
        {
            Ok(()) => Ok(()),
            Err(flume::TrySendError::Full(_)) => {
                self.pending_rollbacks = 1;
                Ok(())
            }
            Err(flume::TrySendError::Disconnected(_)) => Err(Error::WorkerCrashed),
        }
    }

    pub(crate) async fn ping(&mut self) -> Result<(), Error> {
        self.oneshot_cmd(|tx| Command::Ping { tx }).await
    }

    #[cfg(feature = "sqlite-deserialize")]
    pub(crate) async fn deserialize(
        &mut self,
        schema: Option<SchemaName>,
        data: SqliteOwnedBuf,
        read_only: bool,
    ) -> Result<(), Error> {
        self.oneshot_cmd(|tx| Command::Deserialize {
            schema,
            data,
            read_only,
            tx,
        })
        .await?
    }

    #[cfg(feature = "sqlite-deserialize")]
    pub(crate) async fn serialize(&mut self, schema: Option<SchemaName>) -> Result<SqliteOwnedBuf, Error> {
        self.oneshot_cmd(|tx| Command::Serialize { schema, tx }).await?
    }

    async fn oneshot_cmd<F, T>(&mut self, command: F) -> Result<T, Error>
    where
        F: FnOnce(Reply<T>) -> Command,
    {
        let (tx, rx) = flume::bounded(1);

        self.send(command(tx)).await?;

        rx.recv_async().await.map_err(|_| Error::WorkerCrashed)
    }

    async fn oneshot_cmd_with_ack<F, T>(&mut self, command: F) -> Result<T, Error>
    where
        F: FnOnce(rendezvous_oneshot::Sender<T>) -> Command,
    {
        let (tx, rx) = rendezvous_oneshot::channel();

        self.send(command(tx)).await?;

        rx.recv().await.map_err(|_| Error::WorkerCrashed)
    }

    pub(crate) async fn clear_cache(&mut self) -> Result<(), Error> {
        self.oneshot_cmd(|tx| Command::ClearCache { tx }).await
    }

    /// Borrows the connection state from the worker thread, which waits until it is returned.
    pub(crate) async fn unlock_db(&mut self) -> Result<LentState, Error> {
        let (tx, rx) = flume::bounded(0);

        self.send(Command::UnlockDb { tx }).await?;

        let (state, return_tx) = rx.recv_async().await.map_err(|_| Error::WorkerCrashed)?;

        Ok(LentState {
            state: Some(state),
            return_tx,
        })
    }

    /// Asks the worker thread to shut down, returning a receiver that completes once it has
    /// closed the database.
    ///
    /// A `WorkerCrashed` error may be returned if the thread has already stopped.
    pub(crate) async fn shutdown(&mut self) -> Result<flume::Receiver<()>, Error> {
        let (tx, rx) = flume::bounded(1);

        self.send(Command::Shutdown { tx }).await?;

        Ok(rx)
    }
}

/// The connection state, lent out by the worker thread. Dropping it sends it back.
pub(crate) struct LentState {
    state: Option<ConnectionState>,
    return_tx: Reply<ConnectionState>,
}

impl Deref for LentState {
    type Target = ConnectionState;

    fn deref(&self) -> &ConnectionState {
        self.state.as_ref().expect("state is present until dropped")
    }
}

impl DerefMut for LentState {
    fn deref_mut(&mut self) -> &mut ConnectionState {
        self.state.as_mut().expect("state is present until dropped")
    }
}

impl Drop for LentState {
    fn drop(&mut self) {
        if let Some(state) = self.state.take() {
            // The channel has room for it, so this never blocks. If the worker is gone, the
            // state is dropped here, closing the database.
            let _ = self.return_tx.send(state);
        }
    }
}

/// Returns the statement that begins a transaction at `depth`: the configured `BEGIN` at depth
/// 0, otherwise a savepoint.
fn begin_transaction_sql(params: &EstablishParams, depth: usize) -> SqlStr {
    if depth == 0 {
        SqlStr::from_static(params.transaction_mode.begin_sql())
    } else {
        crate::transaction::begin_ansi_transaction_sql(depth)
    }
}

fn prepare(conn: &mut ConnectionState, query: SqlStr) -> Result<SqliteStatement, Error> {
    // prepare statement object (or checkout from cache)
    let statement = conn.statements.get(query.as_str(), true)?;

    let mut parameters = 0;
    let mut columns = None;
    let mut column_names = None;

    while let Some(statement) = statement.prepare_next(&mut conn.handle)? {
        parameters += statement.handle.bind_parameter_count();

        // the first non-empty statement is chosen as the statement we pull columns from
        if !statement.columns.is_empty() && columns.is_none() {
            columns = Some(Arc::clone(statement.columns));
            column_names = Some(Arc::clone(statement.column_names));
        }
    }

    Ok(SqliteStatement {
        sql: query,
        columns: columns.unwrap_or_default(),
        column_names: column_names.unwrap_or_default(),
        parameters,
    })
}

fn update_cached_statements_size(conn: &ConnectionState, size: &AtomicUsize) {
    size.store(conn.statements.len(), Ordering::Release);
}

// A oneshot channel where send completes only after the receiver receives the value.
mod rendezvous_oneshot {
    /// The receiver went away before taking the value.
    #[derive(Debug)]
    pub(super) struct Canceled;

    pub(super) fn channel<T>() -> (Sender<T>, Receiver<T>) {
        let (inner_tx, inner_rx) = flume::bounded(1);
        (Sender { inner: inner_tx }, Receiver { inner: inner_rx })
    }

    pub(super) struct Sender<T> {
        inner: flume::Sender<(T, flume::Sender<()>)>,
    }

    impl<T> Sender<T> {
        /// Sends `value`, then blocks the calling thread until the receiver has taken it.
        pub(super) fn blocking_send(self, value: T) -> Result<(), Canceled> {
            let (ack_tx, ack_rx) = flume::bounded(1);
            self.inner.send((value, ack_tx)).map_err(|_| Canceled)?;
            // Without a sender, the channel is freed once the receiver is dropped, dropping an
            // untaken value and its acknowledgement sender, which ends the wait below.
            drop(self);
            ack_rx.recv().map_err(|_| Canceled)
        }
    }

    pub(super) struct Receiver<T> {
        inner: flume::Receiver<(T, flume::Sender<()>)>,
    }

    impl<T> Receiver<T> {
        pub(super) async fn recv(self) -> Result<T, Canceled> {
            let (value, ack_tx) = self.inner.recv_async().await.map_err(|_| Canceled)?;
            // No await between taking the value and acknowledging it, so a dropped future cannot
            // leave the sender believing the value was lost.
            ack_tx.send(()).map_err(|_| Canceled)?;
            Ok(value)
        }
    }
}
