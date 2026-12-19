// Ported from SQLx: sqlx-postgres/src/options/parse.rs

use crate::postgres::error::Error;
use crate::postgres::{PgConnectOptions, PgSslMode};
use crate::url::{Url, UrlBuf, percent_decode, percent_encode};
use std::net::IpAddr;
use std::str::FromStr;

impl PgConnectOptions {
    pub(crate) fn parse_from_url(url: &Url<'_>) -> Result<Self, Error> {
        let mut options = Self::new_without_pgpass();

        if let Some(host) = url.host_str() {
            let host_decoded = percent_decode(host).map_err(Error::config)?;
            options = match host_decoded.starts_with('/') {
                true => options.socket(&*host_decoded),
                false => options.host(host),
            }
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

                "sslrootcert" | "ssl-root-cert" | "ssl-ca" => {
                    options = if value == "system" {
                        options.ssl_root_cert_system()
                    } else {
                        options.ssl_root_cert(&*value)
                    };
                }

                "sslcert" | "ssl-cert" => options = options.ssl_client_cert(&*value),

                "sslkey" | "ssl-key" => options = options.ssl_client_key(&*value),

                "statement-cache-capacity" => {
                    options = options.statement_cache_capacity(value.parse().map_err(Error::config)?);
                }

                "host" => {
                    if value.starts_with('/') {
                        options = options.socket(&*value);
                    } else {
                        options = options.host(&value);
                    }
                }

                "hostaddr" => {
                    options = options.hostaddr(value.parse::<IpAddr>().map_err(Error::config)?);
                }

                "port" => options = options.port(value.parse().map_err(Error::config)?),

                "dbname" => options = options.database(&value),

                "user" => options = options.username(&value),

                "password" => options = options.password(&value),

                "application_name" => options = options.application_name(&value),

                "options" => {
                    if let Some(options) = options.options.as_mut() {
                        options.push(' ');
                        options.push_str(&value);
                    } else {
                        options.options = Some(value.to_string());
                    }
                }

                k if k.starts_with("options[") => {
                    if let Some(key) = k.strip_prefix("options[").unwrap().strip_suffix(']') {
                        options = options.options([(key, &*value)]);
                    }
                }

                _ => tracing::warn!(%key, %value, "ignoring unrecognized connect parameter"),
            }
        }

        let options = options.apply_pgpass();

        Ok(options)
    }

    pub(crate) fn build_url(&self) -> String {
        let mut url = UrlBuf::new("postgres");
        url.userinfo(&self.username, self.password.as_deref());

        match &self.socket {
            Some(socket) => url.host(
                &percent_encode(socket.to_string_lossy().as_bytes(), |b| b.is_ascii_alphanumeric()),
                self.port,
            ),
            None => url.host(self.host.original(), self.port),
        };

        if let Some(database) = &self.database {
            url.path(database);
        }

        if let Some(hostaddr) = self.hostaddr {
            url.append_pair("hostaddr", &hostaddr.to_string());
        }

        let ssl_mode = match self.ssl_options.ssl_mode {
            PgSslMode::Allow => "allow",
            PgSslMode::Disable => "disable",
            PgSslMode::Prefer => "prefer",
            PgSslMode::Require => "require",
            PgSslMode::VerifyCa => "verify-ca",
            PgSslMode::VerifyFull => "verify-full",
        };

        url.append_pair("sslmode", ssl_mode);

        if let Some(ssl_root_cert) = &self.ssl_options.ssl_root_cert {
            url.append_pair("sslrootcert", &ssl_root_cert.to_string());
        }

        if let Some(ssl_client_cert) = &self.ssl_options.ssl_client_cert {
            url.append_pair("sslcert", &ssl_client_cert.to_string());
        }

        if let Some(ssl_client_key) = &self.ssl_options.ssl_client_key {
            url.append_pair("sslkey", &ssl_client_key.to_string());
        }

        url.append_pair("statement-cache-capacity", &self.statement_cache_capacity.to_string());

        url.finish()
    }
}

impl FromStr for PgConnectOptions {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Error> {
        Self::parse_from_url(&Url::parse(s)?)
    }
}

#[test]
fn it_parses_socket_correctly_from_parameter() {
    let url = "postgres:///?host=/var/run/postgres/";
    let opts = PgConnectOptions::from_str(url).unwrap();

    assert_eq!(Some("/var/run/postgres/".into()), opts.socket);
}

#[test]
fn it_parses_host_correctly_from_parameter() {
    let url = "postgres:///?host=google.database.com";
    let opts = PgConnectOptions::from_str(url).unwrap();

    assert_eq!(None, opts.socket);
    assert_eq!("google.database.com", opts.host.original());
}

#[test]
fn it_parses_hostaddr_correctly_from_parameter() {
    let url = "postgres:///?hostaddr=8.8.8.8";
    let opts = PgConnectOptions::from_str(url).unwrap();

    assert_eq!(None, opts.socket);
    assert_eq!("localhost", opts.host.original());
    assert_eq!(Some("8.8.8.8".parse().unwrap()), opts.hostaddr);
}

#[test]
fn it_parses_port_correctly_from_parameter() {
    let url = "postgres:///?port=1234";
    let opts = PgConnectOptions::from_str(url).unwrap();

    assert_eq!(None, opts.socket);
    assert_eq!(1234, opts.port);
}

