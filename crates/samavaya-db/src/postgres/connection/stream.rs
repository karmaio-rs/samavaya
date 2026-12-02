// Ported from SQLx: sqlx-postgres/src/connection/stream.rs

use std::collections::BTreeMap;
use std::str::FromStr;

use bytes::{Buf, BytesMut};
use karmaio::io::framed::Decoder;

use crate::error::Error;
use crate::io::ProtocolEncode;
use crate::logger::{dynamic_enabled, dynamic_event};
use crate::net::socket::Socket;
use crate::net::transport::Transport;
use crate::postgres::connection::tls::maybe_upgrade;
use crate::postgres::listener::NotificationBuffer;
use crate::postgres::message::{
    BackendMessage, BackendMessageFormat, EncodeMessage, FrontendMessage, Notice, Notification, ParameterStatus,
    ReceivedMessage,
};
use crate::postgres::{PgConnectOptions, PgDatabaseError, PgSeverity};

/// The most undecoded bytes a connection retains. A single Postgres message carries at most
/// 1 GiB of data, plus its header and whatever was read ahead of it.
const MAX_BUFFER: usize = (1 << 30) + (64 << 10);

// the stream is a separate type from the connection to uphold the invariant where an instantiated
// [PgConnection] is a **valid** connection to postgres

// when a new connection is asked for, we work directly on the [PgStream] type until the
// connection is fully established

// in other words, `self` in any PgConnection method is a live connection to postgres that
// is fully prepared to receive queries

pub struct PgStream {
    // TCP, Unix socket or TLS transport, framed into backend messages. Receives and flushes
    // resume after a dropped future, so a cancelled query's replies are drained on next use.
    inner: Socket<PgCodec>,

    // notifications received while a listener's connection runs other queries, kept for it
    pub(crate) notifications: Option<NotificationBuffer>,

    pub(crate) parameter_statuses: BTreeMap<String, String>,

    pub(crate) server_version_num: Option<u32>,
}

impl PgStream {
    pub(super) async fn connect(options: &PgConnectOptions) -> Result<Self, Error> {
        let transport = match options.make_socket_path() {
            // TLS is never used over Unix domain sockets, as in libpq.
            #[cfg(unix)]
            Some(ref path) => Transport::connect_unix(path).await?,
            #[cfg(not(unix))]
            Some(_) => {
                return Err(Error::Configuration(
                    "Unix domain sockets are not supported on this platform".into(),
                ));
            }
            None => {
                let host = options
                    .hostaddr
                    .map_or_else(|| options.host.stripped().to_owned(), |addr| addr.to_string());
                let transport = Transport::connect_tcp(&host, options.port).await?;
                maybe_upgrade(transport, options).await?
            }
        };

        Ok(Self {
            inner: Socket::new(transport, PgCodec, MAX_BUFFER),
            notifications: None,
            parameter_statuses: BTreeMap::default(),
            server_version_num: None,
        })
    }

    /// Queues a value that encodes itself, such as the startup message.
    #[inline(always)]
    pub(crate) fn write(&mut self, value: impl ProtocolEncode) -> Result<(), Error> {
        value.encode(self.inner.write_buffer_mut())
    }

    /// Queues a frontend message.
    #[inline(always)]
    pub(crate) fn write_msg(&mut self, message: impl FrontendMessage) -> Result<(), Error> {
        self.write(EncodeMessage(message))
    }

    /// Returns `true` if queued messages have not been fully written.
    #[inline]
    pub(crate) fn needs_flush(&self) -> bool {
        self.inner.needs_flush()
    }

    /// Writes all queued messages. Dropping the future pauses the write; the next call resumes it.
    pub(crate) async fn flush(&mut self) -> Result<(), Error> {
        Ok(self.inner.flush().await?)
    }

    /// Flushes queued messages, then shuts down the write direction.
    pub(crate) async fn shutdown(&mut self) -> Result<(), Error> {
        Ok(self.inner.close().await?)
    }

    pub(crate) async fn send<T>(&mut self, message: T) -> Result<(), Error>
    where
        T: FrontendMessage,
    {
        self.write_msg(message)?;
        self.flush().await?;
        Ok(())
    }

    // Expect a specific type and format
    pub(crate) async fn recv_expect<B: BackendMessage>(&mut self) -> Result<B, Error> {
        self.recv().await?.decode()
    }

    /// Receives the next message. Dropping the future pauses the read; the next call resumes it
    /// and returns the same message.
    pub(crate) async fn recv_unchecked(&mut self) -> Result<ReceivedMessage, Error> {
        self.inner.recv().await
    }

