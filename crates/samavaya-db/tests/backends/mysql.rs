//! The shared suite against MySQL.

use samavaya_db::{
    AssertSqlSafe, Connection,
    mysql::{MySql, MySqlConnectOptions, MySqlConnection, MySqlQueryResult, MySqlSslMode},
    raw_sql,
};

use crate::{Backend, run};

type DB = MySql;

/// Options for the test server. Plaintext, so the suite runs with or without the `tls` feature.
fn server() -> Option<MySqlConnectOptions> {
    let url = std::env::var("SAMAVAYA_MYSQL_URL").ok()?;
    let options: MySqlConnectOptions = url.parse().expect("url");
    Some(options.ssl_mode(MySqlSslMode::Disabled))
}

impl Backend for MySql {
    fn create(name: &str) -> Option<MySqlConnectOptions> {
        let options = server()?;
        run(async {
            let mut conn = MySqlConnection::connect_with(&options).await.expect("connect");
            raw_sql(AssertSqlSafe(format!("CREATE DATABASE {name}")))
                .execute(&mut conn)
                .await
                .expect("create database");
            conn.close().await.expect("close");
        });
        Some(options.database(name))
    }

    fn destroy(name: &str) {
        let Some(options) = server() else { return };
        run(async {
            let Ok(mut conn) = MySqlConnection::connect_with(&options).await else {
                return;
            };
            let _ = raw_sql(AssertSqlSafe(format!("DROP DATABASE IF EXISTS {name}")))
                .execute(&mut conn)
                .await;
            let _ = conn.close().await;
        });
    }

    fn rows_affected(result: &MySqlQueryResult) -> u64 {
        result.rows_affected()
    }

    const ID: &'static str = "BIGINT AUTO_INCREMENT PRIMARY KEY";
    const BLOB: &'static str = "LONGBLOB";
    const TEXT: &'static str = "LONGTEXT";
    const SLOW_QUERY: &'static str = "SELECT SLEEP(0.3)";
    // A scalar subquery that returns two rows.
    const SLOW_FAILING_QUERY: &'static str = "SELECT (SELECT SLEEP(0.3) UNION ALL SELECT 2)";
}

#[path = "suite/cancellation.rs"]
mod cancellation;
#[path = "suite/connection.rs"]
mod connection;
#[path = "suite/errors.rs"]
mod errors;
#[path = "suite/generic.rs"]
mod generic;
#[path = "suite/pool.rs"]
mod pool;
#[path = "suite/queries.rs"]
mod queries;
#[path = "suite/transactions.rs"]
mod transactions;
