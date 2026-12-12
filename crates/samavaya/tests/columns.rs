//! Field types that act as casts: enum columns, structs stored as JSON, embedded values,
//! encrypted values and password hashes.
//!
//! One scenario runs against SQLite, and against Postgres and MySQL (or MariaDB) when
//! `SAMAVAYA_POSTGRES_URL` and `SAMAVAYA_MYSQL_URL` are set.

#![cfg(all(feature = "postgres", feature = "mysql", feature = "_sqlite", feature = "json"))]

use samavaya::Result;
use samavaya::db;
use samavaya::driver::any::{AnyKind, AnyPool};
use samavaya::model::{Enum, HasMany, HasOne, create, model, update};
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

    pub orders: HasMany<Order>,
    #[samavaya(latest_of_many)]
    pub latest_order: HasOne<Option<Order>>,
}

/// A value stored across two columns.
#[derive(Clone, Debug, PartialEq, db::Embed)]
pub struct Money {
    pub amount: i64,
    pub currency: String,
}

fn usd(amount: i64) -> Money {
    Money {
        amount,
        currency: "USD".to_owned(),
    }
}

#[derive(Clone, Debug, PartialEq, db::Embed)]
pub struct Address {
    pub city: String,
    #[samavaya(rename = "postcode")]
    pub zip: Option<String>,
}