#[test]
fn it_parses_dbname_correctly_from_parameter() {
    let url = "postgres:///?dbname=some_db";
    let opts = PgConnectOptions::from_str(url).unwrap();

    assert_eq!(None, opts.socket);
    assert_eq!(Some("some_db"), opts.database.as_deref());
}

#[test]
fn it_parses_user_correctly_from_parameter() {
    let url = "postgres:///?user=some_user";
    let opts = PgConnectOptions::from_str(url).unwrap();

    assert_eq!(None, opts.socket);
    assert_eq!("some_user", opts.username);
}

#[test]
fn it_parses_password_correctly_from_parameter() {
    let url = "postgres:///?password=some_pass";
    let opts = PgConnectOptions::from_str(url).unwrap();

    assert_eq!(None, opts.socket);
    assert_eq!(Some("some_pass"), opts.password.as_deref());
}

#[test]
fn it_parses_application_name_correctly_from_parameter() {
    let url = "postgres:///?application_name=some_name";
    let opts = PgConnectOptions::from_str(url).unwrap();

    assert_eq!(Some("some_name"), opts.application_name.as_deref());
}

#[test]
fn it_parses_username_with_at_sign_correctly() {
    let url = "postgres://user@hostname:password@hostname:5432/database";
    let opts = PgConnectOptions::from_str(url).unwrap();

    assert_eq!("user@hostname", &opts.username);
}

#[test]
fn it_parses_password_with_non_ascii_chars_correctly() {
    let url = "postgres://username:p@ssw0rd@hostname:5432/database";
    let opts = PgConnectOptions::from_str(url).unwrap();

    assert_eq!(Some("p@ssw0rd".into()), opts.password);
}

#[test]
fn it_parses_socket_correctly_percent_encoded() {
    let url = "postgres://%2Fvar%2Flib%2Fpostgres/database";
    let opts = PgConnectOptions::from_str(url).unwrap();

    assert_eq!(Some("/var/lib/postgres/".into()), opts.socket);
}
#[test]
fn it_parses_socket_correctly_with_username_percent_encoded() {
    let url = "postgres://some_user@%2Fvar%2Flib%2Fpostgres/database";
    let opts = PgConnectOptions::from_str(url).unwrap();

    assert_eq!("some_user", opts.username);
    assert_eq!(Some("/var/lib/postgres/".into()), opts.socket);
    assert_eq!(Some("database"), opts.database.as_deref());
}
#[test]
fn it_parses_libpq_options_correctly() {
    let url = "postgres:///?options=-c%20synchronous_commit%3Doff%20--search_path%3Dpostgres";
    let opts = PgConnectOptions::from_str(url).unwrap();

    assert_eq!(
        Some("-c synchronous_commit=off --search_path=postgres".into()),
        opts.options
    );
}
#[test]
fn it_parses_sqlx_options_correctly() {
    let url = "postgres:///?options[synchronous_commit]=off&options[search_path]=postgres";
    let opts = PgConnectOptions::from_str(url).unwrap();

    assert_eq!(
        Some("-c synchronous_commit=off -c search_path=postgres".into()),
        opts.options
    );
}

#[test]
fn it_returns_the_parsed_url_when_socket() {
    let url = "postgres://username@%2Fvar%2Flib%2Fpostgres/database";
    let opts = PgConnectOptions::from_str(url).unwrap();

    assert_eq!(
        opts.build_url(),
        "postgres://username@%2Fvar%2Flib%2Fpostgres:5432/database?sslmode=prefer&statement-cache-capacity=100"
    );
}

#[test]
fn it_returns_the_parsed_url_when_host() {
    let url = "postgres://username:p@ssw0rd@hostname:5432/database";
    let opts = PgConnectOptions::from_str(url).unwrap();

    assert_eq!(
        opts.build_url(),
        "postgres://username:p%40ssw0rd@hostname:5432/database?sslmode=prefer&statement-cache-capacity=100"
    );
}

#[test]
fn built_url_can_be_parsed() {
    let url = "postgres://username:p@ssw0rd@hostname:5432/database";
    let opts = PgConnectOptions::from_str(url).unwrap();

    let parsed = PgConnectOptions::from_str(&opts.build_url());

    assert!(parsed.is_ok());
}

#[test]
fn ipv6_url_round_trips() {
    let url = "postgres://username:p%40ssw0rd@[2001:db8::1]:5432/database";

    let opts = PgConnectOptions::from_str(url).unwrap();

    assert_eq!(opts.host.original(), "[2001:db8::1]");
    assert_eq!(opts.host.stripped(), "2001:db8::1");

    assert_eq!(
        opts.build_url(),
        // `build_url()` adds some parameters that weren't in the URL originally,
        // but this should not be harmful
        "postgres://username:p%40ssw0rd@[2001:db8::1]:5432/database?sslmode=prefer&statement-cache-capacity=100"
    );
}

#[test]
fn it_parses_sslrootcert_system_as_the_system_trust_store() {
    use crate::net::tls::{CertificateInput, RootCerts};

    let opts = PgConnectOptions::from_str("postgres:///?sslmode=verify-full&sslrootcert=system").unwrap();
    assert!(matches!(opts.ssl_options.ssl_root_cert, Some(RootCerts::System)));
    assert!(opts.build_url().contains("sslrootcert=system"));

    // A file named `system` needs a path.
    let opts = PgConnectOptions::from_str("postgres:///?sslrootcert=./system").unwrap();
    assert!(matches!(
        opts.ssl_options.ssl_root_cert,
        Some(RootCerts::Certificates(CertificateInput::File(_)))
    ));
}
