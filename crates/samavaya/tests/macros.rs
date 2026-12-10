//! `query!`, `raw!` and `#[derive(FromRow)]`.
//!
//! The SQL snapshots need no server. The live tests run against SQLite, and against Postgres and
//! MySQL (or MariaDB) when `SAMAVAYA_POSTGRES_URL` and `SAMAVAYA_MYSQL_URL` are set.

#![cfg(all(feature = "postgres", feature = "mysql", feature = "_sqlite", feature = "json"))]

use karmaio::stream::TryStreamExt;
use samavaya::db::{self, col};
use samavaya::driver::any::{AnyPool, AnyRow};
use samavaya::driver::{AssertSqlSafe, Row, raw_sql};
use samavaya::{Dialect, Error, FromRow, Result, values};
use serde::Deserialize;

fn run<F: Future>(future: F) -> F::Output {
    karmaio::Runtime::new().expect("runtime").block_on(future)
}

// SQL snapshots.

#[test]
fn captures_become_placeholders_for_each_dialect() {
    let id = 7_i64;
    let roles = ["admin", "editor"];
    let query = db::query!("SELECT * FROM users WHERE id = {id} AND role IN ({...roles}) AND note = '{{x}}'");

    assert_eq!(
        query.to_sql(Dialect::Postgres).unwrap(),
        "SELECT * FROM users WHERE id = $1 AND role IN ($2, $3) AND note = '{{x}}'"
    );
    assert_eq!(
        query.to_sql(Dialect::MySql).unwrap(),
        "SELECT * FROM users WHERE id = ? AND role IN (?, ?) AND note = '{{x}}'"
    );
}

#[test]
fn rows_expand_fields_and_options_bind_null() {
    struct NewUser {
        name: &'static str,
        email: Option<String>,
    }
    let users = [
        NewUser {
            name: "Taylor",
            email: Some("t@example.com".into()),
        },
        NewUser {
            name: "Jess",
            email: None,
        },
    ];
    let query = db::query!("INSERT INTO users (name, email) VALUES {...users(name, email)}");
    assert_eq!(
        query.to_sql(Dialect::Postgres).unwrap(),
        "INSERT INTO users (name, email) VALUES ($1, $2), ($3, NULL)"
    );

    let none: Vec<NewUser> = Vec::new();
    let empty = db::query!("INSERT INTO users (name, email) VALUES {...none(name, email)}");
    assert!(matches!(empty.to_sql(Dialect::Sqlite), Err(Error::InvalidQuery(_))));
    let empty_list: [i64; 0] = [];
    let empty = db::query!("SELECT * FROM users WHERE id IN ({...empty_list})");
    assert!(matches!(empty.to_sql(Dialect::Sqlite), Err(Error::InvalidQuery(_))));
}

#[test]
fn raw_expressions_capture_values_inside_builders() {
    let multiplier = 2.5_f64;
    let minimum = 10_i64;
    let query = db::table("players")
        .select((col("name"), db::raw!("score * {multiplier}").alias("rank")))
        .filter(db::raw!("score > {minimum}"));
    assert_eq!(
        query.to_sql(Dialect::Postgres).unwrap(),
        r#"SELECT "name", score * $1 AS "rank" FROM "players" WHERE score > $2"#
    );
}

// FromRow.

#[derive(Debug, PartialEq, Deserialize)]
struct Preferences {
    theme: String,
}

#[derive(Debug, PartialEq, FromRow)]
struct Subscriber {
    id: i64,
    #[samavaya(rename = "email_address")]
    email: String,
    nickname: Option<String>,
    #[samavaya(json)]
    preferences: Preferences,
    #[samavaya(json)]
    tags: Option<Vec<String>>,
    #[samavaya(default)]
    missing: i64,
    #[samavaya(skip)]
    skipped: Vec<u8>,
    #[samavaya(try_from = "i64")]
    small: u8,
    #[samavaya(flatten)]
    address: Address,
}

#[derive(Debug, PartialEq, FromRow)]
#[samavaya(rename_all = "camelCase")]
struct Address {
    street_name: String,
}

#[derive(Debug, PartialEq, FromRow)]
struct Pair(i64, String);

#[derive(Debug, PartialEq, FromRow)]
struct Borrowed<'r> {
    name: &'r str,
}

#[derive(Debug, PartialEq, FromRow)]
#[samavaya(default)]
struct Defaults {
    present: i64,
    absent: String,
}

