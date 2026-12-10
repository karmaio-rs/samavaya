// Ported from SQLx: sqlx-postgres/src/copy.rs

use std::borrow::Cow;
use std::ops::{Deref, DerefMut};

use bytes::Bytes;
use karmaio::buf::BufResult;
use karmaio::{io::AsyncRead, stream::Stream};

use crate::pool::{Pool, PoolConnection};
use crate::postgres::Postgres;
use crate::postgres::connection::PgConnection;
use crate::postgres::error::{Error, Result};
use crate::postgres::message::{
    BackendMessageFormat, CommandComplete, CopyData, CopyDone, CopyFail, CopyInResponse, CopyOutResponse,
    CopyResponseData, Query,
};
use crate::stream::try_stream;

/// How many bytes [`PgCopyIn::read_from`] reads from its source at a time.
const READ_CHUNK: usize = 64 * 1024;

impl PgConnection {
    /// Issue a `COPY FROM STDIN` statement and transition the connection to streaming data
    /// to Postgres. This is a more efficient way to import data into Postgres as compared to
    /// `INSERT` but requires one of a few specific data formats (text/CSV/binary).
    ///
    /// If `statement` is anything other than a `COPY ... FROM STDIN ...` command, an error is
    /// returned.
    ///
    /// Command examples and accepted formats for `COPY` data are shown here:
    /// <https://www.postgresql.org/docs/current/sql-copy.html>
    ///
    /// ### Note
    /// Call [PgCopyIn::finish] to complete the copy. Dropping the [PgCopyIn] aborts it.
    pub async fn copy_in_raw(&mut self, statement: &str) -> Result<PgCopyIn<&mut Self>> {
        PgCopyIn::begin(self, statement).await
    }

    /// Issue a `COPY TO STDOUT` statement and transition the connection to streaming data
    /// from Postgres. This is a more efficient way to export data from Postgres but
    /// arrives in chunks of one of a few data formats (text/CSV/binary).
    ///
    /// If `statement` is anything other than a `COPY ... TO STDOUT ...` command,
    /// an error is returned.
    ///
    /// Note that once this process has begun, unless you read the stream to completion,
    /// it can only be canceled in two ways:
    ///
    /// 1. by closing the connection, or:
    /// 2. by using another connection to kill the server process that is sending the data as shown
    ///    [in this StackOverflow answer](https://stackoverflow.com/a/35319598).
    ///
    /// If you don't read the stream to completion, the next time the connection is used it will
    /// need to read and discard all the remaining queued data, which could take some time.
    ///
    /// Command examples and accepted formats for `COPY` data are shown here:
    /// <https://www.postgresql.org/docs/current/sql-copy.html>
    pub async fn copy_out_raw(&mut self, statement: &str) -> Result<impl Stream<Item = Result<Bytes>> + '_> {
        pg_begin_copy_out(self, statement).await
    }
}

/// `COPY` directly on a pool, checking out one connection for the duration.
impl Pool<Postgres> {
    /// Issue a `COPY FROM STDIN` statement and begin streaming data to Postgres, on a connection
    /// acquired from the pool.
    ///
    /// See [`PgConnection::copy_in_raw`]. The connection returns to the pool when the
    /// [`PgCopyIn`] finishes or is dropped.
    pub async fn copy_in_raw(&self, statement: &str) -> Result<PgCopyIn<PoolConnection<Postgres>>> {
        PgCopyIn::begin(self.acquire().await?, statement).await
    }

    /// Issue a `COPY TO STDOUT` statement and begin streaming data from Postgres, on a connection
    /// acquired from the pool.
    ///
    /// See [`PgConnection::copy_out_raw`]. The connection returns to the pool when the stream
    /// ends or is dropped; a stream dropped part way is drained before the connection is reused.
    pub async fn copy_out_raw(&self, statement: &str) -> Result<impl Stream<Item = Result<Bytes>> + 'static> {
        pg_begin_copy_out(self.acquire().await?, statement).await
    }
}

/// The most data one `CopyData` message carries: 1 GiB - 1, less the format code and the
/// 4-byte length prefix.
pub const PG_COPY_MAX_DATA_LEN: usize = 0x3fffffff - 1 - 4;

/// A connection in streaming `COPY FROM STDIN` mode.
///
/// Created by [PgConnection::copy_in_raw].
///
/// ### Note
/// Call [PgCopyIn::finish] to complete the copy. A `PgCopyIn` dropped without calling
/// [`finish`](PgCopyIn::finish) or [`abort`](PgCopyIn::abort) aborts the copy: nothing is
/// written, and the connection drains the server's reply on its next use. Inside a transaction,
/// the failed copy also aborts the transaction.
#[must_use = "dropping a `PgCopyIn` aborts the copy; call `.finish()` to complete it"]
pub struct PgCopyIn<C: DerefMut<Target = PgConnection>> {
    conn: Option<C>,
    response: CopyResponseData,
}

impl<C: DerefMut<Target = PgConnection>> PgCopyIn<C> {
    async fn begin(mut conn: C, statement: &str) -> Result<Self> {
        conn.wait_until_ready().await?;
        conn.inner.stream.send(Query(statement)).await?;
        // The query ends with `ReadyForQuery` however the copy ends, so a copy that is
        // abandoned part way is drained on the connection's next use.
        conn.inner.pending_ready_for_query_count += 1;

        let response = conn.inner.stream.recv_expect::<CopyInResponse>().await?.0;

        Ok(PgCopyIn {
            conn: Some(conn),
            response,
        })
    }

