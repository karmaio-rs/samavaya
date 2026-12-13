//! End-to-end tests against a real MySQL or MariaDB server.
//!
//! Set `SAMAVAYA_MYSQL_URL` to run them, for example `mysql://root:root@localhost:3306/samavaya`.
//! Each test is skipped when it is unset. The user in the URL needs to create users and grant
//! them privileges (`WITH GRANT OPTION`), for the authentication tests. Set
//! `SAMAVAYA_MYSQL_SOCKET` to the server's Unix socket path to test Unix sockets.
//!
//! Against MariaDB, the tests use its syntax where MySQL's differs, and also sign in with
//! `client_ed25519` and `parsec` when those plugins are loaded.

#[cfg(feature = "mysql-compression")]
mod compression;
mod types;

use std::{env, future::Future, time::Duration};

use karmaio::{stream::Stream, time::timeout};
use samavaya_db::{
    Connection, Error, Executor, Row,
    error::ErrorKind,
    mysql::{MySqlConnectOptions, MySqlConnection, MySqlPoolOptions, MySqlRow, MySqlSslMode},
    query, query_as, query_scalar, raw_sql,
};

pub(crate) fn url() -> Option<String> {
    let url = env::var("SAMAVAYA_MYSQL_URL").ok();
    if url.is_none() {
        eprintln!("skipped: SAMAVAYA_MYSQL_URL is not set");
    }
    url
}

pub(crate) fn run<F: Future>(future: F) -> F::Output {
    karmaio::Runtime::new().expect("runtime").block_on(future)
}

/// Options for the test server. Plaintext unless a test asks for TLS, so the tests run with or
/// without the `tls` feature.
pub(crate) fn options(url: &str) -> MySqlConnectOptions {
    let options: MySqlConnectOptions = url.parse().expect("url");
    options.ssl_mode(MySqlSslMode::Disabled)
}

/// Runs `test` with a fresh connection, then closes it.
pub(crate) fn with_conn(test: impl AsyncFnOnce(&mut MySqlConnection)) {
    let Some(url) = url() else { return };
    run(async {
        let mut conn = MySqlConnection::connect_with(&options(&url)).await.expect("connect");
        test(&mut conn).await;
        conn.close().await.expect("close");
    });
}

