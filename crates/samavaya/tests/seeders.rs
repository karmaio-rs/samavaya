//! Seeders: discovery, seeding runs, seeders that call each other, failures and muted events.
//! One test, since the event sink is process-wide.
//!
//! The run goes against SQLite, and against Postgres and MySQL (or MariaDB) when
//! `SAMAVAYA_POSTGRES_URL` and `SAMAVAYA_MYSQL_URL` are set.

#![cfg(all(feature = "postgres", feature = "mysql", feature = "_sqlite", feature = "seeders"))]

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};

use samavaya::db::{self, SeedError, Seeders, seeder};
use samavaya::driver::any::{AnyKind, AnyPool};
use samavaya::model::{Event, EventSink, create, model, set_event_sink};
use samavaya::{Error, Result};

#[model(table = "sd_roles")]
pub struct Role {
    pub id: i64,
    pub name: String,
}

#[model(table = "sd_users")]
pub struct User {
    pub id: i64,
    pub name: String,
}

/// The default seeder, which runs the others; `users` runs `roles` too, which still runs once.
#[seeder(default, without_events)]
async fn database() -> Result<()> {
    roles().await?;
    users().await?;
    Ok(())
}

#[seeder]
async fn roles() -> Result<()> {
    for name in ["admin", "editor"] {
        create!(Role { name }).await?;
    }
    Ok(())
}

#[seeder]
async fn users() -> Result<()> {
    roles().await?;
    create!(User { name: "Taylor" }).await?;
    Ok(())
}

/// A seeder with an error type of its own, which fails after writing.
#[seeder]
async fn failing() -> std::result::Result<(), std::io::Error> {
    roles()
        .await
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    Err(std::io::Error::other("out of seeds"))
}

static EVENTS: AtomicUsize = AtomicUsize::new(0);

struct Counter;

impl EventSink for Counter {
    fn dispatched(&self, _: &Event) {
        EVENTS.fetch_add(1, Ordering::SeqCst);
    }
}

fn run<F: Future>(future: F) -> F::Output {
    karmaio::Runtime::new().expect("runtime").block_on(future)
}

fn targets() -> Vec<(&'static str, String)> {
    let path = std::env::temp_dir().join(format!("samavaya-seeders-{}.db", std::process::id()));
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

const DROP: &str = "DROP TABLE IF EXISTS sd_roles; DROP TABLE IF EXISTS sd_users";

async fn execute(sql: String) -> Result<()> {
    samavaya::driver::raw_sql(samavaya::driver::AssertSqlSafe(sql))
        .execute(&db::default_connection()?)
        .await?;
    Ok(())
}

async fn create_tables() -> Result<()> {
    let id = match db::default_connection()?.kind() {
        AnyKind::Postgres => "BIGSERIAL PRIMARY KEY",
        AnyKind::MySql => "BIGINT AUTO_INCREMENT PRIMARY KEY",
        _ => "INTEGER PRIMARY KEY AUTOINCREMENT",
    };
    execute(format!(
        "{DROP}; CREATE TABLE sd_roles (id {id}, name VARCHAR(20) NOT NULL); \
         CREATE TABLE sd_users (id {id}, name VARCHAR(20) NOT NULL)"
    ))
    .await
}

async fn counts() -> Result<(u64, u64)> {
    Ok((
        db::table("sd_roles").count().await?,
        db::table("sd_users").count().await?,
    ))
}

#[test]
fn seeders_run_once_per_run_in_a_transaction() {
    set_event_sink(Counter);
    let mut seeders = Seeders::new();
    seeders.discover(env!("CARGO_CRATE_NAME"));
    seeders.validate().unwrap();
    assert_eq!(
        seeders.names().collect::<Vec<_>>(),
        ["database", "failing", "roles", "users"]
    );
    assert_eq!(seeders.default_name(), Some("database"));

    for (kind, url) in targets() {
        run(async {
            let name = format!("seeders-{kind}");
            db::register(&name, AnyPool::connect(&url).await.unwrap());
            let result = db::using_connection(&name, scenario(&seeders)).await;
            if let Ok(conn) = db::connection(&name) {
                let _ = samavaya::driver::raw_sql(samavaya::driver::AssertSqlSafe(DROP))
                    .execute(&conn)
                    .await;
            }
            db::unregister(&name).unwrap().close();
            if let Err(error) = result {
                panic!("{kind}: {error}");
            }
        });
    }
}

async fn scenario(seeders: &Seeders) -> Result<()> {
    create_tables().await?;

    // The default seeder runs each seeder once, reporting them as they finish, and mutes events.
    let reported = Rc::new(RefCell::new(Vec::new()));
    let report = reported.clone();
    let events = EVENTS.load(Ordering::SeqCst);
    let seeded = seeders
        .run(None)
        .on_seeded(move |seeded| report.borrow_mut().push(seeded.name))
        .await
        .unwrap();
    assert_eq!(
        seeded.iter().map(|seeded| seeded.name).collect::<Vec<_>>(),
        ["roles", "users", "database"]
    );
    assert_eq!(*reported.borrow(), ["roles", "users", "database"]);
    assert!(seeded[2].duration >= seeded[0].duration);
    assert_eq!(counts().await?, (2, 1));
    assert_eq!(EVENTS.load(Ordering::SeqCst), events);

    // A seeder by name, with events, runs the seeders it calls once.
    let seeded = seeders.run(Some("users")).await.unwrap();
    assert_eq!(
        seeded.iter().map(|seeded| seeded.name).collect::<Vec<_>>(),
        ["roles", "users"]
    );
    assert_eq!(counts().await?, (4, 2));
    assert_eq!(EVENTS.load(Ordering::SeqCst), events + 3);

    // A failure rolls the whole run back, and keeps the seeder's own error.
    let error = seeders.run(Some("failing")).await.unwrap_err();
    assert!(matches!(&error, SeedError::Failed { seeder: "failing", .. }), "{error}");
    assert_eq!(error.to_string(), "seeder `failing` failed: out of seeds");
    assert_eq!(counts().await?, (4, 2));

    let error = seeders.run(Some("posts")).await.unwrap_err();
    assert!(matches!(error, SeedError::NotFound(_)), "{error}");

    // Outside a run, a seeder runs each time it's called.
    roles().await?;
    roles().await?;
    assert_eq!(counts().await?, (8, 2));
    Ok::<_, Error>(())
}
