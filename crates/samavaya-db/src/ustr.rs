// Ported from SQLx: sqlx-core/src/ext/ustr.rs

//! Cheaply cloned strings.

use std::borrow::Borrow;
use std::fmt::{self, Debug, Display, Formatter};
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::sync::Arc;

/// A micro-string: either a reference-counted string or a static string, so it is cheap to clone
/// everywhere.
#[derive(Clone, Eq)]
pub enum UStr {
    Static(&'static str),
    Shared(Arc<str>),
}

impl UStr {
    #[cfg_attr(
        not(any(feature = "postgres", feature = "mysql")),
        expect(dead_code, reason = "used by the network drivers")
    )]
    pub(crate) fn new(s: &str) -> Self {
        UStr::Shared(Arc::from(s.to_owned()))
    }

    /// Apply [str::strip_prefix], without copying if possible.
    #[cfg_attr(not(feature = "postgres"), expect(dead_code, reason = "used by the Postgres driver"))]
    pub(crate) fn strip_prefix(this: &Self, prefix: &str) -> Option<Self> {
        match this {
            UStr::Static(s) => s.strip_prefix(prefix).map(Self::Static),
            UStr::Shared(s) => s.strip_prefix(prefix).map(|s| Self::Shared(s.into())),
        }
    }
}

impl Deref for UStr {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        match self {
            UStr::Static(s) => s,
            UStr::Shared(s) => s,
        }
    }
}

impl Hash for UStr {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        // Forward the hash to the string representation of this
        // A derive(Hash) encodes the enum discriminant
        (**self).hash(state);
    }
}

impl Borrow<str> for UStr {
    #[inline]
    fn borrow(&self) -> &str {
        self
    }
}

impl PartialEq<UStr> for UStr {
    fn eq(&self, other: &UStr) -> bool {
        (**self).eq(&**other)
    }
}

impl From<&'static str> for UStr {
    #[inline]
    fn from(s: &'static str) -> Self {
        UStr::Static(s)
    }
}

impl<'a> From<&'a UStr> for UStr {
    fn from(value: &'a UStr) -> Self {
        value.clone()
    }
}

impl From<String> for UStr {
    #[inline]
    fn from(s: String) -> Self {
        UStr::Shared(s.into())
    }
}

impl Debug for UStr {
    #[inline]
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.pad(self)
    }
}

impl Display for UStr {
    #[inline]
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.pad(self)
    }
}
