//! End-to-end tests against a real Postgres server.
//!
//! Set `SAMAVAYA_POSTGRES_URL` to run them, for example
//! `postgres://postgres:postgres@localhost:5432/samavaya`. Each test is skipped when it is unset.
//! The TLS tests also need the server to have TLS enabled, and are skipped when it does not.
//! Set `SAMAVAYA_POSTGRES_SOCKET` to the server's Unix socket directory to test Unix sockets.

mod pool;
mod types;

use std::{env, future::Future, time::Duration};

use karmaio::{stream::Stream, time::timeout};
use samavaya_db::{
    Connection, Error, Executor, Row,
    error::ErrorKind,
    postgres::{PgConnectOptions, PgConnection, PgRow},
    query, query_as, query_scalar, raw_sql,
};

pub(crate) fn url() -> Option<String> {
    let url = env::var("SAMAVAYA_POSTGRES_URL").ok();
    if url.is_none() {
        eprintln!("skipped: SAMAVAYA_POSTGRES_URL is not set");
    }
    url
}

pub(crate) fn run<F: Future>(future: F) -> F::Output {
    karmaio::Runtime::new().expect("runtime").block_on(future)
}

/// Runs `test` with a fresh connection, then closes it.
pub(crate) fn with_conn(test: impl AsyncFnOnce(&mut PgConnection)) {
    let Some(url) = url() else { return };
    run(async {
        let mut conn = PgConnection::connect(&url).await.expect("connect");
        test(&mut conn).await;
        conn.close().await.expect("close");
    });
}