    /// Returns `true` if Postgres is expecting data in text or CSV format.
    pub fn is_textual(&self) -> bool {
        self.response.format == 0
    }

    /// Returns the number of columns expected in the input.
    pub fn num_columns(&self) -> usize {
        assert_eq!(
            self.response.num_columns.unsigned_abs() as usize,
            self.response.format_codes.len(),
            "num_columns does not match format_codes.len()"
        );
        self.response.format_codes.len()
    }

    /// Check if a column is expecting data in text format (`true`) or binary format (`false`).
    ///
    /// ### Panics
    /// If `column` is out of range according to [`.num_columns()`][Self::num_columns].
    pub fn column_is_textual(&self, column: usize) -> bool {
        self.response.format_codes[column] == 0
    }

    /// Send a chunk of `COPY` data.
    ///
    /// The data is sent in chunks if it exceeds the maximum length of a `CopyData` message (1 GiB - 6
    /// bytes) and may be partially sent if this call is cancelled.
    ///
    /// If you're copying data from an `AsyncRead`, maybe consider [Self::read_from] instead.
    pub async fn send(&mut self, data: impl Deref<Target = [u8]>) -> Result<&mut Self> {
        for chunk in data.deref().chunks(PG_COPY_MAX_DATA_LEN) {
            self.conn
                .as_deref_mut()
                .expect("send_data: conn taken")
                .inner
                .stream
                .send(CopyData(chunk))
                .await?;
        }

        Ok(self)
    }

    /// Copy data from `source` to the database until `source` reaches its end.
    ///
    /// `source` is read in chunks of up to 64 KiB, and each chunk is sent as it arrives.
    ///
    /// ### Note: Completion Step Required
    /// You must still call either [Self::finish] or [Self::abort] to complete the process.
    pub async fn read_from(&mut self, mut source: impl AsyncRead) -> Result<&mut Self> {
        let conn: &mut PgConnection = self.conn.as_deref_mut().expect("copy_from: conn taken");
        let mut chunk = Vec::with_capacity(READ_CHUNK);

        loop {
            chunk.clear();
            let BufResult(read, returned) = source.read(chunk).await;
            chunk = returned;

            if read? == 0 {
                break;
            }

            conn.inner.stream.send(CopyData(&chunk[..])).await?;
        }

        Ok(self)
    }

    /// Signal that the `COPY` process should be aborted and any data received should be discarded.
    ///
    /// The given message can be used for indicating the reason for the abort in the database logs.
    ///
    /// The server is expected to respond with an error, so only _unexpected_ errors are returned.
    pub async fn abort(mut self, msg: impl Into<String>) -> Result<()> {
        let mut conn = self.conn.take().expect("PgCopyIn::fail_with: conn taken illegally");

        conn.inner.stream.send(CopyFail::new(msg)).await?;

        match conn.inner.stream.recv().await {
            Ok(msg) => Err(err_protocol!(
                "fail_with: expected ErrorResponse, got: {:?}",
                msg.format
            )),
            Err(Error::Database(e)) => {
                match e.code() {
                    Some(Cow::Borrowed("57014")) => {
                        // postgres abort received error code
                        conn.recv_ready_for_query().await?;
                        Ok(())
                    }
                    _ => Err(Error::Database(e)),
                }
            }
            Err(e) => Err(e),
        }
    }

    /// Signal that the `COPY` process is complete.
    ///
    /// The number of rows affected is returned.
    pub async fn finish(mut self) -> Result<u64> {
        let mut conn = self.conn.take().expect("CopyWriter::finish: conn taken illegally");

        conn.inner.stream.send(CopyDone).await?;
        let cc: CommandComplete = conn.inner.stream.recv_expect().await?;

        conn.recv_ready_for_query().await?;

        Ok(cc.rows_affected())
    }
}

impl<C: DerefMut<Target = PgConnection>> Drop for PgCopyIn<C> {
    fn drop(&mut self) {
        if let Some(mut conn) = self.conn.take() {
            conn.inner
                .stream
                .write_msg(CopyFail::new("PgCopyIn dropped without calling finish() or fail()"))
                .expect("BUG: PgCopyIn abort message should not be too large");

            // The server answers the `CopyFail` with an error and then the `ReadyForQuery`
            // counted in `begin`. The next use of the connection drains both, discarding the
            // error.
        }
    }
}

async fn pg_begin_copy_out<'c, C: DerefMut<Target = PgConnection> + 'c>(
    mut conn: C,
    statement: &str,
) -> Result<impl Stream<Item = Result<Bytes>> + 'c> {
    conn.wait_until_ready().await?;
    conn.inner.stream.send(Query(statement)).await?;
    // A stream dropped part way leaves data in flight, drained on the connection's next use.
    conn.inner.pending_ready_for_query_count += 1;

    let _: CopyOutResponse = conn.inner.stream.recv_expect().await?;

    let stream = try_stream! {
        loop {
            match conn.inner.stream.recv().await {
                Err(e) => {
                    conn.recv_ready_for_query().await?;
                    return Err(e);
                },
                Ok(msg) => match msg.format {
                    BackendMessageFormat::CopyData => r#yield!(msg.decode::<CopyData<Bytes>>()?.0),
                    BackendMessageFormat::CopyDone => {
                        let _ = msg.decode::<CopyDone>()?;
                        conn.inner.stream.recv_expect::<CommandComplete>().await?;
                        conn.recv_ready_for_query().await?;
                        return Ok(())
                    },
                    _ => return Err(err_protocol!("unexpected message format during copy out: {:?}", msg.format))
                }
            }
        }
    };

    Ok(stream)
}
