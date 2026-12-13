//! Connection URLs: `scheme://user:password@host:port/database?key=value`.
//!
//! This parses just what a database connection URL needs, in place of the `url` crate, whose
//! international domain name support pulls in a large Unicode stack. The accessors mirror the
//! `url` crate's names so the parsers ported from SQLx read the same: components are returned
//! as written (still percent-encoded), and only [`Url::query_pairs`] decodes.

use std::borrow::Cow;
#[cfg(feature = "_net")]
use std::net::Ipv6Addr;

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};

#[cfg(feature = "_net")]
use crate::error::Error;

#[cfg(feature = "_net")]
/// A parsed connection URL, borrowing from the string it was parsed from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Url<'a> {
    username: &'a str,
    password: Option<&'a str>,
    host: Option<&'a str>,
    port: Option<u16>,
    path: &'a str,
    query: Option<&'a str>,
}

#[cfg(feature = "_net")]
impl<'a> Url<'a> {
    /// Parses `url`, rejecting a missing or malformed scheme, an unclosed or invalid IPv6
    /// address and a port that is not a number up to 65535. A `#fragment` is ignored.
    pub(crate) fn parse(url: &'a str) -> Result<Self, Error> {
        let (_scheme, rest) = url
            .split_once(':')
            .filter(|(scheme, _)| is_scheme(scheme))
            .ok_or_else(|| invalid("it does not start with a scheme"))?;
        let rest = rest.split_once('#').map_or(rest, |(rest, _)| rest);
        let (rest, query) = match rest.split_once('?') {
            Some((rest, query)) => (rest, Some(query)),
            None => (rest, None),
        };

        let mut parsed = Url {
            username: "",
            password: None,
            host: None,
            port: None,
            path: rest,
            query,
        };
        let Some(rest) = rest.strip_prefix("//") else {
            return Ok(parsed);
        };

        let (authority, path) = rest.find('/').map_or((rest, ""), |i| rest.split_at(i));
        parsed.path = path;

        // The last `@` ends the user info, so an unencoded `@` in a username or password
        // still parses.
        let host_and_port = match authority.rsplit_once('@') {
            Some((userinfo, host_and_port)) => {
                match userinfo.split_once(':') {
                    Some((username, password)) => {
                        parsed.username = username;
                        parsed.password = Some(password);
                    }
                    None => parsed.username = userinfo,
                }
                host_and_port
            }
            None => authority,
        };

        let (host, port) = if host_and_port.starts_with('[') {
            let end = host_and_port
                .find(']')
                .ok_or_else(|| invalid("its IPv6 address is not closed by `]`"))?;
            host_and_port[1..end]
                .parse::<Ipv6Addr>()
                .map_err(|_| invalid("its IPv6 address is invalid"))?;
            let (host, port) = host_and_port.split_at(end + 1);
            let port = match port {
                "" => None,
                port => Some(port.strip_prefix(':').ok_or_else(|| invalid("its host is invalid"))?),
            };
            (host, port)
        } else {
            match host_and_port.split_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (host_and_port, None),
            }
        };

        parsed.host = Some(host).filter(|host| !host.is_empty());
        parsed.port = match port {
            None | Some("") => None,
            Some(port) => Some(port.parse().map_err(|_| invalid("its port is invalid"))?),
        };
        Ok(parsed)
    }

    /// The username as written, or an empty string.
    pub(crate) fn username(&self) -> &'a str {
        self.username
    }

    /// The password as written.
    pub(crate) fn password(&self) -> Option<&'a str> {
        self.password
    }

    /// The host as written, with an IPv6 address in its brackets. An empty host is `None`.
    pub(crate) fn host_str(&self) -> Option<&'a str> {
        self.host
    }

    /// The port.
    pub(crate) fn port(&self) -> Option<u16> {
        self.port
    }

    /// The path as written, with its leading `/`.
    pub(crate) fn path(&self) -> &'a str {
        self.path
    }

    /// The decoded `key=value` pairs of the query string.
    pub(crate) fn query_pairs(&self) -> impl Iterator<Item = (Cow<'a, str>, Cow<'a, str>)> {
        query_pairs(self.query.unwrap_or_default())
    }
}

