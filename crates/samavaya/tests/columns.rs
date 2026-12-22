//! Field types that act as casts: enum columns, structs stored as JSON, embedded values,
//! newtypes, values stored as text, encrypted values and password hashes.
//!
//! One scenario runs against SQLite, and against Postgres and MySQL (or MariaDB) when
//! `SAMAVAYA_POSTGRES_URL` and `SAMAVAYA_MYSQL_URL` are set.

#![cfg(all(feature = "postgres", feature = "mysql", feature = "_sqlite", feature = "json"))]

use std::net::IpAddr;

use samavaya::Result;
use samavaya::db;
use samavaya::driver::any::{AnyKind, AnyPool};
use samavaya::model::{Enum, HasMany, HasOne, create, model, update};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Enum)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[serde(rename_all = "snake_case")]
pub enum Plan {
    Free,
    ProMonthly,
    #[serde(rename = "team", alias = "business")]
    Team,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Enum)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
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
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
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
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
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

/// Newtypes: an integer key the database assigns, a generated `Uuid` key, and newtypes over
/// text, a number and a date.
#[cfg(all(feature = "uuid", feature = "jiff"))]
mod newtypes {
    use std::ops::Add;

    use samavaya::db;
    use samavaya::driver::types::Uuid;
    use samavaya::driver::types::jiff::civil::Date;
    use samavaya::model::{BelongsTo, HasMany, model};

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, db::Newtype)]
    #[cfg_attr(feature = "serde", derive(serde::Serialize))]
    pub struct AuthorId(pub i64);

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, db::Newtype)]
    #[cfg_attr(feature = "serde", derive(serde::Serialize))]
    pub struct BookId(pub Uuid);

    /// A newtype with a named field.
    #[derive(Clone, Debug, PartialEq, db::Newtype)]
    #[cfg_attr(feature = "serde", derive(serde::Serialize))]
    pub struct Handle {
        pub value: String,
    }

    #[derive(Clone, Copy, Debug, PartialEq, PartialOrd, db::Newtype)]
    #[cfg_attr(feature = "serde", derive(serde::Serialize))]
    pub struct Points(pub i32);

    impl Add for Points {
        type Output = Points;

        fn add(self, other: Points) -> Points {
            Points(self.0 + other.0)
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, db::Newtype)]
    #[cfg_attr(feature = "serde", derive(serde::Serialize))]
    pub struct Day(pub Date);

    #[model(table = "col_authors")]
    pub struct Author {
        pub id: AuthorId,
        pub handle: Handle,
        pub points: Points,
        pub joined_on: Option<Day>,

        pub books: HasMany<Book>,
    }

    #[model(table = "col_books")]
    pub struct Book {
        pub id: BookId,
        pub author_id: AuthorId,
        pub title: String,

        pub author: BelongsTo<Author>,
    }
}

/// A newtype over a value stored as text.
#[derive(Clone, Debug, PartialEq, db::Newtype)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct Gateway(pub db::Text<IpAddr>);

/// Values of a type the drivers don't know, stored as text.
#[model(table = "col_hosts")]
pub struct Host {
    pub id: i64,
    pub ip: db::Text<IpAddr>,
    pub fallback: Option<db::Text<IpAddr>>,
    pub gateway: Gateway,
}

