//! The zlib compressed protocol against a real server.

use std::time::Duration;

use karmaio::{stream::Stream, time::timeout};
use samavaya_db::{
    Connection, Row,
    mysql::{MySqlCompression, MySqlConnection, MySqlPoolOptions},
    query, query_scalar, raw_sql,
};

use super::{allow_deep_recursion, is_mariadb, options, run, url};

/// Runs `test` with a fresh compressed connection, then closes it. A framing bug tends to
/// leave both sides waiting, so the test fails after a timeout instead of hanging.
fn with_compressed_conn(test: impl AsyncFnOnce(&mut MySqlConnection)) {
    let Some(url) = url() else { return };
    run(async {
        let options = options(&url).compression(MySqlCompression::Zlib);
        let mut conn = MySqlConnection::connect_with(&options).await.expect("connect");
        timeout(Duration::from_secs(30), test(&mut conn))
            .await
            .expect("the test timed out");
        conn.close().await.expect("close");
    });
}

/// The connection's compression algorithm, or an empty string. MariaDB reports only whether
/// compression is on, and only offers zlib.
async fn algorithm(conn: &mut MySqlConnection) -> String {
    if is_mariadb(conn).await {
        let row = query("SHOW SESSION STATUS LIKE 'Compression'")
            .fetch_one(&mut *conn)
            .await
            .expect("status");
        let on = row.get::<String, _>(1) == "ON";
        return if on { "zlib".to_owned() } else { String::new() };
    }

    let row = query("SHOW SESSION STATUS LIKE 'Compression_algorithm'")
        .fetch_one(&mut *conn)
        .await
        .expect("status");
    row.get(1)
}

/// Bytes that zlib cannot shrink, so they travel in uncompressed frames.
fn noise(len: usize) -> Vec<u8> {
    let mut state = 0x2545_f491_u32;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state.to_le_bytes()[0]
        })
        .collect()
}

#[test]
fn negotiates_zlib_and_runs_queries() {
    with_compressed_conn(async |conn| {
        assert_eq!(algorithm(conn).await, "zlib");

        let answer: i64 = query_scalar("SELECT ?")
            .bind(42_i64)
            .fetch_one(&mut *conn)
            .await
            .expect("query");
        assert_eq!(answer, 42);

        let mut results = raw_sql("SELECT 1; SELECT 'two'; DO 3").fetch_many(&mut *conn);
        let mut steps = 0;
        while let Some(step) = results.next().await {
            step.expect("step");
            steps += 1;
        }
        drop(results);
        assert_eq!(steps, 5, "two rows and three results");

        conn.ping().await.expect("ping");
    });
}

#[test]
fn uncompressed_connections_stay_uncompressed() {
    let Some(url) = url() else { return };
    run(async {
        let mut conn = MySqlConnection::connect_with(&options(&url)).await.expect("connect");
        assert_eq!(algorithm(&mut conn).await, "");
        conn.close().await.expect("close");
    });
}

#[test]
fn large_payloads_span_frames_and_packets() {
    with_compressed_conn(async |conn| {
        // Compressible and larger than one packet, from the server.
        let len: i64 = 20 * 1024 * 1024;
        let text: String = query_scalar("SELECT REPEAT('x', ?)")
            .bind(len)
            .fetch_one(&mut *conn)
            .await
            .expect("query");
        assert_eq!(text.len(), usize::try_from(len).expect("length"));

        // Incompressible and larger than one frame, to the server.
        let blob = noise(17 * 1024 * 1024);
        let echoed: i64 = query_scalar("SELECT LENGTH(?)")
            .bind(blob)
            .fetch_one(&mut *conn)
            .await
            .expect("query");
        assert_eq!(echoed, 17 * 1024 * 1024);

        // Incompressible bytes round trip unchanged.
        let blob = noise(100_000);
        let got: Vec<u8> = query_scalar("SELECT ?")
            .bind(blob.clone())
            .fetch_one(&mut *conn)
            .await
            .expect("query");
        assert_eq!(got, blob);
    });
}

#[test]
fn dropped_queries_and_streams_are_drained() {
    with_compressed_conn(async |conn| {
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

        let stalled = timeout(
            Duration::from_millis(50),
            query("SELECT SLEEP(0.3)").execute(&mut *conn),
        )
        .await;
        assert!(stalled.is_err(), "the query finished before the timeout");
        let answer: i64 = query_scalar("SELECT 7").fetch_one(&mut *conn).await.expect("query");
        assert_eq!(answer, 7);
    });
}

#[test]
fn a_queued_rollback_is_sent_before_the_next_command() {
    with_compressed_conn(async |conn| {
        raw_sql("CREATE TEMPORARY TABLE compressed_items (id INT) ENGINE = InnoDB")
            .execute(&mut *conn)
            .await
            .expect("create");

        let mut tx = conn.begin().await.expect("begin");
        query("INSERT INTO compressed_items VALUES (1)")
            .execute(&mut *tx)
            .await
            .expect("insert");
        // Queues a ROLLBACK in the compression staging buffer, sent before the next command.
        drop(tx);

        let rows: i64 = query_scalar("SELECT COUNT(*) FROM compressed_items")
            .fetch_one(&mut *conn)
            .await
            .expect("count");
        assert_eq!(rows, 0);
        assert!(!conn.is_in_transaction());
    });
}

#[test]
fn pools_compress_connections_from_the_url() {
    let Some(url) = url() else { return };
    let separator = if url.contains('?') { '&' } else { '?' };
    let url = format!("{url}{separator}compression=zlib&ssl-mode=disabled");
    run(async {
        let pool = MySqlPoolOptions::new()
            .max_connections(1)
            .connect(&url)
            .await
            .expect("connect");
        let mut conn = pool.acquire().await.expect("acquire");
        assert_eq!(algorithm(&mut conn).await, "zlib");
    });
}

#[cfg(feature = "tls")]
#[test]
fn compresses_inside_tls() {
    use karmaio::tls::rustls::crypto::CryptoProvider;
    use samavaya_db::mysql::MySqlSslMode;

    let Some(url) = url() else { return };
    run(async {
        let _ = CryptoProvider::install_default(rustls_graviola::default_provider());
        let options = options(&url)
            .ssl_mode(MySqlSslMode::Required)
            .compression(MySqlCompression::Zlib);
        let mut conn = MySqlConnection::connect_with(&options).await.expect("connect");

        let cipher = query("SHOW SESSION STATUS LIKE 'Ssl_cipher'")
            .fetch_one(&mut conn)
            .await
            .expect("status");
        assert!(
            !cipher.get::<String, _>(1).is_empty(),
            "the connection is not encrypted"
        );
        assert_eq!(algorithm(&mut conn).await, "zlib");

        let text: String = query_scalar("SELECT REPEAT('tls', 100000)")
            .fetch_one(&mut conn)
            .await
            .expect("query");
        assert_eq!(text.len(), 300_000);
        conn.close().await.expect("close");
    });
}