#[test]
fn derived_rows_decode_every_attribute() {
    run(async {
        let pool = AnyPool::connect("sqlite::memory:").await.unwrap();
        db::register("macros-from-row", pool);

        let select = db::query!(
            r#"SELECT 1 AS id, 'a@example.com' AS email_address, NULL AS nickname,
                      '{"theme": "dark"}' AS preferences, 'null' AS tags, 200 AS small,
                      'Main St' AS "streetName""#
        )
        .connection("macros-from-row");
        let subscriber: Subscriber = select.sole().await.unwrap();
        assert_eq!(
            subscriber,
            Subscriber {
                id: 1,
                email: "a@example.com".into(),
                nickname: None,
                preferences: Preferences { theme: "dark".into() },
                tags: None,
                missing: 0,
                skipped: Vec::new(),
                small: 200,
                address: Address {
                    street_name: "Main St".into()
                },
            }
        );

        let too_big = db::query!(
            r#"SELECT 1 AS id, 'a' AS email_address, NULL AS nickname, '{"theme": "x"}' AS preferences,
                      NULL AS tags, 300 AS small, 'x' AS "streetName""#
        )
        .connection("macros-from-row");
        let error = too_big.sole::<Subscriber>().await.unwrap_err();
        assert!(error.to_string().contains("small"), "{error}");

        let pair: Pair = db::query!("SELECT 2, 'two'")
            .connection("macros-from-row")
            .sole()
            .await
            .unwrap();
        assert_eq!(pair, Pair(2, "two".into()));

        let rows: Vec<AnyRow> = db::query!("SELECT 'borrowed' AS name")
            .connection("macros-from-row")
            .rows()
            .await
            .unwrap();
        assert_eq!(Borrowed::from_row(&rows[0]).unwrap(), Borrowed { name: "borrowed" });

        let defaults: Defaults = db::query!("SELECT 5 AS present")
            .connection("macros-from-row")
            .sole()
            .await
            .unwrap();
        assert_eq!(
            defaults,
            Defaults {
                present: 5,
                absent: String::new()
            }
        );

        db::unregister("macros-from-row").unwrap().close();
    });
}

// Live queries.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Postgres,
    MySql,
    Sqlite,
}