/// Secrets: a password hash and encrypted values.
#[cfg(all(feature = "crypt", feature = "hash"))]
#[model(table = "col_accounts")]
pub struct Account {
    pub id: i64,
    pub email: String,
    #[cfg_attr(feature = "serde", serde(skip))]
    pub password: samavaya::hash::PasswordHash,
    #[cfg_attr(feature = "serde", serde(skip))]
    pub token: Option<samavaya::crypt::Encrypted<String>>,
    #[cfg_attr(feature = "serde", serde(skip))]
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

#[cfg(all(feature = "uuid", feature = "jiff"))]
#[test]
fn newtype_keys_bind_as_postgres_arrays() {
    use newtypes::{AuthorId, BookId, Day, Handle};
    use samavaya::db::IntoExpr;
    use samavaya::driver::postgres::{PgHasArrayType, Postgres};
    use samavaya::driver::types::jiff::civil::date;

    fn has_array_type<T: PgHasArrayType>() {}
    has_array_type::<AuthorId>();
    has_array_type::<BookId>();
    has_array_type::<Handle>();

    // Batched loads bind integer, UUID and text keys as one array, newtypes over them too.
    assert!(<AuthorId as IntoExpr<Postgres>>::__key_array(&[AuthorId(1), AuthorId(2)]).is_some());
    assert!(<BookId as IntoExpr<Postgres>>::__key_array(&[]).is_some());
    // Other types keep `IN` lists.
    let day = Day(date(2026, 3, 1));
    assert!(<Day as IntoExpr<Postgres>>::__key_array(&[day]).is_none());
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

const DROP: &str = "DROP TABLE IF EXISTS col_customers; DROP TABLE IF EXISTS col_users; DROP TABLE IF EXISTS col_orders; DROP TABLE IF EXISTS col_accounts; DROP TABLE IF EXISTS col_books; DROP TABLE IF EXISTS col_authors; DROP TABLE IF EXISTS col_hosts";

async fn create_tables() -> Result<()> {
    let (id, text, json, uuid, date) = match db::default_connection()?.kind() {
        AnyKind::Postgres => ("BIGSERIAL PRIMARY KEY", "TEXT", "JSONB", "UUID", "DATE"),
        AnyKind::MySql => (
            "BIGINT AUTO_INCREMENT PRIMARY KEY",
            "VARCHAR(100)",
            "JSON",
            "BINARY(16)",
            "DATE",
        ),
        _ => ("INTEGER PRIMARY KEY AUTOINCREMENT", "TEXT", "TEXT", "BLOB", "TEXT"),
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
         backup_codes TEXT NOT NULL); \
         CREATE TABLE col_authors (id {id}, handle {text} NOT NULL, points INTEGER NOT NULL, joined_on {date}); \
         CREATE TABLE col_books (id {uuid} PRIMARY KEY, author_id BIGINT NOT NULL, title {text} NOT NULL); \
         CREATE TABLE col_hosts (id {id}, ip {text} NOT NULL, fallback {text}, gateway {text} NOT NULL)"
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
                text().await?;
                #[cfg(all(feature = "uuid", feature = "jiff"))]
                newtype_columns().await?;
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
    // A struct value for a column is wrapped in parentheses: a bare struct literal creates a
    // related model.
    let mut first = create!(Order {
        customer_id: ada.id,
        total: usd(1500),
        refund: usd(0),
        address: (Address {
            city: "Paris".to_owned(),
            zip: Some("75001".to_owned()),
        })
    })
    .await?;
    let second = create!(Order {
        customer_id: ada.id,
        total: (Money {
            amount: 200,
            currency: "EUR".to_owned(),
        }),
        refund: usd(0),
        address: (Address {
            city: "Lyon".to_owned(),
            zip: None,
        })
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

    // A replica copies embedded fields whole, and leaves them out whole.
    let copy = create!(Order {
        total: usd(9),
        ..found.replicate()
    })
    .await?;
    assert_eq!(
        (&copy.total, &copy.refund, &copy.address),
        (&usd(9), &found.refund, &found.address)
    );
    copy.delete().await?;
    let missing = create!(Order {
        ..found.replicate().except(Order::refund)
    })
    .await;
    assert!(
        matches!(missing, Err(samavaya::Error::MissingColumns { ref fields, .. }) if fields == &["refund"]),
        "{missing:?}"
    );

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

#[cfg(all(feature = "uuid", feature = "jiff"))]
async fn newtype_columns() -> Result<()> {
    use newtypes::{Author, AuthorId, Book, Day, Handle, Points};
    use samavaya::driver::types::jiff::civil::date;
    use samavaya::model::Load;

    let handle = |value: &str| Handle {
        value: value.to_owned(),
    };
    let day = |d| Day(date(2026, 3, d));

    // The database assigns an integer newtype key, so `create!` may leave it out.
    let mut ada = create!(Author {
        handle: handle("ada"),
        points: Points(5),
        joined_on: day(1)
    })
    .await?;
    let bob = create!(Author {
        handle: handle("bob"),
        points: Points(2_000_000_000)
    })
    .await?;
    assert!(ada.id.0 > 0 && bob.id.0 > ada.id.0);
    assert_eq!(Author::find(ada.id).await?.map(|a| a.handle), Some(handle("ada")));
    assert_eq!(Author::find_or_fail(&bob.id).await?.joined_on, None);

    // A `Uuid` newtype key is generated when left out.
    let book = create!(Book {
        author: &ada,
        title: "Notes"
    })
    .await?;
    assert_eq!(book.id.0.get_version_num(), 7);
    assert_eq!(Book::find(book.id).await?.map(|b| b.author_id), Some(ada.id));

    // `.inner()` compares with raw values; text conditions apply to a text newtype.
    let ids: Vec<AuthorId> = Author::query()
        .filter(Author::id.inner().ge(ada.id.0) & Author::handle.starts_with("a"))
        .pluck(Author::id)
        .await?;
    assert_eq!(ids, [ada.id]);

    // Sums widen to the wrapped type's sum; min and max read the newtype.
    assert_eq!(Author::query().sum(Author::points).await?, Some(2_000_000_005_i64));
    assert_eq!(Author::query().max(Author::points).await?, Some(Points(2_000_000_000)));
    let totals: Vec<(AuthorId, Option<i64>)> = Author::query()
        .select((Author::id, Author::points.sum()))
        .group_by([Author::id])
        .order_by(Author::id)
        .get()
        .await?;
    assert_eq!(totals, [(ada.id, Some(5)), (bob.id, Some(2_000_000_000))]);

    // Date parts apply to a date newtype, and arithmetic keeps the newtype.
    let joined: Vec<Option<i32>> = Author::query()
        .filter(Author::joined_on.inner().is_not_null())
        .pluck(Author::joined_on.year())
        .await?;
    assert_eq!(joined, [Some(2026)]);
    update!(ada { points += Points(1) }).await?;
    assert_eq!(ada.points, Points(6));
    Author::query()
        .filter(Author::id.eq(ada.id))
        .set(Author::points, Author::points.add(Points(4)))
        .await?;
    ada.refresh().await?;
    assert_eq!(ada.points, Points(10));

    // Relations over newtype keys load, batched and joined.
    let mut authors = Author::query().order_by(Author::id).get().await?;
    authors.load(Author::books).await?;
    assert_eq!(authors.iter().map(|a| a.books.len()).collect::<Vec<_>>(), [1, 0]);
    let with_author = Book::query().with(Book::author).first_or_fail().await?;
    assert_eq!(with_author.author.handle, handle("ada"));
    let counts = Author::query()
        .with_count(Author::books)
        .order_by(Author::id)
        .get()
        .await?;
    assert_eq!(counts.iter().map(|a| a.books.count()).collect::<Vec<_>>(), [1, 0]);
    assert_eq!(Author::query().has(Author::books).count().await?, 1);
    Ok(())
}

async fn text() -> Result<()> {
    let [a, b, c] = ["10.0.0.1", "::1", "192.168.0.1"].map(|ip| ip.parse::<IpAddr>().expect("an address"));
    let mut host = create!(Host {
        ip: db::Text(a),
        gateway: Gateway(db::Text(c))
    })
    .await?;
    assert_eq!(host.fallback, None);
    assert!(host.ip.is_ipv4());
    assert_eq!(host.fresh().await?, Some(host.clone()));

    // The column holds the text the value prints.
    let stored: Vec<String> = db::table("col_hosts").pluck("ip").await?;
    assert_eq!(stored, ["10.0.0.1"]);

    update!(host {
        fallback: Some(db::Text(b))
    })
    .await?;
    assert_eq!(host.fresh().await?, Some(host.clone()));
    assert_eq!(Host::query().filter(Host::ip.eq(db::Text(a))).count().await?, 1);
    assert_eq!(Host::query().filter(Host::ip.eq(db::Text(b))).count().await?, 0);
    assert_eq!(Host::query().filter(Host::fallback.eq(db::Text(b))).count().await?, 1);
    assert_eq!(
        Host::query()
            .filter(Host::ip.is_in([db::Text(a), db::Text(b)]))
            .count()
            .await?,
        1
    );
    let gateway = Gateway(db::Text(c));
    assert_eq!(Host::query().filter(Host::gateway.eq(&gateway)).count().await?, 1);
    assert_eq!(
        Host::query()
            .filter(Host::gateway.inner().eq(db::Text(c)))
            .count()
            .await?,
        1
    );

    // It serializes as that text too, a newtype over it included.
    #[cfg(feature = "serde")]
    {
        let json = serde_json::to_value(&host).expect("JSON");
        assert_eq!(
            json,
            serde_json::json!({ "id": host.id, "ip": "10.0.0.1", "fallback": "::1", "gateway": "192.168.0.1" })
        );
        assert_eq!(
            serde_json::from_value::<db::Text<IpAddr>>(json["fallback"].clone()).expect("an address"),
            db::Text(b)
        );
        let error = serde_json::from_str::<db::Text<IpAddr>>("\"nowhere\"").expect_err("not an address");
        assert!(error.to_string().contains("invalid IP address"), "{error}");
    }

    // Text that doesn't parse is a decode error, which names the column.
    db::table("col_hosts")
        .update(samavaya::values! { ip: "nowhere" })
        .await?;
    let error = Host::find(host.id).await.expect_err("not an address");
    assert!(error.to_string().contains("ip"), "{error}");
    Ok(())
}

#[cfg(all(feature = "crypt", feature = "hash"))]
async fn secrets() -> Result<()> {
    use samavaya::crypt::{self, Key};
    use samavaya::hash;

    // The smallest cost Argon2 accepts, so the test stays fast.
    const CHEAP: hash::Cost = hash::Cost {
        memory_kib: 8,
        iterations: 1,
        parallelism: 1,
    };
    hash::set_cost(CHEAP);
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
    assert!(found.password.as_str().starts_with("$argon2id$v=19$m=8,t=1,p=1$"));
    assert!(hash::check("correct horse", &found.password).await);
    assert!(!hash::check("wrong horse", &found.password).await);
    assert!(!hash::needs_rehash(&found.password));
    hash::set_cost(hash::Cost { iterations: 2, ..CHEAP });
    assert!(hash::needs_rehash(&found.password));
    hash::set_cost(CHEAP);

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
