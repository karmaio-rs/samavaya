//! Field types that act as casts: enum columns, structs stored as JSON, embedded values,
//! encrypted values and password hashes.
//!
//! One scenario runs against SQLite, and against Postgres and MySQL (or MariaDB) when
//! `SAMAVAYA_POSTGRES_URL` and `SAMAVAYA_MYSQL_URL` are set.

#![cfg(all(feature = "postgres", feature = "mysql", feature = "_sqlite"))]

use samavaya::Result;
use samavaya::db;
use samavaya::driver::any::{AnyKind, AnyPool};
use samavaya::model::{Enum, create, model, update};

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

const DROP: &str = "DROP TABLE IF EXISTS col_customers";

async fn create_tables() -> Result<()> {
    let (id, text) = match db::default_connection()?.kind() {
        AnyKind::Postgres => ("BIGSERIAL PRIMARY KEY", "TEXT"),
        AnyKind::MySql => ("BIGINT AUTO_INCREMENT PRIMARY KEY", "VARCHAR(100)"),
        _ => ("INTEGER PRIMARY KEY AUTOINCREMENT", "TEXT"),
    };
    let sql = format!(
        "{DROP}; \
         CREATE TABLE col_customers (id {id}, name {text} NOT NULL, plan {text} NOT NULL, priority {text})"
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
                enums().await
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
