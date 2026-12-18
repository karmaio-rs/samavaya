//! `#[derive(Table)]`: typed columns, typed rows and typed projections.
//!
//! The SQL snapshots need no server. The live tests run against SQLite, and against Postgres and
//! MySQL (or MariaDB) when `SAMAVAYA_POSTGRES_URL` and `SAMAVAYA_MYSQL_URL` are set.

#![cfg(all(feature = "postgres", feature = "mysql", feature = "_sqlite"))]

use karmaio::stream::TryStreamExt;
use samavaya::db::{self, Table, col};
use samavaya::driver::any::AnyPool;
use samavaya::driver::{AssertSqlSafe, raw_sql};
use samavaya::{Dialect, Error, Result, values};

/// A pivot table: `role_user`.
#[derive(Debug, Clone, PartialEq, Table)]
struct RoleUser {
    user_id: i64,
    role_id: i64,
    note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Table)]
#[samavaya(table = "tt_roles")]
struct Role {
    id: i64,
    #[samavaya(rename = "title")]
    name: String,
    #[samavaya(try_from = "i64")]
    level: u8,
}

fn sql<M>(query: &db::Builder<M>) -> String {
    query.to_sql(Dialect::Postgres).unwrap()
}

#[test]
fn derived_tables_name_their_table_and_columns() {
    assert_eq!(RoleUser::NAME, "role_user");
    assert_eq!(Role::NAME, "tt_roles");
    assert_eq!((Role::name.table(), Role::name.name()), ("tt_roles", "title"));
    assert_eq!(sql(&RoleUser::query()), r#"SELECT "role_user".* FROM "role_user""#);
}

#[test]
fn typed_conditions_compile_to_qualified_columns() {
    let mine = String::from("mine");
    let query = RoleUser::query()
        .filter(RoleUser::user_id.eq(7) & RoleUser::role_id.is_in([1, 2]))
        .filter(RoleUser::note.eq("x") | RoleUser::note.eq(&mine) | RoleUser::note.is_null())
        .filter(RoleUser::note.starts_with("a") & RoleUser::user_id.ne(RoleUser::role_id))
        .order_by(RoleUser::role_id.desc())
        .order_by(RoleUser::user_id);
    assert_eq!(
        sql(&query),
        r#"SELECT "role_user".* FROM "role_user" WHERE ("role_user"."user_id" = $1 AND "role_user"."role_id" IN ($2, $3)) AND ("role_user"."note" = $4 OR "role_user"."note" = $5 OR "role_user"."note" IS NULL) AND ("role_user"."note" ILIKE $6 AND "role_user"."user_id" <> "role_user"."role_id") ORDER BY "role_user"."role_id" DESC, "role_user"."user_id""#
    );
}

#[test]
fn custom_orders_compile_to_case_expressions() {
    let query = RoleUser::query().in_order_of(RoleUser::note, [Some("b".to_owned()), None]);
    assert_eq!(
        sql(&query),
        r#"SELECT "role_user".* FROM "role_user" ORDER BY CASE WHEN "role_user"."note" IS NOT DISTINCT FROM $1 THEN $2 WHEN "role_user"."note" IS NOT DISTINCT FROM NULL THEN $3 ELSE $4 END"#
    );
    assert_eq!(
        sql(&RoleUser::query().in_order_of(RoleUser::user_id, Vec::<i64>::new())),
        r#"SELECT "role_user".* FROM "role_user""#
    );
}

#[test]
fn typed_projections_and_subqueries() {
    let admins = Role::query().filter(Role::level.ge(5)).select(Role::id);
    let query = RoleUser::query()
        .filter(RoleUser::role_id.is_in(admins))
        .select((RoleUser::user_id, RoleUser::note));
    assert_eq!(
        query.to_sql(Dialect::Postgres).unwrap(),
        r#"SELECT "role_user"."user_id", "role_user"."note" FROM "role_user" WHERE "role_user"."role_id" IN (SELECT "tt_roles"."id" FROM "tt_roles" WHERE "tt_roles"."level" >= $1)"#
    );

    // Typed columns work in untyped positions, and untyped selections make untyped rows.
    let untyped = RoleUser::query()
        .select((RoleUser::user_id.expr(), col("note").alias("n")))
        .group_by([RoleUser::user_id]);
    assert_eq!(
        untyped.to_sql(Dialect::Postgres).unwrap(),
        r#"SELECT "role_user"."user_id", "note" AS "n" FROM "role_user" GROUP BY "role_user"."user_id""#
    );
}

// Live queries.

fn run<F: Future>(future: F) -> F::Output {
    karmaio::Runtime::new().expect("runtime").block_on(future)
}

/// The databases to run on: a SQLite file of the test's own, and the configured servers.
fn targets(test: &str) -> Vec<(&'static str, String)> {
    let path = std::env::temp_dir().join(format!("samavaya-{test}-{}.db", std::process::id()));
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
fn typed_tables_read_and_write() {
    for (kind, url) in targets("typed") {
        run(async {
            let name = format!("typed-{kind}");
            db::register(&name, AnyPool::connect(&url).await.unwrap());
            let result = db::using_connection(&name, scenario()).await;
            let _ = db::query!("DROP TABLE IF EXISTS role_user; DROP TABLE IF EXISTS tt_roles")
                .connection(&name)
                .unprepared()
                .await;
            db::unregister(&name).unwrap().close();
            if let Err(error) = result {
                panic!("{kind}: {error}");
            }
        });
    }
}

async fn scenario() -> Result<()> {
    raw_sql(AssertSqlSafe(
        "DROP TABLE IF EXISTS role_user; DROP TABLE IF EXISTS tt_roles; \
         CREATE TABLE role_user (user_id BIGINT NOT NULL, role_id BIGINT NOT NULL, note VARCHAR(50)); \
         CREATE TABLE tt_roles (id BIGINT NOT NULL, title VARCHAR(50) NOT NULL, level BIGINT NOT NULL)",
    ))
    .execute(&db::default_connection()?)
    .await?;

    let pivot = || db::table(RoleUser::NAME);
    pivot()
        .insert([
            values! { user_id: 1, role_id: 10, note: "first" },
            values! { user_id: 1, role_id: 20, note: None::<String> },
            values! { user_id: 2, role_id: 10, note: None::<String> },
            values! { user_id: 3, role_id: 30, note: "third" },
        ])
        .await?;
    db::table(Role::NAME)
        .insert([
            values! { id: 10, title: "admin", level: 9 },
            values! { id: 20, title: "editor", level: 5 },
            values! { id: 30, title: "viewer", level: 300 },
        ])
        .await?;

    // Rows decode into the struct.
    let rows = RoleUser::query()
        .order_by(RoleUser::role_id)
        .order_by(RoleUser::user_id)
        .get()
        .await?;
    assert_eq!(rows.len(), 4);
    assert_eq!(
        rows[0],
        RoleUser {
            user_id: 1,
            role_id: 10,
            note: Some("first".into())
        }
    );
    let first = RoleUser::query().filter(RoleUser::user_id.eq(2)).first().await?;
    assert_eq!(first.map(|r| r.role_id), Some(10));
    let sole = RoleUser::query().filter(RoleUser::note.eq("third")).sole().await?;
    assert_eq!(sole.user_id, 3);
    assert!(matches!(RoleUser::query().sole().await, Err(Error::MultipleRows)));

    // Typed values: pluck, value and aggregates take their type from the column.
    let roles = RoleUser::query()
        .filter(RoleUser::user_id.eq(1))
        .order_by(RoleUser::role_id)
        .pluck(RoleUser::role_id)
        .await?;
    assert_eq!(roles, [10, 20]);
    let note = RoleUser::query()
        .filter(RoleUser::user_id.eq(2))
        .value(RoleUser::note)
        .await?;
    assert_eq!(note, Some(None));
    assert_eq!(RoleUser::query().sum(RoleUser::role_id).await?, Some(70));
    assert_eq!(RoleUser::query().max(RoleUser::user_id).await?, Some(3));

    // Typed projections, joins and subqueries.
    let pairs = RoleUser::query()
        .filter(RoleUser::note.is_not_null())
        .order_by(RoleUser::user_id)
        .select((RoleUser::user_id, RoleUser::note))
        .get()
        .await?;
    assert_eq!(pairs, [(1, Some("first".to_owned())), (3, Some("third".to_owned()))]);

    let titled = RoleUser::query()
        .join(Role::NAME, RoleUser::role_id.eq(Role::id))
        .filter(Role::name.eq("editor"))
        .select((RoleUser::user_id, Role::name))
        .get()
        .await?;
    assert_eq!(titled, [(1, "editor".to_owned())]);

    let senior = Role::query().filter(Role::level.ge(5)).select(Role::id);
    let users = RoleUser::query()
        .filter(RoleUser::role_id.is_in(senior))
        .order_by(RoleUser::user_id)
        .pluck(RoleUser::user_id)
        .await?;
    assert_eq!(users, [1, 1, 2, 3]);

    // `try_from` rejects a value that doesn't fit, naming the column.
    let error = Role::query().filter(Role::id.eq(30)).sole().await.unwrap_err();
    assert!(error.to_string().contains("level"), "{error}");
    let roles = Role::query()
        .filter(Role::level.lt(100))
        .order_by(Role::id)
        .get()
        .await?;
    assert_eq!(roles.iter().map(|r| r.level).collect::<Vec<_>>(), [9, 5]);

    // Streams.
    let streamed: Vec<RoleUser> = RoleUser::query()
        .order_by(RoleUser::user_id)
        .cursor()
        .try_collect()
        .await?;
    assert_eq!(streamed.len(), 4);
    let pages: Vec<Vec<RoleUser>> = RoleUser::query()
        .order_by(RoleUser::user_id)
        .order_by(RoleUser::role_id)
        .chunk(3)
        .try_collect()
        .await?;
    assert_eq!(pages.iter().map(Vec::len).collect::<Vec<_>>(), [3, 1]);
    let by_role: Vec<Vec<Role>> = Role::query()
        .filter(Role::level.lt(100))
        .chunk_by_id(1, Role::id)
        .try_collect()
        .await?;
    assert_eq!(by_role.iter().map(|p| p[0].id).collect::<Vec<_>>(), [10, 20]);
    let down: Vec<Vec<Role>> = Role::query()
        .filter(Role::level.lt(100))
        .chunk_by_id_desc(1, Role::id)
        .try_collect()
        .await?;
    assert_eq!(down.iter().map(|p| p[0].id).collect::<Vec<_>>(), [20, 10]);
    let lazy: Vec<Role> = Role::query()
        .filter(Role::level.lt(100))
        .lazy_by_id(1, Role::id)
        .try_collect()
        .await?;
    assert_eq!(lazy.iter().map(|r| r.id).collect::<Vec<_>>(), [10, 20]);
    let lazy: Vec<Role> = Role::query()
        .filter(Role::level.lt(100))
        .lazy_by_id_desc(5, Role::id)
        .try_collect()
        .await?;
    assert_eq!(lazy.iter().map(|r| r.id).collect::<Vec<_>>(), [20, 10]);

    // Writes through the typed query, and narrowing.
    RoleUser::query().filter(RoleUser::user_id.eq(3)).delete().await?;
    assert_eq!(RoleUser::query().count().await?, 3);
    let narrowed = match db::default_connection()?.kind() {
        samavaya::driver::any::AnyKind::Postgres => RoleUser::query()
            .narrow::<samavaya::driver::postgres::Postgres>()
            .get()
            .await?
            .len(),
        samavaya::driver::any::AnyKind::MySql => RoleUser::query()
            .narrow::<samavaya::driver::mysql::MySql>()
            .get()
            .await?
            .len(),
        _ => RoleUser::query()
            .narrow::<samavaya::driver::sqlite::Sqlite>()
            .get()
            .await?
            .len(),
    };
    assert_eq!(narrowed, 3);
    Ok(())
}

// Typed expressions.

#[cfg(feature = "jiff")]
#[derive(Debug, Clone, PartialEq, Table)]
#[samavaya(table = "tt_events")]
struct Event {
    id: i64,
    user_id: i64,
    votes: i32,
    score: f32,
    title: String,
    subtitle: Option<String>,
    at: samavaya::driver::types::jiff::civil::DateTime,
}

#[cfg(feature = "jiff")]
#[test]
fn typed_expressions_read_alike_on_every_backend() {
    for (kind, url) in targets("typed-expr") {
        run(async {
            let name = format!("typed-expr-{kind}");
            db::register(&name, AnyPool::connect(&url).await.unwrap());
            let result = db::using_connection(&name, expressions()).await;
            let _ = db::query!("DROP TABLE IF EXISTS tt_events")
                .connection(&name)
                .unprepared()
                .await;
            db::unregister(&name).unwrap().close();
            if let Err(error) = result {
                panic!("{kind}: {error}");
            }
        });
    }
}

#[cfg(feature = "jiff")]
async fn expressions() -> Result<()> {
    use samavaya::driver::types::jiff::civil::{date, time};

    let conn = db::default_connection()?;
    let (score, at) = match conn.kind() {
        samavaya::driver::any::AnyKind::Postgres => ("REAL", "TIMESTAMP"),
        samavaya::driver::any::AnyKind::MySql => ("FLOAT", "DATETIME(6)"),
        _ => ("REAL", "TEXT"),
    };
    raw_sql(AssertSqlSafe(format!(
        "DROP TABLE IF EXISTS tt_events; \
         CREATE TABLE tt_events (id BIGINT NOT NULL, user_id BIGINT NOT NULL, votes INTEGER NOT NULL, \
         score {score} NOT NULL, title VARCHAR(50) NOT NULL, subtitle VARCHAR(50), at {at} NOT NULL)"
    )))
    .execute(&conn)
    .await?;

    let day = |d, h| date(2026, 3, d).at(h, 30, 0, 0);
    let rows = [
        (1, 1, 7, 1.5, "Alpha", Some("one"), day(1, 9)),
        (2, 1, 2_000_000_000, 2.0, "Beta", None, day(2, 10)),
        (3, 2, 2_000_000_000, 0.25, "Gamma", Some("three"), day(15, 23)),
    ];
    for (id, user_id, votes, score, title, subtitle, at) in rows {
        db::table(Event::NAME)
            .insert(values! { id: id as i64, user_id: user_id as i64, votes: votes, score: score as f32, title: title, subtitle: subtitle.map(str::to_owned), at: at })
            .await?;
    }

    // Aggregates widen: two `i32`s past `i32::MAX` sum into an `i64`.
    let totals = Event::query()
        .select((
            Event::user_id,
            Event::id.count(),
            Event::votes.sum(),
            Event::votes.avg(),
            Event::votes.max(),
        ))
        .group_by([Event::user_id])
        .having(Event::id.count().ge(1))
        .order_by(Event::user_id)
        .get()
        .await?;
    assert_eq!(
        totals,
        [
            (1, 2, Some(2_000_000_007), Some(1_000_000_003.5), Some(2_000_000_000)),
            (2, 1, Some(2_000_000_000), Some(2_000_000_000.0), Some(2_000_000_000)),
        ]
    );
    assert_eq!(
        Event::query().filter(Event::id.gt(9)).value(Event::votes.sum()).await?,
        Some(None)
    );
    assert_eq!(Event::query().value(Event::score.sum()).await?, Some(Some(3.75)));
    // The builder's `sum` widens a typed column the same way, while a name sums into the type
    // it is given, narrower if asked.
    let total: Option<i64> = Event::query().sum(Event::votes).await?;
    assert_eq!(total, Some(4_000_000_007));
    let score: Option<f64> = Event::query().sum(Event::score).await?;
    assert_eq!(score, Some(3.75));
    assert_eq!(Event::query().sum(Event::votes.add(1)).await?, Some(4_000_000_010));
    assert_eq!(
        Event::query().filter(Event::id.eq(1)).sum::<i32>("votes").await?,
        Some(7)
    );
    assert_eq!(Event::query().filter(Event::id.gt(9)).sum(Event::votes).await?, None);
    assert_eq!(Event::query().value(Event::subtitle.count()).await?, Some(2));
    assert_eq!(Event::query().value(Event::user_id.count_distinct()).await?, Some(2));

    // Arithmetic keeps the column's type, and integers divide to integers everywhere.
    let math = Event::query()
        .filter(Event::id.eq(1))
        .select((
            Event::votes.add(3) * 2,
            Event::votes.div(2),
            Event::votes.rem(4),
            Event::score.mul(2.0),
        ))
        .sole()
        .await?;
    assert_eq!(math, (20, 3, 3, 3.0));
    let even = Event::query()
        .filter(Event::votes.rem(2).eq(0))
        .order_by(Event::id)
        .pluck(Event::id)
        .await?;
    assert_eq!(even, [2, 3]);

    // Date parts.
    let parts = Event::query()
        .filter(Event::id.eq(3))
        .select((
            Event::at.year(),
            Event::at.month(),
            Event::at.day(),
            Event::at.date(),
            Event::at.time(),
        ))
        .sole()
        .await?;
    assert_eq!(parts, (2026, 3, 15, date(2026, 3, 15), time(23, 30, 0, 0)));
    let early = Event::query()
        .filter(Event::at.day().lt(10))
        .order_by(Event::at.day().desc())
        .pluck(Event::id)
        .await?;
    assert_eq!(early, [2, 1]);

    // Text and `NULL`s.
    let text = Event::query()
        .order_by(Event::id)
        .select((
            Event::title.lower(),
            Event::title.length(),
            Event::subtitle.or(Event::title),
            Event::subtitle.upper(),
        ))
        .get()
        .await?;
    assert_eq!(
        text,
        [
            ("alpha".to_owned(), 5, "one".to_owned(), Some("ONE".to_owned())),
            ("beta".to_owned(), 4, "Beta".to_owned(), None),
            ("gamma".to_owned(), 5, "three".to_owned(), Some("THREE".to_owned())),
        ]
    );
    assert_eq!(
        Event::query()
            .filter(Event::title.upper().starts_with("g"))
            .pluck(Event::id)
            .await?,
        [3]
    );
    Ok(())
}

// Comparisons with the current time.

#[cfg(feature = "jiff")]
#[derive(Debug, Clone, PartialEq, Table)]
#[samavaya(table = "tt_deadlines")]
struct Deadline {
    id: i64,
    due: samavaya::driver::types::jiff::civil::DateTime,
    stamp: Option<samavaya::driver::types::jiff::Timestamp>,
}

#[cfg(feature = "jiff")]
#[test]
fn date_conditions_compare_with_the_current_time() {
    for (kind, url) in targets("typed-now") {
        run(async {
            let name = format!("typed-now-{kind}");
            db::register(&name, AnyPool::connect(&url).await.unwrap());
            let result = db::using_connection(&name, deadlines()).await;
            let _ = db::query!("DROP TABLE IF EXISTS tt_deadlines")
                .connection(&name)
                .unprepared()
                .await;
            db::unregister(&name).unwrap().close();
            if let Err(error) = result {
                panic!("{kind}: {error}");
            }
        });
    }
}

#[cfg(feature = "jiff")]
async fn deadlines() -> Result<()> {
    use samavaya::driver::types::jiff::{SignedDuration, Timestamp, tz::Offset};

    let conn = db::default_connection()?;
    let (due, stamp) = match conn.kind() {
        samavaya::driver::any::AnyKind::Postgres => ("TIMESTAMP", "TIMESTAMPTZ"),
        samavaya::driver::any::AnyKind::MySql => ("DATETIME(6)", "DATETIME(6)"),
        _ => ("TEXT", "TEXT"),
    };
    raw_sql(AssertSqlSafe(format!(
        "DROP TABLE IF EXISTS tt_deadlines; \
         CREATE TABLE tt_deadlines (id BIGINT NOT NULL, due {due} NOT NULL, stamp {stamp})"
    )))
    .execute(&conn)
    .await?;

    // Two days ago, a second ago, now (today, and past by the time it is read), and in two days.
    let now = Timestamp::now();
    let days = |n: i64| SignedDuration::from_hours(24 * n);
    let stamps = [
        (1, now - days(2)),
        (2, now - SignedDuration::from_secs(1)),
        (3, now),
        (4, now + days(2)),
    ];
    for (id, at) in stamps {
        let due = Offset::UTC.to_datetime(at);
        let stamp = (id != 2).then_some(at);
        db::table(Deadline::NAME)
            .insert(values! { id: id as i64, due: due, stamp: stamp })
            .await?;
    }

    let ids = async |query: db::Builder<Deadline>| query.order_by(Deadline::id).pluck(Deadline::id).await;
    let q = Deadline::query;
    assert_eq!(ids(q().filter(Deadline::due.is_past())).await?, [1, 2, 3]);
    assert_eq!(ids(q().filter(Deadline::due.is_future())).await?, [4]);
    assert_eq!(ids(q().filter(!Deadline::due.is_future())).await?, [1, 2, 3]);
    assert_eq!(ids(q().filter(Deadline::stamp.is_past())).await?, [1, 3]);
    assert_eq!(ids(q().filter(Deadline::stamp.is_future())).await?, [4]);
    // A `NULL` matches neither a condition nor its negation.
    assert_eq!(ids(q().filter(!Deadline::stamp.is_past())).await?, [4]);
    assert_eq!(ids(q().filter(Deadline::due.is_before_today())).await?, [1]);
    assert_eq!(ids(q().filter(Deadline::due.is_after_today())).await?, [4]);
    assert_eq!(ids(q().filter(Deadline::stamp.is_after_today())).await?, [4]);

    // Today in UTC, unless the clock passed midnight since `now`.
    let today = Offset::UTC.to_datetime(now).date() == Offset::UTC.to_datetime(Timestamp::now()).date();
    if today {
        let on_today = ids(q().filter(Deadline::due.is_today())).await?;
        assert!(on_today.contains(&3) && !on_today.contains(&1) && !on_today.contains(&4));
        assert!(ids(q().filter(Deadline::stamp.is_today())).await?.contains(&3));
    }

    // Untyped expressions compare with a `Timestamp`.
    assert_eq!(ids(q().filter(col("stamp").is_past())).await?, [1, 3]);

    // Typed `eq_if_some` and `in_order_of` on the same table.
    assert_eq!(
        ids(q().filter(Deadline::id.eq_if_some(None::<i64>))).await?,
        [1, 2, 3, 4]
    );
    assert_eq!(ids(q().filter(Deadline::id.eq_if_some(Some(2)))).await?, [2]);
    let ordered = q().in_order_of(Deadline::id, [3, 1]).pluck(Deadline::id).await?;
    assert_eq!(ordered[..2], [3, 1]);
    Ok(())
}