#[model(table = "col_orders")]
pub struct Order {
    pub id: i64,
    pub customer_id: i64,
    #[samavaya(embed)]
    pub total: Money,
    #[samavaya(embed = "refunded")]
    pub refund: Money,
    #[samavaya(embed = "")]
    pub address: Address,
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

/// Secrets: a password hash and encrypted values.
#[cfg(all(feature = "crypt", feature = "hash"))]
#[model(table = "col_accounts")]
pub struct Account {
    pub id: i64,
    pub email: String,
    pub password: samavaya::hash::PasswordHash,
    pub token: Option<samavaya::crypt::Encrypted<String>>,
    pub backup_codes: samavaya::crypt::Encrypted<Vec<String>>,
}

#[test]
fn embedded_fields_are_columns() {
    use samavaya::model::Model;

    assert_eq!(
        Order::__COLUMNS,
        [
            "id",
            "customer_id",
            "total_amount",
            "total_currency",
            "refunded_amount",
            "refunded_currency",
            "city",
            "postcode"
        ]
    );
    assert_eq!(
        (Order::total.amount.name(), Order::refund.currency.name()),
        ("total_amount", "refunded_currency")
    );
    assert_eq!(Order::address.zip.name(), "postcode");
    assert_eq!(
        Order::query()
            .filter(Order::total.eq(&usd(5)))
            .to_sql(samavaya::Dialect::Postgres)
            .unwrap(),
        r#"SELECT "col_orders".* FROM "col_orders" WHERE "col_orders"."total_amount" = $1 AND "col_orders"."total_currency" = $2"#
    );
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

const DROP: &str = "DROP TABLE IF EXISTS col_customers; DROP TABLE IF EXISTS col_users; DROP TABLE IF EXISTS col_orders; DROP TABLE IF EXISTS col_accounts";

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
         tags {json} NOT NULL); \
         CREATE TABLE col_orders (id {id}, customer_id BIGINT NOT NULL, total_amount BIGINT NOT NULL, \
         total_currency {text} NOT NULL, refunded_amount BIGINT NOT NULL, refunded_currency {text} NOT NULL, \
         city {text} NOT NULL, postcode {text}); \
         CREATE TABLE col_accounts (id {id}, email {text} NOT NULL, password {text} NOT NULL, token TEXT, \
         backup_codes TEXT NOT NULL)"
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
                json().await?;
                embedded().await?;
                #[cfg(all(feature = "crypt", feature = "hash"))]
                secrets().await?;
                Ok::<_, samavaya::Error>(())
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
        names(User::query().filter(User::preferences.json_has_key("notifications->email"))).await?,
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

async fn ids(query: db::Builder<Order>) -> Result<Vec<i64>> {
    query.order_by(Order::id).pluck(Order::id).await
}

async fn embedded() -> Result<()> {
    let ada = Customer::first_where(Customer::name.eq("Ada")).await?.expect("ada");
    let mut first = create!(Order {
        customer_id: ada.id,
        total: usd(1500),
        refund: usd(0),
        address: Address {
            city: "Paris".to_owned(),
            zip: Some("75001".to_owned()),
        }
    })
    .await?;
    let second = create!(Order {
        customer_id: ada.id,
        total: Money {
            amount: 200,
            currency: "EUR".to_owned(),
        },
        refund: usd(0),
        address: Address {
            city: "Lyon".to_owned(),
            zip: None,
        }
    })
    .await?;

    // Written to the prefixed columns, and read back.
    let orders = || db::table("col_orders").order_by("id");
    assert_eq!(orders().pluck::<i64>("total_amount").await?, [1500, 200]);
    assert_eq!(orders().pluck::<String>("total_currency").await?, ["USD", "EUR"]);
    assert_eq!(
        orders().pluck::<Option<String>>("postcode").await?,
        [Some("75001".to_owned()), None]
    );
    assert_eq!(Order::find(first.id).await?.as_ref(), Some(&first));

    // Filtered and plucked by sub-column, and compared whole.
    assert_eq!(
        ids(Order::query().filter(Order::total.amount.gt(1000))).await?,
        [first.id]
    );
    assert_eq!(
        Order::query().order_by(Order::id).pluck(Order::total.currency).await?,
        ["USD", "EUR"]
    );
    assert_eq!(
        ids(Order::query().filter(Order::total.eq(&second.total))).await?,
        [second.id]
    );
    assert_eq!(
        ids(Order::query().filter(Order::total.ne(&second.total))).await?,
        [first.id]
    );
    assert_eq!(
        ids(Order::query().filter(Order::address.city.eq("Lyon"))).await?,
        [second.id]
    );

    // `update!` writes only the sub-columns that changed.
    update!(first { refund: usd(500) }).await?;
    let found = Order::find(first.id).await?.expect("first");
    assert_eq!((found.refund.amount, found.total.amount), (500, 1500));

    // A query update spreads the value over its columns.
    update!(Order::query().filter(Order::id.eq(second.id)) { total: usd(250) }).await?;
    assert_eq!(Order::find(second.id).await?.map(|o| o.total), Some(usd(250)));

    // Loaded through relations: a batch query, and a join.
    let ada = Customer::query()
        .filter(Customer::id.eq(ada.id))
        .with((Customer::orders, Customer::latest_order))
        .first_or_fail()
        .await?;
    assert_eq!(ada.orders.len(), 2);
    assert_eq!(ada.latest_order.as_ref().map(|o| o.total.clone()), Some(usd(250)));
    assert_eq!(ada.latest_order.as_ref().map(|o| o.address.city.as_str()), Some("Lyon"));
    Ok(())
}

#[cfg(all(feature = "crypt", feature = "hash"))]
async fn secrets() -> Result<()> {
    use samavaya::crypt::{self, Key};
    use samavaya::hash;

    hash::set_rounds(4);
    let old = Key::generate();
    crypt::set_key(old.clone(), []);

    let account = create!(Account {
        email: "ada@example.com",
        password: hash::make("correct horse").await?,
        token: "t0k3n",
        backup_codes: vec!["1111".to_owned(), "2222".to_owned()]
    })
    .await?;

    // Stored encrypted, read decrypted.
    let stored: Vec<String> = db::table("col_accounts").pluck("token").await?;
    assert!(!stored[0].contains("t0k3n"));
    let mut found = Account::find(account.id).await?.expect("account");
    assert_eq!(found.token.as_deref().map(String::as_str), Some("t0k3n"));
    assert_eq!(*found.backup_codes, ["1111", "2222"]);
    assert_eq!(Account::query().filter(Account::token.is_null()).count().await?, 0);

    // Hidden from `Debug`.
    let debug = format!("{found:?}");
    assert!(!debug.contains("t0k3n") && !debug.contains("$2"), "{debug}");

    // Passwords check against the hash, and the hash knows its cost.
    assert!(hash::check("correct horse", &found.password).await);
    assert!(!hash::check("wrong horse", &found.password).await);
    assert!(!hash::needs_rehash(&found.password));
    hash::set_rounds(5);
    assert!(hash::needs_rehash(&found.password));
    hash::set_rounds(4);

    // Under a new key, old values still read and are flagged; writing them again re-encrypts.
    crypt::set_key(Key::generate(), [old]);
    let mut rotated = Account::find(account.id).await?.expect("account");
    assert!(rotated.token.as_ref().is_some_and(|t| t.uses_previous_key()));
    let token = rotated.token.as_deref().cloned().expect("token");
    update!(rotated { token: token }).await?;
    let current = Account::find(account.id).await?.expect("account");
    assert!(current.token.as_ref().is_some_and(|t| !t.uses_previous_key()));
    assert!(current.backup_codes.uses_previous_key());

    // A plain value replaces an encrypted one.
    update!(found { token: "n3w" }).await?;
    assert_eq!(
        Account::find(account.id)
            .await?
            .and_then(|a| a.token)
            .map(|t| t.into_inner()),
        Some("n3w".to_owned())
    );
    Ok(())
}