async fn count(conn: &mut MySqlConnection, table: &str) -> i64 {
    query_scalar(samavaya_db::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
        .fetch_one(conn)
        .await
        .expect("count")
}

/// Creates a user that signs in with `plugin` and may use the test database, replacing any
/// earlier one.
/// `true` when the server is MariaDB rather than MySQL.
pub(crate) async fn is_mariadb(conn: &mut MySqlConnection) -> bool {
    let version: String = query_scalar("SELECT VERSION()").fetch_one(conn).await.expect("version");
    version.contains("MariaDB")
}

/// Lets recursive common table expressions run past the server's default of 1000 iterations.
pub(crate) async fn allow_deep_recursion(conn: &mut MySqlConnection) {
    let variable = if is_mariadb(conn).await {
        "max_recursive_iterations"
    } else {
        "cte_max_recursion_depth"
    };
    raw_sql(samavaya_db::AssertSqlSafe(format!("SET SESSION {variable} = 100000")))
        .execute(conn)
        .await
        .expect("set");
}

/// Creates a user signing in with `plugin`, with access to the current database.
async fn try_create_user(conn: &mut MySqlConnection, name: &str, plugin: &str, password: &str) -> Result<(), Error> {
    let database: String = query_scalar("SELECT DATABASE()")
        .fetch_one(&mut *conn)
        .await
        .expect("database");
    let identified = if is_mariadb(conn).await {
        format!("IDENTIFIED VIA {plugin} USING PASSWORD('{password}')")
    } else {
        format!("IDENTIFIED WITH {plugin} BY '{password}'")
    };
    let sql = format!(
        "DROP USER IF EXISTS '{name}'@'%'; CREATE USER '{name}'@'%' {identified}; \
         GRANT ALL ON `{database}`.* TO '{name}'@'%'"
    );
    raw_sql(samavaya_db::AssertSqlSafe(sql))
        .execute(&mut *conn)
        .await
        .map(drop)
}

async fn create_user(conn: &mut MySqlConnection, name: &str, plugin: &str, password: &str) {
    try_create_user(conn, name, plugin, password)
        .await
        .expect("create user");
}

#[test]
fn connects_and_runs_a_simple_query() {
    with_conn(async |conn| {
        let one: i64 = query_scalar("SELECT 1").fetch_one(&mut *conn).await.expect("query");
        assert_eq!(one, 1);
        conn.ping().await.expect("ping");
    });
}

#[test]
fn reports_the_server_kind_and_version() {
    with_conn(async |conn| {
        let version: String = query_scalar("SELECT VERSION()")
            .fetch_one(&mut *conn)
            .await
            .expect("version");
        assert_eq!(conn.is_mariadb(), version.contains("MariaDB"), "{version}");
        // Before 11.0, MariaDB put `5.5.5-` in front of its version in the handshake.
        let (major, minor, _) = conn.server_version();
        assert!(
            version.starts_with(&format!("{major}.{minor}.")),
            "{version} is not {major}.{minor}"
        );
    });
}

#[test]
fn binds_parameters_and_maps_rows() {
    with_conn(async |conn| {
        raw_sql(
            "CREATE TEMPORARY TABLE users (id INT PRIMARY KEY, name TEXT NOT NULL, score BIGINT);
             INSERT INTO users VALUES (1, 'one', NULL), (2, 'two', 20), (3, 'three', NULL)",
        )
        .execute(&mut *conn)
        .await
        .expect("setup");

        let rows: Vec<(i32, String, Option<i64>)> =
            query_as("SELECT id, name, score FROM users WHERE id <= ? ORDER BY id")
                .bind(2_i32)
                .fetch_all(&mut *conn)
                .await
                .expect("rows");
        assert_eq!(rows, [(1, "one".to_owned(), None), (2, "two".to_owned(), Some(20))]);

        let row: MySqlRow = query("SELECT 7 AS id, 'seven' AS name")
            .fetch_one(&mut *conn)
            .await
            .expect("row");
        assert_eq!(row.get::<i64, _>("id"), 7);
        assert_eq!(row.get::<String, _>("name"), "seven");
        assert!(format!("{row:?}").contains("\"name\""));
    });
}

#[test]
fn reuses_cached_prepared_statements() {
    with_conn(async |conn| {
        for n in 0..3_i64 {
            let got: i64 = query_scalar("SELECT ? + 1")
                .bind(n)
                .fetch_one(&mut *conn)
                .await
                .expect("query");
            assert_eq!(got, n + 1);
        }
        assert_eq!(conn.cached_statements_size(), 1);
        conn.clear_cached_statements().await.expect("clear");
        assert_eq!(conn.cached_statements_size(), 0);
    });
}

#[test]
fn runs_raw_sql_batches() {
    with_conn(async |conn| {
        raw_sql(
            "CREATE TEMPORARY TABLE batch (id INT PRIMARY KEY);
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
        raw_sql("CREATE TEMPORARY TABLE emails (email VARCHAR(100) UNIQUE)")
            .execute(&mut *conn)
            .await
            .expect("create");
        query("INSERT INTO emails VALUES (?)")
            .bind("a@example.com")
            .execute(&mut *conn)
            .await
            .expect("insert");

        let error = query("INSERT INTO emails VALUES (?)")
            .bind("a@example.com")
            .execute(&mut *conn)
            .await
            .expect_err("duplicate email");
        let database_error = error.as_database_error().expect("a database error");
        assert_eq!(database_error.kind(), ErrorKind::UniqueViolation);
        assert_eq!(database_error.code().as_deref(), Some("23000"));

        let error = query("SELECT nope").execute(&mut *conn).await.expect_err("bad column");
        assert!(matches!(error, Error::Database(_)), "{error:?}");
        assert_eq!(count(conn, "emails").await, 1);
    });
}

#[test]
fn transactions_commit_roll_back_and_nest() {
    with_conn(async |conn| {
        raw_sql("CREATE TABLE IF NOT EXISTS tx_items (id INT) ENGINE = InnoDB; DELETE FROM tx_items")
            .execute(&mut *conn)
            .await
            .expect("create");

        let mut tx = conn.begin().await.expect("begin");
        query("INSERT INTO tx_items VALUES (1)")
            .execute(&mut *tx)
            .await
            .expect("insert");
        {
            let mut savepoint = tx.begin().await.expect("savepoint");
            query("INSERT INTO tx_items VALUES (2)")
                .execute(&mut *savepoint)
                .await
                .expect("insert");
            savepoint.rollback().await.expect("rollback to savepoint");
        }
        tx.commit().await.expect("commit");
        assert_eq!(count(conn, "tx_items").await, 1);

        // A dropped transaction is rolled back on next use.
        let mut tx = conn.begin().await.expect("begin");
        query("INSERT INTO tx_items VALUES (3)")
            .execute(&mut *tx)
            .await
            .expect("insert");
        drop(tx);
        assert!(conn.should_flush());
        assert_eq!(count(conn, "tx_items").await, 1);
        assert!(!conn.is_in_transaction());

        raw_sql("DROP TABLE tx_items").execute(&mut *conn).await.expect("drop");
    });
}

#[test]
fn a_dropped_row_stream_is_drained_on_next_use() {
    with_conn(async |conn| {
        allow_deep_recursion(conn).await;
        {
            let mut rows = query(
                "WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 50000) SELECT i FROM n",
            )
            .fetch(&mut *conn);
            let first = rows.next().await.expect("a row").expect("row");
            assert_eq!(first.get::<i64, _>(0), 1);
        }

        let answer: i64 = query_scalar("SELECT 42").fetch_one(&mut *conn).await.expect("query");
        assert_eq!(answer, 42);
    });
}

#[test]
fn a_query_dropped_mid_flight_is_drained_on_next_use() {
    with_conn(async |conn| {
        let stalled = timeout(
            Duration::from_millis(50),
            query("SELECT SLEEP(0.3)").execute(&mut *conn),
        )
        .await;
        assert!(stalled.is_err(), "the query finished before the timeout");

        let answer: i64 = query_scalar("SELECT ?")
            .bind(7_i64)
            .fetch_one(&mut *conn)
            .await
            .expect("query");
        assert_eq!(answer, 7);
    });
}

#[test]
fn a_dropped_prepare_closes_its_statement() {
    /// Statements this session has closed. Counting prepares instead would differ between
    /// servers: MySQL also counts a statement re-prepared for the types bound to it.
    async fn closed(conn: &mut MySqlConnection) -> i64 {
        let row = query("SHOW SESSION STATUS LIKE 'Com_stmt_close'")
            .fetch_one(conn)
            .await
            .expect("status");
        row.get::<String, _>(1).parse().expect("a count")
    }

    with_conn(async |conn| {
        let before = closed(conn).await;

        // Polled once, the prepare is sent and then abandoned.
        {
            let mut fetch = std::pin::pin!(query_scalar::<_, i64>("SELECT ?").bind(1_i64).fetch_one(&mut *conn));
            std::future::poll_fn(|cx| {
                let _ = fetch.as_mut().poll(cx);
                std::task::Poll::Ready(())
            })
            .await;
        }

        // The next use drains the reply and closes the statement nothing refers to.
        assert_eq!(closed(conn).await, before + 1);

        // A statement prepared to completion is cached, not closed.
        let answer: i64 = query_scalar("SELECT ?")
            .bind(5_i64)
            .fetch_one(&mut *conn)
            .await
            .expect("query");
        assert_eq!(answer, 5);
        assert_eq!(closed(conn).await, before + 1);
    });
}

#[test]
fn fetch_one_leaves_the_connection_usable() {
    with_conn(async |conn| {
        let first: i64 = query_scalar("SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3")
            .fetch_one(&mut *conn)
            .await
            .expect("query");
        assert_eq!(first, 1);

        let names: Vec<String> = query_scalar("SELECT 'a' UNION ALL SELECT 'b'")
            .fetch_all(&mut *conn)
            .await
            .expect("query");
        assert_eq!(names, ["a", "b"]);
    });
}

#[test]
fn receives_payloads_split_across_packets() {
    with_conn(async |conn| {
        // Larger than one 16 MiB packet, so the server splits it and the codec reassembles it.
        let len: i64 = 20 * 1024 * 1024;
        let text: String = query_scalar("SELECT REPEAT('x', ?)")
            .bind(len)
            .fetch_one(&mut *conn)
            .await
            .expect("query");
        assert_eq!(text.len(), usize::try_from(len).expect("length"));

        // And the other way: a bound value split across packets.
        let echoed: i64 = query_scalar("SELECT LENGTH(?)")
            .bind("y".repeat(18 * 1024 * 1024))
            .fetch_one(&mut *conn)
            .await
            .expect("query");
        assert_eq!(echoed, 18 * 1024 * 1024);
    });
}

#[test]
fn signs_in_with_each_password_plugin() {
    let Some(url) = url() else { return };
    run(async {
        let mut admin = MySqlConnection::connect_with(&options(&url)).await.expect("connect");
        let mariadb = is_mariadb(&mut admin).await;

        // MariaDB offers `caching_sha2_password` only once `auth_mysql_sha2` is loaded.
        let sha2 = try_create_user(&mut admin, "samavaya_sha2", "caching_sha2_password", "sha2 secret").await;
        if !mariadb {
            sha2.as_ref().expect("create user");
        }
        // MySQL 8.4+ enables `mysql_native_password` only with `--mysql-native-password=ON`.
        let native = try_create_user(&mut admin, "samavaya_native", "mysql_native_password", "native secret").await;

        // MariaDB's own plugins, once loaded with `INSTALL SONAME 'auth_ed25519'` and
        // `INSTALL SONAME 'auth_parsec'` (MariaDB 11.6+).
        let mut mariadb_plugins = Vec::new();
        if mariadb {
            for plugin in ["ed25519", "parsec"] {
                let name = format!("samavaya_{plugin}");
                match try_create_user(&mut admin, &name, plugin, &format!("{plugin} secret")).await {
                    Ok(()) => mariadb_plugins.push((name, plugin)),
                    Err(error) => eprintln!("skipped {plugin}: {error}"),
                }
            }
        }
        admin.close().await.expect("close");

        if native.is_ok() {
            let options = options(&url).username("samavaya_native").password("native secret");
            let mut conn = MySqlConnection::connect_with(&options).await.expect("native password");
            let one: i64 = query_scalar("SELECT 1").fetch_one(&mut conn).await.expect("query");
            assert_eq!(one, 1);
        } else {
            eprintln!("skipped mysql_native_password: the server does not enable it");
        }

        for (name, plugin) in &mariadb_plugins {
            let options = options(&url).username(name).password(&format!("{plugin} secret"));
            if !cfg!(feature = "mysql-ed25519") {
                let refused = MySqlConnection::connect_with(&options).await;
                assert!(matches!(refused, Err(Error::Configuration(_))), "{plugin}: {refused:?}");
                continue;
            }
            let mut conn = MySqlConnection::connect_with(&options)
                .await
                .unwrap_or_else(|error| panic!("{plugin}: {error}"));
            let user: String = query_scalar("SELECT CURRENT_USER()")
                .fetch_one(&mut conn)
                .await
                .expect("query");
            assert_eq!(user, format!("{name}@%"));
            conn.close().await.expect("close");

            let wrong = MySqlConnection::connect_with(&options.password("wrong")).await;
            assert!(matches!(wrong, Err(Error::Database(_))), "{plugin}: {wrong:?}");
        }

        if sha2.is_err() {
            eprintln!("skipped caching_sha2_password: the server does not offer it");
            return;
        }

        // A fresh caching_sha2_password user needs full authentication: over plaintext, that
        // takes RSA, so without `mysql-rsa` it must fail with a clear configuration error.
        let options = options(&url).username("samavaya_sha2").password("sha2 secret");
        let result = MySqlConnection::connect_with(&options).await;
        if cfg!(feature = "mysql-rsa") {
            result.expect("caching_sha2_password over RSA");
        } else {
            let Err(error) = result else {
                panic!("full authentication succeeded over plaintext without RSA");
            };
            assert!(matches!(error, Error::Configuration(_)), "{error:?}");
        }

        let wrong = MySqlConnection::connect_with(&options.password("wrong")).await;
        assert!(
            matches!(wrong, Err(Error::Database(_)) | Err(Error::Configuration(_))),
            "{wrong:?}"
        );
    });
}

#[cfg(unix)]
#[test]
fn connects_over_a_unix_socket() {
    let (Some(url), Ok(socket)) = (url(), env::var("SAMAVAYA_MYSQL_SOCKET")) else {
        eprintln!("skipped: SAMAVAYA_MYSQL_SOCKET is not set");
        return;
    };
    run(async {
        let mut admin = MySqlConnection::connect_with(&options(&url)).await.expect("connect");
        create_user(&mut admin, "samavaya_socket", "caching_sha2_password", "socket secret").await;
        admin.close().await.expect("close");

        // A Unix socket counts as secure, so full authentication sends the password directly.
        let options = options(&url)
            .socket(&socket)
            .username("samavaya_socket")
            .password("socket secret");
        let mut conn = MySqlConnection::connect_with(&options).await.expect("connect");
        let one: i64 = query_scalar("SELECT 1").fetch_one(&mut conn).await.expect("query");
        assert_eq!(one, 1);
    });
}

#[test]
fn pools_drain_dropped_transactions_before_reuse() {
    let Some(url) = url() else { return };
    run(async {
        let pool = MySqlPoolOptions::new()
            .max_connections(1)
            .test_before_acquire(false)
            .connect_lazy_with(options(&url));

        raw_sql("CREATE TABLE IF NOT EXISTS pool_items (id INT) ENGINE = InnoDB; DELETE FROM pool_items")
            .execute(&pool)
            .await
            .expect("create");

        let mut tx = pool.begin().await.expect("begin");
        query("INSERT INTO pool_items VALUES (1)")
            .execute(&mut *tx)
            .await
            .expect("insert");
        drop(tx);

        let mut conn = pool.acquire().await.expect("acquire");
        assert!(!conn.should_flush(), "the connection was handed out dirty");
        let rows: i64 = query_scalar("SELECT COUNT(*) FROM pool_items")
            .fetch_one(&mut *conn)
            .await
            .expect("count");
        assert_eq!(rows, 0);
        raw_sql("DROP TABLE pool_items")
            .execute(&mut *conn)
            .await
            .expect("drop");
    });
}

#[test]
fn prepares_statements_explicitly() {
    with_conn(async |conn| {
        let statement = (&mut *conn)
            .prepare(samavaya_db::SqlStr::from_static("SELECT ? * 2 AS doubled"))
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

#[cfg(feature = "tls")]
mod tls {
    use karmaio::tls::rustls::crypto::CryptoProvider;

    use super::*;

    fn install_provider() {
        let _ = CryptoProvider::install_default(rustls_graviola::default_provider());
    }

    #[test]
    fn required_tls_encrypts_and_allows_full_authentication() {
        let Some(url) = url() else { return };
        run(async {
            install_provider();
            let mut admin = MySqlConnection::connect_with(&options(&url)).await.expect("connect");
            create_user(&mut admin, "samavaya_tls", "caching_sha2_password", "tls secret").await;
            admin.close().await.expect("close");

            // A fresh caching_sha2_password user takes full authentication, which over TLS sends
            // the password directly.
            let options = options(&url)
                .ssl_mode(MySqlSslMode::Required)
                .username("samavaya_tls")
                .password("tls secret");
            let mut conn = MySqlConnection::connect_with(&options).await.expect("connect");

            let cipher: (String, String) = query_as("SHOW SESSION STATUS LIKE 'Ssl_cipher'")
                .fetch_one(&mut conn)
                .await
                .expect("query");
            assert!(!cipher.1.is_empty(), "the connection is not encrypted");

            // A dropped stream over TLS is drained like one over plain TCP.
            {
                let mut rows = query("SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3").fetch(&mut conn);
                rows.next().await.expect("a row").expect("row");
            }
            let one: i64 = query_scalar("SELECT 1").fetch_one(&mut conn).await.expect("query");
            assert_eq!(one, 1);
        });
    }
}