/// Decodes an `application/x-www-form-urlencoded` query string into `key=value` pairs: `+` is
/// a space, invalid UTF-8 is replaced, and empty segments are skipped.
pub(crate) fn query_pairs(query: &str) -> impl Iterator<Item = (Cow<'_, str>, Cow<'_, str>)> {
    query.split('&').filter(|pair| !pair.is_empty()).map(|pair| {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        (form_decode(key), form_decode(value))
    })
}

fn form_decode(s: &str) -> Cow<'_, str> {
    if s.contains('+') {
        Cow::Owned(
            percent_decode_str(&s.replace('+', " "))
                .decode_utf8_lossy()
                .into_owned(),
        )
    } else {
        percent_decode_str(s).decode_utf8_lossy()
    }
}

#[cfg(feature = "_net")]
/// Characters a username, password or path segment may hold unencoded: RFC 3986's unreserved
/// characters.
const COMPONENT: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');

/// Characters a form-encoded query key or value may hold unencoded; a space becomes `+`.
const FORM: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'*')
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b' ');

/// Writes a connection URL one component at a time, encoding each as it goes. Call the methods
/// in URL order.
#[derive(Debug)]
pub(crate) struct UrlBuf {
    url: String,
    query_started: bool,
}

impl UrlBuf {
    #[cfg(feature = "_net")]
    /// Starts a URL with `scheme://`.
    pub(crate) fn new(scheme: &str) -> Self {
        Self::from_raw(format!("{scheme}://"))
    }

    /// Starts a URL with text the caller has already encoded.
    pub(crate) fn from_raw(url: String) -> Self {
        Self {
            url,
            query_started: false,
        }
    }

    #[cfg(feature = "_net")]
    /// Writes `username[:password]@`.
    pub(crate) fn userinfo(&mut self, username: &str, password: Option<&str>) -> &mut Self {
        self.url.extend(utf8_percent_encode(username, COMPONENT));
        if let Some(password) = password {
            self.url.push(':');
            self.url.extend(utf8_percent_encode(password, COMPONENT));
        }
        self.url.push('@');
        self
    }

    #[cfg(feature = "_net")]
    /// Writes the host, which the caller has encoded if it needs it, and the port.
    pub(crate) fn host(&mut self, host: &str, port: u16) -> &mut Self {
        self.url.push_str(host);
        self.url.push(':');
        self.url.push_str(&port.to_string());
        self
    }

    #[cfg(feature = "_net")]
    /// Writes `/` and the encoded path segment.
    pub(crate) fn path(&mut self, segment: &str) -> &mut Self {
        self.url.push('/');
        self.url.extend(utf8_percent_encode(segment, COMPONENT));
        self
    }

    /// Appends a form-encoded `key=value` pair to the query string.
    pub(crate) fn append_pair(&mut self, key: &str, value: &str) -> &mut Self {
        self.url.push(if self.query_started { '&' } else { '?' });
        self.query_started = true;
        form_encode(&mut self.url, key);
        self.url.push('=');
        form_encode(&mut self.url, value);
        self
    }

    /// The finished URL.
    pub(crate) fn finish(&mut self) -> String {
        std::mem::take(&mut self.url)
    }
}

fn form_encode(out: &mut String, s: &str) {
    for part in utf8_percent_encode(s, FORM) {
        out.push_str(&part.replace(' ', "+"));
    }
}

