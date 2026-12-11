//! Field types that act as casts: enum columns, structs stored as JSON, embedded values,
//! encrypted values and password hashes.
//!
//! One scenario runs against SQLite, and against Postgres and MySQL (or MariaDB) when
//! `SAMAVAYA_POSTGRES_URL` and `SAMAVAYA_MYSQL_URL` are set.

#![cfg(all(feature = "postgres", feature = "mysql", feature = "_sqlite", feature = "json"))]

use samavaya::Result;
use samavaya::db;
use samavaya::driver::any::{AnyKind, AnyPool};
use samavaya::model::{Enum, create, model, update};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Enum)]
#[serde(rename_all = "snake_case")]
pub enum Plan {
    Free,
    ProMonthly,
    #[serde(rename = "team", alias = "business")]
    Team,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Enum)]
pub enum Priority {
    Low,
    High,
}

#[model(table = "col_customers")]
pub struct Customer {
    pub id: i64,
    pub name: String,
    pub plan: Plan,
    pub priority: Option<Priority>,
}

/// A struct stored as JSON.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, db::Json)]
pub struct Preferences {
    pub theme: String,
    pub notifications: Notifications,
    pub languages: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Notifications {
    pub email: bool,
    pub digest: String,
}

#[model(table = "col_users")]
pub struct User {
    pub id: i64,
    pub name: String,
    pub preferences: Preferences,
    pub settings: Option<Preferences>,
    pub tags: db::Json<Vec<String>>,
}

#[test]
fn enums_are_named_as_serde_names_them() {
    assert_eq!(Plan::NAMES, ["free", "pro_monthly", "team"]);
    assert_eq!(Plan::ProMonthly.name(), "pro_monthly");
    assert_eq!(Plan::from_name("business"), Some(Plan::Team));
    assert_eq!(Plan::from_name("Team"), None);
    assert_eq!(Priority::NAMES, ["Low", "High"]);
}

fn run<F: Future>(future: F) -> F::Output {
    karmaio::Runtime::new().expect("runtime").block_on(future)
}

fn targets() -> Vec<(&'static str, String)> {
    let path = std::env::temp_dir().join(format!("samavaya-columns-{}.db", std::process::id()));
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

const DROP: &str = "DROP TABLE IF EXISTS col_customers; DROP TABLE IF EXISTS col_users";

async fn create_tables() -> Result<()> {
    let (id, text, json) = match db::default_connection()?.kind() {
        AnyKind::Postgres => ("BIGSERIAL PRIMARY KEY", "TEXT", "JSONB"),
        AnyKind::MySql => ("BIGINT AUTO_INCREMENT PRIMARY KEY", "VARCHAR(100)", "JSON"),
        _ => ("INTEGER PRIMARY KEY AUTOINCREMENT", "TEXT", "TEXT"),
    };
    let sql = format!(
        "{DROP}; \
         CREATE TABLE col_customers (id {id}, name {text} NOT NULL, plan {text} NOT NULL, priority {text}); \
         CREATE TABLE col_users (id {id}, name {text} NOT NULL, preferences {json} NOT NULL, settings {json}, \
         tags {json} NOT NULL)"
    );
    samavaya::driver::raw_sql(samavaya::driver::AssertSqlSafe(sql))
        .execute(&db::default_connection()?)
        .await?;
    Ok(())
}

#[test]
fn field_types_read_write_and_filter() {
    for (kind, url) in targets() {
        run(async {
            let name = format!("columns-{kind}");
            db::register(&name, AnyPool::connect(&url).await.unwrap());
            let result = db::using_connection(&name, async {
                create_tables().await?;
                enums().await?;
                json().await
            })
            .await;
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

async fn enums() -> Result<()> {
    let mut ada = create!(Customer {
        name: "Ada",
        plan: Plan::ProMonthly,
        priority: Priority::High
    })
    .await?;
    create!(Customer {
        name: "Bob",
        plan: Plan::Free
    })
    .await?;

    // Stored under the serde name, and read back.
    let stored: Vec<String> = db::table("col_customers").order_by("id").pluck("plan").await?;
    assert_eq!(stored, ["pro_monthly", "free"]);
    assert_eq!(
        Customer::find(ada.id).await?.map(|c| (c.plan, c.priority)),
        Some((Plan::ProMonthly, Some(Priority::High)))
    );

    // Filtered on, compared in lists, and written.
    let pro = Customer::query()
        .filter(Customer::plan.eq(Plan::ProMonthly))
        .pluck(Customer::name)
        .await?;
    assert_eq!(pro, ["Ada"]);
    let paying = Customer::query()
        .filter(Customer::plan.is_in([Plan::ProMonthly, Plan::Team]))
        .count()
        .await?;
    assert_eq!(paying, 1);
    assert_eq!(
        Customer::query()
            .filter(Customer::priority.is_null())
            .pluck(Customer::name)
            .await?,
        ["Bob"]
    );
    update!(ada { plan: Plan::Team }).await?;
    assert_eq!(Customer::find(ada.id).await?.map(|c| c.plan), Some(Plan::Team));

    // An alias is read too; an unknown name fails to decode.
    db::table("col_customers")
        .filter(db::col("name").eq("Bob"))
        .update(db::values! { plan: "business" })
        .await?;
    assert_eq!(
        Customer::first_where(Customer::name.eq("Bob")).await?.map(|c| c.plan),
        Some(Plan::Team)
    );
    db::table("col_customers")
        .filter(db::col("name").eq("Bob"))
        .update(db::values! { plan: "gold" })
        .await?;
    let error = Customer::first_where(Customer::name.eq("Bob")).await.unwrap_err();
    assert!(error.to_string().contains("`gold` is not a `Plan`"), "{error}");
    Ok(())
}

async fn names(query: db::Builder<User>) -> Result<Vec<String>> {
    query.order_by(User::id).pluck(User::name).await
}

async fn json() -> Result<()> {
    let preferences = |theme: &str, email: bool| Preferences {
        theme: theme.to_owned(),
        notifications: Notifications {
            email,
            digest: if email { "daily" } else { "weekly" }.to_owned(),
        },
        languages: vec!["en".to_owned(), "fr".to_owned()],
    };
    let dark = preferences("dark", true);
    let mut ada = create!(User {
        name: "Ada",
        preferences: dark.clone(),
        tags: db::Json(vec!["admin".to_owned()])
    })
    .await?;
    let light = preferences("light", false);
    create!(User {
        name: "Bob",
        preferences: light,
        settings: preferences("dark", false),
        tags: db::Json(Vec::new())
    })
    .await?;

    // Read back as the struct.
    let found = User::find(ada.id).await?.expect("ada");
    assert_eq!(found.preferences, dark);
    assert_eq!(found.settings, None);

    // Filtered by path: keys, nested keys and array indexes, as text or as JSON.
    assert_eq!(
        names(User::query().filter(User::preferences.path("theme").eq("dark"))).await?,
        ["Ada"]
    );
    assert_eq!(
        names(User::query().filter(User::preferences.path("notifications->digest").eq("weekly"))).await?,
        ["Bob"]
    );
    assert_eq!(
        names(User::query().filter(User::preferences.path("languages[1]").eq("fr"))).await?,
        ["Ada", "Bob"]
    );
    assert_eq!(
        names(User::query().filter(User::settings.path("theme").eq("dark"))).await?,
        ["Bob"]
    );
    assert_eq!(
        names(User::query().filter(User::preferences.json_has("notifications->email"))).await?,
        ["Ada", "Bob"]
    );
    // SQLite has no JSON containment.
    if db::default_connection()?.kind() != AnyKind::Sqlite {
        assert_eq!(
            names(User::query().filter(User::tags.json_contains(serde_json::json!(["admin"])))).await?,
            ["Ada"]
        );
    }
    assert_eq!(
        User::query()
            .filter(User::tags.json_length().eq(0))
            .pluck(User::name)
            .await?,
        ["Bob"]
    );

    // Written whole by `update!`.
    let mut changed = ada.preferences.clone();
    changed.theme = "solarized".to_owned();
    update!(ada {
        preferences: changed.clone()
    })
    .await?;
    assert_eq!(User::find(ada.id).await?.map(|u| u.preferences), Some(changed));
    Ok(())
}
