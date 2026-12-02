// Ported from SQLx: sqlx-core/src/net/mod.rs

//! Host names as written in connection URLs.

use std::fmt::{Debug, Display, Formatter};
use std::net::Ipv6Addr;

/// A host name or IP address, remembering whether it needs brackets in a URL.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct UrlHost {
    original: Box<str>,
    brackets: Brackets,
}

#[derive(Clone, PartialEq, Eq)]
enum Brackets {
    None,
    Included,
    Needed,
}

impl UrlHost {
    /// Returns `localhost`.
    #[cfg(feature = "mysql")]
    pub(crate) fn localhost() -> Self {
        Self {
            original: "localhost".into(),
            brackets: Brackets::None,
        }
    }

    fn check_brackets(&mut self) {
        if self.original.starts_with('[') && self.original.ends_with(']') {
            self.brackets = Brackets::Included;
        } else if self.original.parse::<Ipv6Addr>().is_ok() {
            // IPv6 address passed through `.host()`, should be bracketed in a URL
            self.brackets = Brackets::Needed;
        } else {
            self.brackets = Brackets::None;
        }
    }

    /// Replaces the host.
    pub(crate) fn set(&mut self, s: &str) {
        self.original = s.into();
        self.check_brackets();
    }

    /// Returns the host as it was given.
    pub(crate) fn original(&self) -> &str {
        &self.original
    }

    /// Returns the host without IPv6 brackets, as sockets and TLS expect it.
    pub(crate) fn stripped(&self) -> &str {
        self.original.trim_matches(&['[', ']'][..])
    }
}

impl From<String> for UrlHost {
    fn from(value: String) -> Self {
        let mut this = Self {
            original: value.into(),
            brackets: Brackets::None,
        };
        this.check_brackets();
        this
    }
}

impl Debug for UrlHost {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        Debug::fmt(&self.original, f)
    }
}

impl Display for UrlHost {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        if let Brackets::Needed = self.brackets {
            write!(f, "[{}]", self.original)
        } else {
            f.write_str(&self.original)
        }
    }
}
