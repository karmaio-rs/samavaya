//! Typed join rows: `joined!` values, required columns, timestamps, and `joined()` queries.
//!
//! One scenario runs against SQLite, and against Postgres and MySQL (or MariaDB) when
//! `SAMAVAYA_POSTGRES_URL` and `SAMAVAYA_MYSQL_URL` are set.

#![cfg(all(feature = "postgres", feature = "mysql", feature = "_sqlite", feature = "jiff"))]

use samavaya::db::{self, Table};
use samavaya::driver::any::{AnyKind, AnyPool};
use samavaya::driver::types::jiff::{SignedDuration, Timestamp};
use samavaya::model::{BelongsToMany, Fill, JoinValues, Load, Relation, create, joined, model};
use samavaya::{Error, Result};

#[model(table = "jr_users")]
pub struct User {
    pub id: i64,
    pub name: String,

    #[samavaya(table = "jr_role_user")]
    pub roles: BelongsToMany<Role, Membership>,
}

#[model(table = "jr_roles")]
pub struct Role {
    pub id: i64,
    pub name: String,

    #[samavaya(table = "jr_role_user")]
    pub users: BelongsToMany<User, Membership>,
}

/// A user's role: its level, when it expires, and when it was granted and changed.
#[derive(Table, Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[samavaya(table = "jr_role_user")]
pub struct Membership {
    pub user_id: i64,
    pub role_id: i64,
    pub level: String,
    pub expires_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// The join-row columns a form may write.
#[derive(Fill)]
#[samavaya(joins = Membership)]
pub struct Grant {
    pub level: String,
    // A plain value for a nullable column.
    #[samavaya(rename = "expires_at")]
    pub until: Timestamp,
    #[samavaya(skip)]
    pub role_id: i64,
}

/// An edit of a join row that sends only what changed.
#[derive(Fill)]
#[samavaya(joins = Membership)]
pub struct EditGrant {
    #[samavaya(sometimes)]
    pub level: Option<String>,
    #[samavaya(sometimes)]
    pub expires_at: Option<Option<Timestamp>>,
}

/// A fill struct for a join row works with every backend, not only `Any`.
#[allow(dead_code, reason = "checks that it compiles")]
fn fills_static_backends(grant: Grant) -> JoinValues<Membership, samavaya::driver::postgres::Postgres> {
    joined!(Membership { ..grant })
}

fn run<F: Future>(future: F) -> F::Output {
    karmaio::Runtime::new().expect("runtime").block_on(future)
}

fn targets() -> Vec<(&'static str, String)> {
    let path = std::env::temp_dir().join(format!("samavaya-join-rows-{}.db", std::process::id()));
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

const DROP: &str = "DROP TABLE IF EXISTS jr_users; DROP TABLE IF EXISTS jr_roles; DROP TABLE IF EXISTS jr_role_user";

#[test]
fn join_rows_are_typed_checked_and_stamped() {
    for (kind, url) in targets() {
        run(async {
            let name = format!("join-rows-{kind}");
            db::register(&name, AnyPool::connect(&url).await.unwrap());
            let result = db::using_connection(&name, scenario()).await;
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

async fn scenario() -> Result<()> {
    let (id, time) = match db::default_connection()?.kind() {
        AnyKind::Postgres => ("BIGSERIAL PRIMARY KEY", "TIMESTAMPTZ"),
        AnyKind::MySql => ("BIGINT AUTO_INCREMENT PRIMARY KEY", "DATETIME(6)"),
        _ => ("INTEGER PRIMARY KEY AUTOINCREMENT", "TEXT"),
    };
    samavaya::driver::raw_sql(samavaya::driver::AssertSqlSafe(format!(
        "{DROP}; \
         CREATE TABLE jr_users (id {id}, name VARCHAR(50) NOT NULL); \
         CREATE TABLE jr_roles (id {id}, name VARCHAR(50) NOT NULL); \
         CREATE TABLE jr_role_user (user_id BIGINT NOT NULL, role_id BIGINT NOT NULL, level VARCHAR(20) NOT NULL, \
         expires_at {time}, created_at {time} NOT NULL, updated_at {time} NOT NULL)"
    )))
    .execute(&db::default_connection()?)
    .await?;

    let user = create!(User { name: "Ada" }).await?;
    let admin = create!(Role { name: "admin" }).await?;
    let editor = create!(Role { name: "editor" }).await?;
    let viewer = create!(Role { name: "viewer" }).await?;

    // Typed values, and the timestamps set to one instant.
    let before = Timestamp::now() - SignedDuration::from_secs(1);
    user.roles()
        .attach((&admin, joined!(Membership { level: "owner" })))
        .await?;

    // A required column left out fails before any query runs.
    let error = user.roles().attach([&editor, &viewer]).await.unwrap_err();
    assert!(
        matches!(&error, Error::MissingColumns { model: "jr_role_user", fields } if fields == &["level"]),
        "{error}"
    );
    assert_eq!(user.roles().count().await?, 1);

    let level = String::from("viewer");
    let expires = Timestamp::now() + SignedDuration::from_hours(7 * 24);
    user.roles()
        .attach([
            (
                &editor,
                joined!(Membership {
                    level: "member",
                    expires_at: expires
                }),
            ),
            (&viewer, joined!(Membership { level })),
        ])
        .await?;

    let mut user = user;
    user.load(User::roles.query(|roles| roles.order_by(Role::id))).await?;
    let rows: Vec<&Membership> = user.roles.iter().map(|role| &role.join).collect();
    assert_eq!(
        rows.iter().map(|row| row.level.as_str()).collect::<Vec<_>>(),
        ["owner", "member", "viewer"]
    );
    assert!(
        rows.iter()
            .all(|row| row.created_at == row.updated_at && row.created_at > before)
    );
    assert_eq!(rows[1].expires_at.map(|at| at.as_second()), Some(expires.as_second()));
    assert_eq!(rows[2].expires_at, None);
    let granted = rows[0].created_at;

    // Updates set `updated_at`, unless the values do.
    std::thread::sleep(std::time::Duration::from_millis(5));
    assert_eq!(
        user.roles()
            .update_join_row(&admin, joined!(Membership { level: "admin" }))
            .await?,
        1
    );
    let changes = user
        .roles()
        .sync([
            (admin.id, joined!(Membership { expires_at: None })),
            (
                editor.id,
                joined!(Membership {
                    level: "lead",
                    updated_at: granted
                }),
            ),
        ])
        .await?;
    assert_eq!(
        (changes.attached, changes.detached, changes.updated),
        (vec![], vec![viewer.id], vec![admin.id, editor.id])
    );
    user.load(User::roles.query(|roles| roles.order_by(Role::id))).await?;
    let admin_row = &user.roles[0].join;
    assert_eq!(admin_row.level, "admin");
    assert!(admin_row.updated_at > admin_row.created_at);
    assert_eq!(admin_row.created_at, granted);
    assert_eq!(
        (user.roles[1].join.level.as_str(), user.roles[1].join.updated_at),
        ("lead", granted)
    );

    // `joined()` reads models with their join rows, filtered, ordered and paged.
    let page = user
        .roles()
        .joined()
        .order_by(Membership::level.desc())
        .paginate(1)
        .page(2)
        .await?;
    assert_eq!((page.total(), page.items()[0].name.as_str()), (2, "admin"));
    let lead = user
        .roles()
        .joined()
        .filter(Membership::level.eq("lead"))
        .first()
        .await?
        .expect("a lead role");
    assert_eq!((lead.name.as_str(), lead.join.role_id), ("editor", editor.id));
    let found = user.roles().joined().find(editor.id).await?.expect("the editor role");
    assert_eq!((found.name.as_str(), found.join.level.as_str()), ("editor", "lead"));
    assert!(user.roles().joined().find(-1).await?.is_none());
    assert_eq!(user.roles().get().await?.len(), 2);

    // Fill structs set the columns they list; the ones named before `..` win.
    let grant = Grant {
        level: "auditor".into(),
        until: expires,
        role_id: viewer.id,
    };
    user.roles()
        .attach((grant.role_id, joined!(Membership { ..&grant })))
        .await?;
    let audit = user
        .roles()
        .joined()
        .find(viewer.id)
        .await?
        .expect("the viewer role")
        .join;
    assert_eq!(
        (audit.level.as_str(), audit.expires_at.map(|at| at.as_second())),
        ("auditor", Some(expires.as_second()))
    );
    user.roles()
        .update_join_row(
            &viewer,
            joined!(Membership {
                expires_at: None,
                ..grant
            }),
        )
        .await?;
    // Values can also be built in steps, starting from none.
    let mut values = joined!(Membership {});
    if audit.level == "auditor" {
        values = values.set(Membership::level, "first").set(Membership::level, "stepped");
    }
    let stepped = user
        .roles()
        .joined()
        .find(viewer.id)
        .await?
        .expect("the viewer role")
        .join;
    assert_eq!((stepped.level.as_str(), stepped.expires_at), ("auditor", None));
    user.roles().update_join_row(&viewer, values).await?;
    let stepped = user
        .roles()
        .joined()
        .find(viewer.id)
        .await?
        .expect("the viewer role")
        .join;
    assert_eq!((stepped.level.as_str(), stepped.expires_at), ("stepped", None));
    let edit = EditGrant {
        level: None,
        expires_at: Some(Some(expires)),
    };
    user.roles()
        .update_join_row(&viewer, joined!(Membership { ..&edit }))
        .await?;
    let edited = user
        .roles()
        .joined()
        .find(viewer.id)
        .await?
        .expect("the viewer role")
        .join;
    assert_eq!((edited.level.as_str(), edited.expires_at.is_some()), ("stepped", true));
    user.roles().detach(&viewer).await?;

    // The inverse relation reads and writes the same rows.
    let mut admin = admin;
    admin.load(Role::users).await?;
    assert_eq!(admin.users[0].join.level, "admin");
    Ok(())
}
