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

fn targets() -> Vec<(&'static str, String)> {
    let path = std::env::temp_dir().join(format!("samavaya-typed-{}.db", std::process::id()));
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
    for (kind, url) in targets() {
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
