//! Query listeners. One test, since listeners are process-wide.
//!
//! Runs against SQLite, and against Postgres and MySQL (or MariaDB) when `SAMAVAYA_POSTGRES_URL`
//! and `SAMAVAYA_MYSQL_URL` are set.

#![cfg(all(feature = "postgres", feature = "mysql", feature = "_sqlite"))]

use std::any::type_name;
use std::sync::Mutex;

use karmaio::stream::TryStreamExt;
use samavaya::db::{self, QueryInfo, col};
use samavaya::driver::any::{AnyKind, AnyPool};
use samavaya::driver::{AssertSqlSafe, raw_sql};
use samavaya::{Error, Result, values};

static SEEN: Mutex<Vec<QueryInfo>> = Mutex::new(Vec::new());

/// The statements reported on `connection` since the last call.
fn take(connection: Option<&str>) -> Vec<QueryInfo> {
    let mut seen = SEEN.lock().unwrap();
    let (mine, others) = seen.drain(..).partition(|q| q.connection.as_deref() == connection);
    *seen = others;
    mine
}

fn sql(seen: &[QueryInfo]) -> Vec<&str> {
    seen.iter().map(|q| q.sql.as_str()).collect()
}

fn run<F: Future>(future: F) -> F::Output {
    karmaio::Runtime::new().expect("runtime").block_on(future)
}

fn targets() -> Vec<(&'static str, String)> {
    let path = std::env::temp_dir().join(format!("samavaya-listen-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let mut targets = vec![("sqlite", format!("sqlite://{}?mode=rwc", path.display()))];
    if let Ok(url) = std::env::var("SAMAVAYA_POSTGRES_URL") {
        targets.push(("postgres", url));
    }
    if let Ok(url) = std::env::var("SAMAVAYA_MYSQL_URL") {
        targets.push(("mysql", url));
    }
    targets
}

#[test]
fn listeners_see_every_statement_that_succeeds() {
    db::listen(|query| SEEN.lock().unwrap().push(query.clone()));

    for (kind, url) in targets() {
        run(async {
            let name = format!("listen-{kind}");
            let pool = AnyPool::connect(&url).await.unwrap();
            db::register(&name, pool.clone());
            let result = db::using_connection(&name, scenario(&name, &pool)).await;
            let _ = raw_sql("DROP TABLE IF EXISTS ls_items")
                .execute(&db::connection(&name).unwrap())
                .await;
            db::unregister(&name).unwrap().close();
            if let Err(error) = result {
                panic!("{kind}: {error}");
            }
        });
    }
}

async fn scenario(name: &str, pool: &AnyPool) -> Result<()> {
    let me = Some(name);
    let conn = db::connection(name)?;
    raw_sql("DROP TABLE IF EXISTS ls_items").execute(&conn).await?;
    take(me);

    // A raw driver query on a connection reports its SQL, without bindings.
    raw_sql(AssertSqlSafe(
        "CREATE TABLE ls_items (id BIGINT NOT NULL, label VARCHAR(20))".to_owned(),
    ))
    .execute(&conn)
    .await?;
    let seen = take(me);
    assert_eq!(
        sql(&seen),
        ["CREATE TABLE ls_items (id BIGINT NOT NULL, label VARCHAR(20))"]
    );
    assert!(seen[0].bindings.is_empty());

    // Builder queries report each bound value's type.
    db::table("ls_items")
        .insert(values! { id: 1_i64, label: String::from("one") })
        .await?;
    let ids: Vec<i64> = db::table("ls_items").filter(col("id").ge(1_i32)).pluck("id").await?;
    assert_eq!(ids, [1]);
    let seen = take(me);
    assert_eq!(seen.len(), 2);
    assert!(seen[0].sql.starts_with("INSERT INTO"));
    let types: Vec<_> = seen[0].bindings.iter().map(|b| b.type_name).collect();
    assert_eq!(types, [type_name::<i64>(), type_name::<String>()]);
    assert!(seen[1].sql.starts_with("SELECT"));
    assert_eq!(seen[1].bindings[0].type_name, type_name::<i32>());

    // A stream reports once it ends.
    let rows: Vec<(i64,)> = db::table("ls_items")
        .select(["id"])
        .cursor::<(i64,)>()
        .try_collect()
        .await?;
    assert_eq!(rows, [(1,)]);
    assert_eq!(take(me).len(), 1);

    // A failed statement isn't reported.
    assert!(db::table("ls_missing").count().await.is_err());
    assert!(take(me).is_empty());

    // Transactions report their begins, savepoints, rollbacks and commits.
    db::transaction(async |tx| {
        db::table("ls_items")
            .insert(values! { id: 2_i64, label: None::<String> })
            .await?;
        let savepoint = tx.begin().await?;
        savepoint.rollback().await?;
        tx.transaction(async |_| Ok(())).await
    })
    .await?;
    let begin = match conn.kind() {
        AnyKind::Sqlite => "BEGIN IMMEDIATE",
        _ => "BEGIN",
    };
    let seen = take(me);
    let statements = sql(&seen);
    assert_eq!(statements[0], begin);
    assert!(statements[1].starts_with("INSERT INTO"));
    assert_eq!(
        statements[2..],
        [
            "SAVEPOINT _samavaya_savepoint_1",
            "ROLLBACK TO SAVEPOINT _samavaya_savepoint_1",
            "SAVEPOINT _samavaya_savepoint_1",
            "RELEASE SAVEPOINT _samavaya_savepoint_1",
            "COMMIT",
        ]
    );

    let failed = db::transaction(async |_| -> Result<()> { Err(Error::other("stop")) }).await;
    assert!(failed.is_err());
    assert_eq!(sql(&take(me)), [begin, "ROLLBACK"]);

    // Raw driver queries in a transaction report its connection.
    let mut tx = db::begin().await?;
    raw_sql("DELETE FROM ls_items WHERE label IS NULL")
        .execute(&mut tx)
        .await?;
    tx.commit().await?;
    assert_eq!(
        sql(&take(me)),
        [begin, "DELETE FROM ls_items WHERE label IS NULL", "COMMIT"]
    );

    // A query given a pool has no connection name.
    assert_eq!(db::table("ls_items").on(pool).count().await?, 1);
    assert_eq!(take(None).len(), 1);

    // Unprepared statements report too.
    db::query!("DELETE FROM ls_items").unprepared().await?;
    assert_eq!(sql(&take(me)), ["DELETE FROM ls_items"]);
    Ok(())
}
