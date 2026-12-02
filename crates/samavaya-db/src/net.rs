//! Network transports for the Postgres and MySQL drivers.
//!
//! A [`Socket`](socket::Socket) frames a protocol over a [`Transport`](transport::Transport)
//! using karmaio's framed reader and writer. Both keep their in-flight operation inside
//! themselves, so dropping a `recv` or `flush` future pauses the I/O instead of losing it: the
//! next call resumes it, with no received bytes lost and no queued bytes written twice. This is
//! what lets a connection drain the replies of a dropped query on its next use.

pub(crate) mod socket;
pub(crate) mod tls;
pub(crate) mod transport;
mod url_host;

pub(crate) use url_host::UrlHost;

#[cfg(test)]
mod tests;
