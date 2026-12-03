//! Protocol compression (decision 0006). Not in SQLx.

use std::str::FromStr;

use crate::error::Error;

/// Whether a MySQL connection compresses its traffic.
///
/// Compression trades CPU time and some latency per round trip for less data on the wire. It
/// helps on slow links and with large, repetitive results, and usually hurts when the database
/// is on the same network as the application.
///
/// See [`MySqlConnectOptions::compression`](super::MySqlConnectOptions::compression).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
#[cfg_attr(docsrs, doc(cfg(feature = "mysql-compression")))]
pub enum MySqlCompression {
    /// Send everything uncompressed. The default.
    #[default]
    Disabled,
    /// Compress with zlib, if the server offers it; otherwise the connection is uncompressed.
    /// Supported by every MySQL and MariaDB version.
    Zlib,
}

impl FromStr for MySqlCompression {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Error> {
        Ok(match &*s.to_ascii_lowercase() {
            "disabled" | "uncompressed" => MySqlCompression::Disabled,
            "zlib" => MySqlCompression::Zlib,

            _ => {
                return Err(Error::Configuration(
                    format!("unknown value {s:?} for `compression`").into(),
                ));
            }
        })
    }
}