async fn count(conn: &mut PgConnection, table: &str) -> i64 {
    query_scalar(samavaya_db::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
        .fetch_one(conn)
        .await
        .expect("count")
}

#[test]
fn connects_and_runs_a_simple_query() {
    with_conn(async |conn| {
        let one: i32 = query_scalar("SELECT 1").fetch_one(&mut *conn).await.expect("query");
        assert_eq!(one, 1);
        conn.ping().await.expect("ping");
        assert!(conn.server_version_num().is_some_and(|version| version >= 100_000));
    });
}

#[test]
fn binds_parameters_and_maps_rows() {
    with_conn(async |conn| {
        let rows: Vec<(i32, String, Option<i64>)> =
            query_as("SELECT n, 'row ' || n, CASE WHEN n % 2 = 0 THEN n * $2 END FROM generate_series(1, $1) AS n")
                .bind(3_i32)
                .bind(10_i64)
                .fetch_all(&mut *conn)
                .await
                .expect("rows");

        assert_eq!(
            rows,
            [
                (1, "row 1".to_owned(), None),
                (2, "row 2".to_owned(), Some(20)),
                (3, "row 3".to_owned(), None)
            ]
        );

        let row: PgRow = query("SELECT 7 AS id, 'seven' AS name")
            .fetch_one(&mut *conn)
            .await
            .expect("row");
        assert_eq!(row.get::<i32, _>("id"), 7);
        assert_eq!(row.get::<&str, _>("name"), "seven");
        assert!(format!("{row:?}").contains("\"name\": TEXT"));
    });
}

#[test]
fn reuses_cached_prepared_statements() {
    with_conn(async |conn| {
        for n in 0..3_i32 {
            let got: i32 = query_scalar("SELECT $1::int4 + 1")
                .bind(n)
                .fetch_one(&mut *conn)
                .await
                .expect("query");
            assert_eq!(got, n + 1);
        }
        assert_eq!(conn.cached_statements_size(), 1);

        conn.clear_cached_statements().await.expect("clear");
        assert_eq!(conn.cached_statements_size(), 0);
        let got: i32 = query_scalar("SELECT $1::int4 + 1")
            .bind(1_i32)
            .fetch_one(&mut *conn)
            .await
            .expect("query");
        assert_eq!(got, 2);
    });
}

#[test]
fn runs_raw_sql_batches() {
    with_conn(async |conn| {
        raw_sql(
            "CREATE TEMP TABLE batch (id int PRIMARY KEY);
             INSERT INTO batch VALUES (1), (2), (3);
             DELETE FROM batch WHERE id = 3",
        )
        .execute(&mut *conn)
        .await
        .expect("batch");

        assert_eq!(count(conn, "batch").await, 2);
    });
}

#[test]
fn reports_database_errors_and_stays_usable() {
    with_conn(async |conn| {
        raw_sql("CREATE TEMP TABLE users (email text UNIQUE)")
            .execute(&mut *conn)
            .await
            .expect("create");
        query("INSERT INTO users VALUES ($1)")
            .bind("a@example.com")
            .execute(&mut *conn)
            .await
            .expect("insert");

        let error = query("INSERT INTO users VALUES ($1)")
            .bind("a@example.com")
            .execute(&mut *conn)
            .await
            .expect_err("duplicate email");
        let database_error = error.as_database_error().expect("a database error");
        assert_eq!(database_error.kind(), ErrorKind::UniqueViolation);
        assert_eq!(database_error.code().as_deref(), Some("23505"));

        let error = query("SELECT nope").execute(&mut *conn).await.expect_err("bad column");
        assert!(matches!(error, Error::Database(_)), "{error:?}");

        assert_eq!(count(conn, "users").await, 1);
    });
}

#[test]
fn transactions_commit_roll_back_and_nest() {
    with_conn(async |conn| {
        raw_sql("CREATE TEMP TABLE items (id int)")
            .execute(&mut *conn)
            .await
            .expect("create");

        let mut tx = conn.begin().await.expect("begin");
        query("INSERT INTO items VALUES (1)")
            .execute(&mut *tx)
            .await
            .expect("insert");
        {
            let mut savepoint = tx.begin().await.expect("savepoint");
            query("INSERT INTO items VALUES (2)")
                .execute(&mut *savepoint)
                .await
                .expect("insert");
            savepoint.rollback().await.expect("rollback to savepoint");
        }
        tx.commit().await.expect("commit");
        assert_eq!(count(conn, "items").await, 1);

        let result: Result<(), Error> = conn
            .transaction(async |tx| {
                query("INSERT INTO items VALUES (3)").execute(&mut **tx).await?;
                Err(Error::Protocol("abandon".to_owned()))
            })
            .await;
        assert!(result.is_err());
        assert_eq!(count(conn, "items").await, 1);
        assert!(!conn.is_in_transaction());
    });
}

#[test]
fn a_dropped_transaction_rolls_back_on_next_use() {
    with_conn(async |conn| {
        raw_sql("CREATE TEMP TABLE items (id int)")
            .execute(&mut *conn)
            .await
            .expect("create");

        let mut tx = conn.begin().await.expect("begin");
        query("INSERT INTO items VALUES (1)")
            .execute(&mut *tx)
            .await
            .expect("insert");
        drop(tx);

        assert!(conn.should_flush(), "the rollback was not queued");
        assert_eq!(count(conn, "items").await, 0);
        assert!(!conn.is_in_transaction());
    });
}

#[test]
fn a_dropped_row_stream_is_drained_on_next_use() {
    with_conn(async |conn| {
        {
            let mut rows = query("SELECT generate_series(1, 100000)").fetch(&mut *conn);
            let first = rows.next().await.expect("a row").expect("row");
            assert_eq!(first.get::<i32, _>(0), 1);
        }

        let answer: i64 = query_scalar("SELECT 42::int8")
            .fetch_one(&mut *conn)
            .await
            .expect("query");
        assert_eq!(answer, 42);
    });
}

#[test]
fn a_query_dropped_mid_flight_is_drained_on_next_use() {
    with_conn(async |conn| {
        let stalled = timeout(
            Duration::from_millis(50),
            query("SELECT pg_sleep(0.3)").execute(&mut *conn),
        )
        .await;
        assert!(stalled.is_err(), "the query finished before the timeout");

        let answer: i32 = query_scalar("SELECT $1::int4")
            .bind(7_i32)
            .fetch_one(&mut *conn)
            .await
            .expect("query");
        assert_eq!(answer, 7);
    });
}

#[test]
fn a_dropped_fetch_one_does_not_leak_its_rows() {
    with_conn(async |conn| {
        let stalled = timeout(
            Duration::from_millis(50),
            query_scalar::<_, i32>("SELECT n FROM generate_series(1, 3) AS n, pg_sleep(0.2)").fetch_one(&mut *conn),
        )
        .await;
        assert!(stalled.is_err(), "the query finished before the timeout");

        let names: Vec<String> = query_scalar("SELECT unnest(ARRAY['a', 'b'])")
            .fetch_all(&mut *conn)
            .await
            .expect("query");
        assert_eq!(names, ["a", "b"]);
    });
}

#[test]
fn receives_rows_larger_than_the_default_frame_limit() {
    with_conn(async |conn| {
        let len = 20 * 1024 * 1024;
        let text: String = query_scalar("SELECT repeat('x', $1)")
            .bind(len)
            .fetch_one(&mut *conn)
            .await
            .expect("query");
        assert_eq!(text.len(), usize::try_from(len).expect("length"));
    });
}

#[test]
fn notices_do_not_disturb_queries() {
    with_conn(async |conn| {
        raw_sql("DO $$ BEGIN RAISE NOTICE 'hello'; RAISE WARNING 'careful'; END $$")
            .execute(&mut *conn)
            .await
            .expect("notices");
        let one: i32 = query_scalar("SELECT 1").fetch_one(&mut *conn).await.expect("query");
        assert_eq!(one, 1);
    });
}

#[test]
fn copies_data_in_and_out() {
    with_conn(async |conn| {
        raw_sql("CREATE TEMP TABLE copied (id int, name text)")
            .execute(&mut *conn)
            .await
            .expect("create");

        let mut copy = conn.copy_in_raw("COPY copied FROM STDIN").await.expect("copy in");
        copy.send(&b"1\tone\n2\ttwo\n"[..]).await.expect("send");
        copy.read_from(&b"3\tthree\n"[..]).await.expect("read from");
        assert_eq!(copy.finish().await.expect("finish"), 3);

        let mut out = Vec::new();
        {
            let mut stream = conn.copy_out_raw("COPY copied TO STDOUT").await.expect("copy out");
            while let Some(chunk) = stream.next().await {
                out.extend_from_slice(&chunk.expect("chunk"));
            }
        }
        assert_eq!(out, b"1\tone\n2\ttwo\n3\tthree\n");

        // A copy that is dropped part way is drained on next use.
        {
            let mut stream = conn
                .copy_out_raw("COPY (SELECT generate_series(1, 100000)) TO STDOUT")
                .await
                .expect("copy out");
            stream.next().await.expect("chunk").expect("chunk");
        }
        assert_eq!(count(conn, "copied").await, 3);

        // An abandoned `COPY FROM` is aborted, and drained on next use.
        let mut copy = conn.copy_in_raw("COPY copied FROM STDIN").await.expect("copy in");
        copy.send(
            &b"4	four
"[..],
        )
        .await
        .expect("send");
        drop(copy);
        query("SELECT 1")
            .execute(&mut *conn)
            .await
            .expect("query after an abandoned copy");
        assert_eq!(count(conn, "copied").await, 3);
    });
}

#[test]
fn rejects_a_wrong_password() {
    let Some(url) = url() else { return };
    run(async {
        let options: PgConnectOptions = url.parse().expect("url");
        let Err(error) = PgConnection::connect_with(&options.password("wrong")).await else {
            panic!("connected with a wrong password");
        };
        let database_error = error.as_database_error().expect("a database error");
        assert_eq!(database_error.code().as_deref(), Some("28P01"));
    });
}

#[test]
fn prepares_statements_explicitly() {
    with_conn(async |conn| {
        let statement = (&mut *conn)
            .prepare(samavaya_db::SqlStr::from_static("SELECT $1::int8 * 2 AS doubled"))
            .await
            .expect("prepare");
        let doubled: i64 = samavaya_db::Statement::query_scalar(&statement)
            .bind(21_i64)
            .fetch_one(&mut *conn)
            .await
            .expect("query");
        assert_eq!(doubled, 42);
    });
}

#[cfg(unix)]
#[test]
fn connects_over_a_unix_socket() {
    let (Some(url), Ok(socket)) = (url(), env::var("SAMAVAYA_POSTGRES_SOCKET")) else {
        eprintln!("skipped: SAMAVAYA_POSTGRES_SOCKET is not set");
        return;
    };
    run(async {
        let options: PgConnectOptions = url.parse().expect("url");
        let mut conn = PgConnection::connect_with(&options.socket(socket))
            .await
            .expect("connect");
        let one: i32 = query_scalar("SELECT 1").fetch_one(&mut conn).await.expect("query");
        assert_eq!(one, 1);
    });
}

#[cfg(feature = "tls")]
mod tls {
    use std::sync::Arc;

    use karmaio::tls::rustls::{ClientConfig, RootCertStore, crypto::CryptoProvider, pki_types::CertificateDer};
    use samavaya_db::postgres::PgSslMode;

    use super::*;

    const CA_DER: &[u8] = include_bytes!("../fixtures/tls/ca.der");

    /// Returns options for the test server if it has TLS enabled.
    async fn tls_options() -> Option<PgConnectOptions> {
        let url = url()?;
        let mut conn = PgConnection::connect(&url).await.expect("connect");
        let ssl: String = query_scalar("SHOW ssl").fetch_one(&mut conn).await.expect("query");
        if ssl != "on" {
            eprintln!("skipped: the server does not have TLS enabled");
            return None;
        }
        Some(url.parse().expect("url"))
    }

    fn install_provider() {
        let _ = CryptoProvider::install_default(rustls_graviola::default_provider());
    }

    async fn assert_encrypted(conn: &mut PgConnection) {
        let encrypted: bool = query_scalar("SELECT ssl FROM pg_stat_ssl WHERE pid = pg_backend_pid()")
            .fetch_one(conn)
            .await
            .expect("query");
        assert!(encrypted, "the connection is not encrypted");
    }

    #[test]
    fn require_mode_encrypts_the_connection() {
        run(async {
            install_provider();
            let Some(options) = tls_options().await else { return };
            let mut conn = PgConnection::connect_with(&options.ssl_mode(PgSslMode::Require))
                .await
                .expect("connect");
            assert_encrypted(&mut conn).await;

            // A dropped stream over TLS is drained like one over plain TCP.
            {
                let mut rows = query("SELECT generate_series(1, 100000)").fetch(&mut conn);
                rows.next().await.expect("a row").expect("row");
            }
            let one: i32 = query_scalar("SELECT 1").fetch_one(&mut conn).await.expect("query");
            assert_eq!(one, 1);
        });
    }

    #[test]
    fn verify_full_checks_the_certificate_against_a_root() {
        run(async {
            install_provider();
            let Some(options) = tls_options().await else { return };
            let ca = format!(
                "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
                base64_lines(CA_DER)
            );

            let mut conn = PgConnection::connect_with(
                &options
                    .clone()
                    .host("localhost")
                    .ssl_mode(PgSslMode::VerifyFull)
                    .ssl_root_cert_from_pem(ca.into_bytes()),
            )
            .await
            .expect("connect");
            assert_encrypted(&mut conn).await;

            // Verifying needs root certificates; none are trusted by default.
            let options = options.host("localhost");
            let refused = PgConnection::connect_with(&options.clone().ssl_mode(PgSslMode::VerifyFull)).await;
            assert!(matches!(refused, Err(Error::Configuration(_))), "{refused:?}");

            // The system's roots don't include the test CA, and need `verify-full`.
            let system = options.ssl_root_cert_system();
            let rejected = PgConnection::connect_with(&system).await;
            assert!(matches!(rejected, Err(Error::Tls(_))), "{rejected:?}");
            let refused = PgConnection::connect_with(&system.ssl_mode(PgSslMode::Require)).await;
            assert!(matches!(refused, Err(Error::Configuration(_))), "{refused:?}");
        });
    }

    #[test]
    fn uses_a_caller_supplied_client_config() {
        run(async {
            let Some(options) = tls_options().await else { return };
            let mut roots = RootCertStore::empty();
            roots.add(CertificateDer::from(CA_DER.to_vec())).expect("test CA");
            let config = ClientConfig::builder_with_provider(Arc::new(rustls_graviola::default_provider()))
                .with_safe_default_protocol_versions()
                .expect("protocol versions")
                .with_root_certificates(roots)
                .with_no_client_auth();

            let mut conn = PgConnection::connect_with(
                &options
                    .host("localhost")
                    .ssl_mode(PgSslMode::Require)
                    .ssl_client_config(Arc::new(config)),
            )
            .await
            .expect("connect");
            assert_encrypted(&mut conn).await;
        });
    }

    /// Base64-encodes `bytes` in 64-character lines, for PEM.
    fn base64_lines(bytes: &[u8]) -> String {
        const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
            let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
            for i in 0..4 {
                if i <= chunk.len() {
                    out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
                } else {
                    out.push('=');
                }
            }
        }
        out.as_bytes()
            .chunks(64)
            .map(|line| std::str::from_utf8(line).expect("ascii"))
            .collect::<Vec<_>>()
            .join("\n")
    }
}