#[cfg(feature = "_net")]
fn is_scheme(scheme: &str) -> bool {
    let mut chars = scheme.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

#[cfg(feature = "_net")]
/// The error for a malformed URL. It leaves the URL out, since it may hold a password.
fn invalid(reason: &str) -> Error {
    Error::Configuration(format!("invalid connection URL: {reason}").into())
}

#[cfg(all(test, feature = "_net"))]
mod tests {
    use super::*;

    #[test]
    fn test_parse_reads_every_component() {
        let url = Url::parse("postgres://user:pa%20ss@db.example.com:5433/app?sslmode=require&x=a+b#frag").unwrap();
        assert_eq!(url.username(), "user");
        assert_eq!(url.password(), Some("pa%20ss"));
        assert_eq!(url.host_str(), Some("db.example.com"));
        assert_eq!(url.port(), Some(5433));
        assert_eq!(url.path(), "/app");
        let pairs: Vec<_> = url.query_pairs().collect();
        assert_eq!(
            pairs,
            [("sslmode".into(), "require".into()), ("x".into(), "a b".into())]
        );
    }

    #[test]
    fn test_parse_splits_user_info_at_the_last_at_sign() {
        let url = Url::parse("mysql://user@host:p@ss@hostname:3306/db").unwrap();
        assert_eq!(url.username(), "user@host");
        assert_eq!(url.password(), Some("p@ss"));
        assert_eq!(url.host_str(), Some("hostname"));
    }

    #[test]
    fn test_parse_keeps_ipv6_brackets() {
        let url = Url::parse("postgres://[2001:db8::1]:5432/db").unwrap();
        assert_eq!(url.host_str(), Some("[2001:db8::1]"));
        assert_eq!(url.port(), Some(5432));

        let url = Url::parse("postgres://[::1]/db").unwrap();
        assert_eq!(url.host_str(), Some("[::1]"));
        assert_eq!(url.port(), None);
    }

    #[test]
    fn test_parse_treats_an_empty_host_as_none() {
        let url = Url::parse("postgres:///db?host=/tmp").unwrap();
        assert_eq!(url.host_str(), None);
        assert_eq!(url.path(), "/db");

        let url = Url::parse("postgres://").unwrap();
        assert_eq!(url.host_str(), None);
        assert_eq!(url.path(), "");
    }

    #[test]
    fn test_parse_reads_a_url_without_authority() {
        let url = Url::parse("sqlite:data.db?mode=ro").unwrap();
        assert_eq!(url.host_str(), None);
        assert_eq!(url.path(), "data.db");
        assert_eq!(url.query_pairs().count(), 1);
    }

    #[test]
    fn test_parse_rejects_malformed_urls() {
        for url in [
            "no scheme",
            "1pg://host",
            "postgres://host:port/db",
            "postgres://host:70000/db",
            "postgres://[::1/db",
            "postgres://[nope]/db",
            "postgres://[::1]x/db",
        ] {
            assert!(Url::parse(url).is_err(), "{url} should not parse");
        }
    }

    #[test]
    fn test_parse_errors_leave_the_password_out() {
        let error = Url::parse("postgres://user:secret@host:nope/db").unwrap_err();
        assert!(!error.to_string().contains("secret"));
    }

    #[test]
    fn test_url_buf_encodes_each_component() {
        let url = UrlBuf::new("postgres")
            .userinfo("us@er", Some("p@ss word"))
            .host("[::1]", 5432)
            .path("my db")
            .append_pair("options", "-c a=b")
            .append_pair("k", "&")
            .finish();
        assert_eq!(
            url,
            "postgres://us%40er:p%40ss%20word@[::1]:5432/my%20db?options=-c+a%3Db&k=%26"
        );
    }

    #[test]
    fn test_url_buf_round_trips_through_parse() {
        let built = UrlBuf::new("mysql")
            .userinfo("u:s", Some("p/w?#"))
            .host("h", 1)
            .path("d/b")
            .append_pair("a b", "c+d")
            .finish();
        let url = Url::parse(&built).unwrap();
        let decode = |s: &str| percent_decode_str(s).decode_utf8().unwrap().into_owned();
        assert_eq!(decode(url.username()), "u:s");
        assert_eq!(decode(url.password().unwrap()), "p/w?#");
        assert_eq!(decode(url.path()), "/d/b");
        assert_eq!(url.query_pairs().collect::<Vec<_>>(), [("a b".into(), "c+d".into())]);
    }
}