    // Get the next message from the server
    // May wait for more data from the server
    pub(crate) async fn recv(&mut self) -> Result<ReceivedMessage, Error> {
        loop {
            let message = self.recv_unchecked().await?;

            match message.format {
                BackendMessageFormat::ErrorResponse => {
                    // An error returned from the database server.
                    return Err(message.decode::<PgDatabaseError>()?.into());
                }

                BackendMessageFormat::NotificationResponse => {
                    if let Some(buffer) = &self.notifications {
                        let notification: Notification = message.decode()?;
                        buffer.borrow_mut().push_back(notification);
                    }

                    // The server may send a notification at any time, e.g. to
                    // a connection that ran `LISTEN` itself, or behind a
                    // transaction-mode pooler that shares one that did.
                    // A connection that isn't a listener drops it.
                    continue;
                }

                BackendMessageFormat::ParameterStatus => {
                    // informs the frontend about the current (initial)
                    // setting of backend parameters

                    let ParameterStatus { name, value } = message.decode()?;
                    // TODO: handle `client_encoding`, `DateStyle` change

                    match name.as_str() {
                        "server_version" => {
                            self.server_version_num = parse_server_version(&value);
                        }
                        _ => {
                            self.parameter_statuses.insert(name, value);
                        }
                    }

                    continue;
                }

                BackendMessageFormat::NoticeResponse => {
                    // do we need this to be more configurable?
                    // if you are reading this comment and think so, open an issue

                    let notice: Notice = message.decode()?;

                    let level = match notice.severity() {
                        PgSeverity::Fatal | PgSeverity::Panic | PgSeverity::Error => tracing::Level::ERROR,
                        PgSeverity::Warning => tracing::Level::WARN,
                        PgSeverity::Notice => tracing::Level::INFO,
                        PgSeverity::Debug => tracing::Level::DEBUG,
                        PgSeverity::Info | PgSeverity::Log => tracing::Level::TRACE,
                    };

                    if dynamic_enabled!(target: "samavaya::postgres::notice", level) {
                        dynamic_event!(
                            target: "samavaya::postgres::notice",
                            level,
                            message = notice.message()
                        );
                    }

                    continue;
                }

                _ => {}
            }

            return Ok(message);
        }
    }
}

/// Splits received bytes into backend messages.
pub(crate) struct PgCodec;

impl Decoder for PgCodec {
    type Item = ReceivedMessage;
    type Error = Error;

    fn decode(&mut self, buf: &mut BytesMut) -> Result<Option<ReceivedMessage>, Error> {
        // all packets in postgres start with a 5-byte header
        // this header contains the message type and the total length of the message
        let Some(mut header) = buf.get(..5) else {
            buf.reserve(5 - buf.len());
            return Ok(None);
        };

        let format = BackendMessageFormat::try_from_u8(header.get_u8())?;

        let message_len = header.get_u32() as usize;

        // the length counts itself, so anything shorter is corrupt
        if message_len < 4 {
            return Err(err_protocol!(
                "message length {message_len} is shorter than its own prefix"
            ));
        }

        let expected_len = message_len
            .checked_add(1)
            // this shouldn't really happen but is mostly a sanity check
            .ok_or_else(|| err_protocol!("message_len + 1 overflows usize: {message_len}"))?;

        if buf.len() < expected_len {
            // tell the reader how much more to read
            buf.reserve(expected_len - buf.len());
            return Ok(None);
        }

        // pop off the format code since it's not counted in `message_len`
        buf.advance(1);

        // consume the message, including the length prefix
        let mut contents = buf.split_to(message_len).freeze();

        // cut off the length prefix
        contents.advance(4);

        Ok(Some(ReceivedMessage { format, contents }))
    }
}

// reference:
// https://github.com/postgres/postgres/blob/6feebcb6b44631c3dc435e971bd80c2dd218a5ab/src/interfaces/libpq/fe-exec.c#L1030-L1065
fn parse_server_version(s: &str) -> Option<u32> {
    let mut parts = Vec::<u32>::with_capacity(3);

    let mut from = 0;
    let mut chs = s.char_indices().peekable();
    while let Some((i, ch)) = chs.next() {
        match ch {
            '.' => {
                if let Ok(num) = u32::from_str(&s[from..i]) {
                    parts.push(num);
                    from = i + 1;
                } else {
                    break;
                }
            }
            _ if ch.is_ascii_digit() => {
                if chs.peek().is_none() {
                    if let Ok(num) = u32::from_str(&s[from..]) {
                        parts.push(num);
                    }
                    break;
                }
            }
            _ => {
                if let Ok(num) = u32::from_str(&s[from..i]) {
                    parts.push(num);
                }
                break;
            }
        };
    }

    let version_num = match parts.as_slice() {
        [major, minor, rev] => (100 * major + minor) * 100 + rev,
        [major, minor] if *major >= 10 => 100 * 100 * major + minor,
        [major, minor] => (100 * major + minor) * 100,
        [major] => 100 * 100 * major,
        _ => return None,
    };

    Some(version_num)
}

#[cfg(test)]
mod tests {
    use super::parse_server_version;

    #[test]
    fn test_parse_server_version_num() {
        // old style
        assert_eq!(parse_server_version("9.6.1"), Some(90601));
        // new style
        assert_eq!(parse_server_version("10.1"), Some(100001));
        // old style without minor version
        assert_eq!(parse_server_version("9.6devel"), Some(90600));
        // new style without minor version, e.g.  */
        assert_eq!(parse_server_version("10devel"), Some(100000));
        assert_eq!(parse_server_version("13devel87"), Some(130000));
        // unknown
        assert_eq!(parse_server_version("unknown"), None);
    }
}
