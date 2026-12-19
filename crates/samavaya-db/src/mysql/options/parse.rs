// Ported from SQLx: sqlx-mysql/src/options/parse.rs

use std::str::FromStr;

use crate::mysql::{MySqlSslMode, error::Error};
use crate::url::{Url, UrlBuf, percent_decode};

use super::MySqlConnectOptions;

impl MySqlConnectOptions {
    pub(crate) fn parse_from_url(url: &Url<'_>) -> Result<Self, Error> {
        let mut options = Self::new();

        if let Some(host) = url.host_str() {
            options = options.host(host);
        }

        if let Some(port) = url.port() {
            options = options.port(port);
        }

        let username = url.username();
        if !username.is_empty() {
            options = options.username(&percent_decode(username).map_err(Error::config)?);
        }

        if let Some(password) = url.password() {
            options = options.password(&percent_decode(password).map_err(Error::config)?);
        }

        let path = url.path().trim_start_matches('/');
        if !path.is_empty() {
            options = options.database(&percent_decode(path).map_err(Error::config)?);
        }

        for (key, value) in url.query_pairs() {
            match &*key {
                "sslmode" | "ssl-mode" => {
                    options = options.ssl_mode(value.parse().map_err(Error::config)?);
                }

                "sslca" | "ssl-ca" => {
                    options = if value == "system" {
                        options.ssl_ca_system()
                    } else {
                        options.ssl_ca(&*value)
                    };
                }

                "charset" => {
                    options = options.charset(&value);
                }

                "collation" => {
                    options = options.collation(&value);
                }

                "sslcert" | "ssl-cert" => options = options.ssl_client_cert(&*value),

                "sslkey" | "ssl-key" => options = options.ssl_client_key(&*value),

                "tls-sni-servername" => options = options.tls_sni_servername(&value),

                "statement-cache-capacity" => {
                    options = options.statement_cache_capacity(value.parse().map_err(Error::config)?);
                }

                "socket" => {
                    options = options.socket(&*value);
                }

                "timezone" | "time-zone" => {
                    options = options.timezone(Some(value.to_string()));
                }

                #[cfg(feature = "mysql-compression")]
                "compression" => {
                    options = options.compression(value.parse()?);
                }

                #[cfg(not(feature = "mysql-compression"))]
                "compression" => {
                    return Err(Error::Configuration(
                        "the `compression` URL parameter needs the `mysql-compression` feature".into(),
                    ));
                }

                _ => {}
            }
        }

        Ok(options)
    }

    pub(crate) fn build_url(&self) -> String {
        let mut url = UrlBuf::new("mysql");
        url.userinfo(&self.username, self.password.as_deref())
            .host(self.host.original(), self.port);

        if let Some(database) = &self.database {
            url.path(database);
        }

        let ssl_mode = match self.ssl_options.ssl_mode {
            MySqlSslMode::Disabled => "DISABLED",
            MySqlSslMode::Preferred => "PREFERRED",
            MySqlSslMode::Required => "REQUIRED",
            MySqlSslMode::VerifyCa => "VERIFY_CA",
            MySqlSslMode::VerifyIdentity => "VERIFY_IDENTITY",
        };
        url.append_pair("ssl-mode", ssl_mode);

        if let Some(ssl_ca) = &self.ssl_options.ssl_ca {
            url.append_pair("ssl-ca", &ssl_ca.to_string());
        }

        url.append_pair("charset", &self.charset);

        #[cfg(feature = "mysql-compression")]
        if self.compression == crate::mysql::MySqlCompression::Zlib {
            url.append_pair("compression", "zlib");
        }

        if let Some(collation) = &self.collation {
            url.append_pair("collation", collation);
        }

        if let Some(ssl_client_cert) = &self.ssl_options.ssl_client_cert {
            url.append_pair("ssl-cert", &ssl_client_cert.to_string());
        }

        if let Some(ssl_client_key) = &self.ssl_options.ssl_client_key {
            url.append_pair("ssl-key", &ssl_client_key.to_string());
        }

        url.append_pair("statement-cache-capacity", &self.statement_cache_capacity.to_string());

        if let Some(socket) = &self.socket {
            url.append_pair("socket", &socket.to_string_lossy());
        }

        url.finish()
    }
}

impl FromStr for MySqlConnectOptions {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Error> {
        Self::parse_from_url(&Url::parse(s)?)
    }
}

#[test]
fn it_parses_username_with_at_sign_correctly() {
    let url = "mysql://user@hostname:password@hostname:5432/database";
    let opts = MySqlConnectOptions::from_str(url).unwrap();

    assert_eq!("user@hostname", &opts.username);
}

#[test]
fn it_parses_password_with_non_ascii_chars_correctly() {
    let url = "mysql://username:p@ssw0rd@hostname:5432/database";
    let opts = MySqlConnectOptions::from_str(url).unwrap();

    assert_eq!(Some("p@ssw0rd".into()), opts.password);
}

#[test]
fn it_returns_the_parsed_url() {
    let url = "mysql://username:p@ssw0rd@hostname:3306/database";
    let opts = MySqlConnectOptions::from_str(url).unwrap();

    assert_eq!(
        opts.build_url(),
        "mysql://username:p%40ssw0rd@hostname:3306/database?ssl-mode=PREFERRED&charset=utf8mb4&statement-cache-capacity=100"
    );
}

#[test]
fn it_parses_timezone() {
    let opts: MySqlConnectOptions = "mysql://user:password@hostname/database?timezone=%2B08:00"
        .parse()
        .unwrap();
    assert_eq!(opts.timezone.as_deref(), Some("+08:00"));

    let opts: MySqlConnectOptions = "mysql://user:password@hostname/database?time-zone=%2B08:00"
        .parse()
        .unwrap();
    assert_eq!(opts.timezone.as_deref(), Some("+08:00"));
}

#[test]
fn ipv6_url_round_trips() {
    let url = "mysql://username:p%40ssw0rd@[2001:db8::1]:3306/database";

    let opts = MySqlConnectOptions::from_str(url).unwrap();

    assert_eq!(opts.host.original(), "[2001:db8::1]");
    assert_eq!(opts.host.stripped(), "2001:db8::1");

    assert_eq!(
        opts.build_url(),
        // `build_url()` adds some parameters that weren't in the URL originally,
        // but this should not be harmful
        "mysql://username:p%40ssw0rd@[2001:db8::1]:3306/database?ssl-mode=PREFERRED&charset=utf8mb4&statement-cache-capacity=100"
    )
}

#[test]
fn it_parses_ssl_ca_system_as_the_system_trust_store() {
    use crate::net::tls::{CertificateInput, RootCerts};

    let opts = MySqlConnectOptions::from_str("mysql://localhost/?ssl-mode=VERIFY_IDENTITY&ssl-ca=system").unwrap();
    assert!(matches!(opts.ssl_options.ssl_ca, Some(RootCerts::System)));
    assert!(opts.build_url().contains("ssl-ca=system"));

    // A file named `system` needs a path.
    let opts = MySqlConnectOptions::from_str("mysql://localhost/?ssl-ca=./system").unwrap();
    assert!(matches!(
        opts.ssl_options.ssl_ca,
        Some(RootCerts::Certificates(CertificateInput::File(_)))
    ));
}