fn targets(test: &str) -> Vec<(Kind, String)> {
    let path = std::env::temp_dir().join(format!("samavaya-macros-{test}-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let mut targets = vec![(Kind::Sqlite, format!("sqlite://{}?mode=rwc", path.display()))];
    if let Ok(url) = std::env::var("SAMAVAYA_POSTGRES_URL") {
        targets.push((Kind::Postgres, url));
    }
    if let Ok(url) = std::env::var("SAMAVAYA_MYSQL_URL") {
        targets.push((Kind::MySql, url));
    }
    targets
}

/// Runs `scenario` once per target, with a connection of its own as the default and a fresh
/// `qm_{test}` table of `id`, `name` and `votes`.
fn each_target(test: &str, scenario: impl AsyncFn(Kind, String) -> Result<()>) {
    for (kind, url) in targets(test) {
        let name = format!("macros-{test}-{kind:?}");
        let table = format!("qm_{test}");
        let id = match kind {
            Kind::Postgres => "BIGSERIAL PRIMARY KEY",
            Kind::MySql => "BIGINT AUTO_INCREMENT PRIMARY KEY",
            Kind::Sqlite => "INTEGER PRIMARY KEY AUTOINCREMENT",
        };

        run(async {
            db::register(&name, AnyPool::connect(&url).await.expect("connect"));
            let conn = db::connection(&name).unwrap();
            raw_sql(AssertSqlSafe(format!(
                "DROP TABLE IF EXISTS {table}; CREATE TABLE {table} (id {id}, name VARCHAR(50) NOT NULL, votes BIGINT NOT NULL)"
            )))
            .execute(&conn)
            .await
            .expect("create table");

            let result = db::using_connection(&name, scenario(kind, table.clone())).await;

            raw_sql(AssertSqlSafe(format!("DROP TABLE {table}")))
                .execute(&conn)
                .await
                .expect("drop table");
            db::unregister(&name).expect("registered").close();

            if let Err(error) = result {
                panic!("{kind:?}: {error}");
            }
        });
    }
}

#[derive(Debug, PartialEq, FromRow)]
struct Player {
    name: String,
    votes: i64,
}

#[test]
fn queries_read_and_write() {
    each_target("rw", async |_, _| {
        let players = [
            Player {
                name: "Taylor".into(),
                votes: 10,
            },
            Player {
                name: "Abigail".into(),
                votes: 3,
            },
            Player {
                name: "James".into(),
                votes: 7,
            },
        ];
        let inserted = db::query!("INSERT INTO qm_rw (name, votes) VALUES {...players(name, votes)}")
            .execute()
            .await?;
        assert_eq!(inserted, 3);

        let all: Vec<Player> = db::query!("SELECT name, votes FROM qm_rw ORDER BY votes").get().await?;
        assert_eq!(all.iter().map(|p| p.votes).collect::<Vec<_>>(), [3, 7, 10]);

        let threshold = 5_i64;
        let names: Vec<String> = db::table("qm_rw")
            .filter(db::raw!("votes > {threshold}"))
            .order_by("name")
            .pluck("name")
            .await?;
        assert_eq!(names, ["James", "Taylor"]);

        assert_eq!(db::query!("SELECT COUNT(*) FROM qm_rw").value::<i64>().await?, Some(3));
        assert_eq!(
            db::query!("SELECT name FROM qm_rw ORDER BY name")
                .pluck::<String>()
                .await?,
            ["Abigail", "James", "Taylor"]
        );
        let first: Option<Player> = db::query!("SELECT name, votes FROM qm_rw ORDER BY name")
            .first()
            .await?;
        assert_eq!(first.map(|p| p.name), Some("Abigail".into()));
        assert!(matches!(
            db::query!("SELECT name FROM qm_rw").sole::<(String,)>().await,
            Err(Error::MultipleRows)
        ));
        let streamed: Vec<(String,)> = db::query!("SELECT name FROM qm_rw ORDER BY name")
            .cursor::<(String,)>()
            .try_collect()
            .await?;
        assert_eq!(streamed.len(), 3);

        // Captures of every kind, on a transaction given as the first argument, which stays
        // usable afterwards.
        db::transaction(async |tx| {
            let player = Player {
                name: "Taylor".into(),
                votes: 0,
            };
            let others = ["James".to_owned()];
            let updated = db::query!(
                tx,
                "UPDATE qm_rw SET votes = votes + 1 WHERE name = {player.name} OR name IN ({...others})"
            )
            .execute()
            .await?;
            assert_eq!(updated, 2);
            let missing: Option<String> = None;
            let none = db::query!(tx, "SELECT COUNT(*) FROM qm_rw WHERE name = {missing}")
                .value::<i64>()
                .await?;
            assert_eq!(none, Some(0));
            Ok(())
        })
        .await?;
        assert_eq!(db::table("qm_rw").sum::<i64>("votes").await?, Some(22));

        // `unprepared` runs several statements, without captures.
        db::query!("UPDATE qm_rw SET votes = 0; DELETE FROM qm_rw WHERE name = 'James'")
            .unprepared()
            .await?;
        assert_eq!(db::table("qm_rw").sum::<i64>("votes").await?, Some(0));
        let votes = 1;
        assert!(matches!(
            db::query!("SELECT {votes}").unprepared().await,
            Err(Error::InvalidQuery(_))
        ));
        Ok(())
    });
}

#[test]
fn postgres_infers_the_type_of_strings() {
    let Ok(url) = std::env::var("SAMAVAYA_POSTGRES_URL") else {
        return;
    };

    run(async {
        db::register("macros-pg-strings", AnyPool::connect(&url).await.unwrap());
        let result = db::using_connection("macros-pg-strings", async {
            db::query!(
                "DROP TABLE IF EXISTS qm_orders; DROP TYPE IF EXISTS qm_status;
                 CREATE TYPE qm_status AS ENUM ('paid', 'shipped');
                 CREATE TABLE qm_orders (id BIGINT, status qm_status NOT NULL, ships_on DATE, code UUID)"
            )
            .unprepared()
            .await?;

            // A string compared with, and inserted into, an enum, a date and a UUID column.
            let (status, ships_on, code) = ("paid", "2026-12-24", "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11");
            db::query!("INSERT INTO qm_orders (id, status, ships_on, code) VALUES (1, {status}, {ships_on}, {code})")
                .execute()
                .await?;
            db::table("qm_orders")
                .insert(values! { id: 2, status: "shipped", ships_on: None::<String> })
                .await?;

            let paid = db::table("qm_orders").filter(col("status").eq("paid")).count().await?;
            let dated = db::query!("SELECT COUNT(*) FROM qm_orders WHERE ships_on = {ships_on} AND code = {code}")
                .value::<i64>()
                .await?;

            // Where nothing gives a string a type, a cast does.
            let search = "ai";
            let like =
                db::query!("SELECT COUNT(*) FROM qm_orders WHERE status::text LIKE concat('%', {search}::text, '%')")
                    .value::<i64>()
                    .await?;

            db::query!("DROP TABLE qm_orders; DROP TYPE qm_status")
                .unprepared()
                .await?;
            assert_eq!((paid, dated, like), (1, Some(1), Some(1)));
            Ok::<_, Error>(())
        })
        .await;
        db::unregister("macros-pg-strings").unwrap().close();
        result.unwrap();
    });
}

#[test]
fn rows_read_columns_by_name() {
    each_target("rows", async |_, table| {
        db::table(table.as_str())
            .insert(values! { name: "Ada", votes: 1 })
            .await?;
        let rows = db::table(table.as_str()).select(["name", "votes"]).rows().await?;
        assert_eq!(rows[0].try_get::<String, _>("name")?, "Ada");
        assert_eq!(rows[0].try_get::<i64, _>("votes")?, 1);
        Ok(())
    });
}
