//! Serialization with the `serde` feature: models' columns, loaded relations and their
//! aggregates under the model's `rename_all` rule, join rows, polymorphic relations, morph
//! columns, `without_relations` and paginators.
//!
//! One scenario runs against SQLite, and against Postgres and MySQL (or MariaDB) when
//! `SAMAVAYA_POSTGRES_URL` and `SAMAVAYA_MYSQL_URL` are set.

#![cfg(all(feature = "serde", feature = "postgres", feature = "mysql", feature = "_sqlite"))]

use samavaya::db;
use samavaya::driver::any::{AnyKind, AnyPool};
use samavaya::model::{
    BelongsTo, BelongsToMany, HasMany, HasOne, Morph, MorphKey, MorphTo, MorphType, create, joined, model,
};
use samavaya::{Result, Table};
use serde::Serialize;
use serde_json::{Value, json};

#[model(table = "se_users")]
#[serde(rename_all = "camelCase")]
pub struct User {
    pub id: i64,
    pub display_name: String,
    #[serde(skip)]
    pub api_token: String,

    pub blog_posts: HasMany<Post>,
    pub profile: HasOne<Option<Profile>>,
    #[samavaya(table = "se_role_user")]
    pub roles: BelongsToMany<Role, Membership>,
}

#[model(table = "se_profiles")]
pub struct Profile {
    pub id: i64,
    pub user_id: i64,
    pub bio: String,
}

#[model(table = "se_posts")]
pub struct Post {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
    pub votes: i64,

    pub user: BelongsTo<User>,
}

#[model(table = "se_roles")]
pub struct Role {
    pub id: i64,
    pub name: String,
}

#[derive(Table, Clone, Debug, PartialEq, Serialize)]
#[samavaya(table = "se_role_user")]
pub struct Membership {
    pub level: String,
}

#[derive(Morph)]
pub enum Imageable {
    Post(Post),
    User(User),
}

#[model(table = "se_images")]
pub struct Image {
    pub id: i64,
    pub url: String,
    pub imageable_type: MorphType<Imageable>,
    pub imageable_id: i64,

    pub imageable: MorphTo<Imageable>,
}

fn run<F: Future>(future: F) -> F::Output {
    karmaio::Runtime::new().expect("runtime").block_on(future)
}

fn targets() -> Vec<(&'static str, String)> {
    let path = std::env::temp_dir().join(format!("samavaya-serialize-{}.db", std::process::id()));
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

const TABLES: &str = "se_users, se_profiles, se_posts, se_roles, se_role_user, se_images";

fn drop_tables() -> String {
    TABLES
        .split(", ")
        .map(|table| format!("DROP TABLE IF EXISTS {table}"))
        .collect::<Vec<_>>()
        .join("; ")
}

async fn create_tables() -> Result<()> {
    let kind = db::default_connection()?.kind();
    let (id, text) = match kind {
        AnyKind::Postgres => ("BIGSERIAL PRIMARY KEY", "TEXT"),
        AnyKind::MySql => ("BIGINT AUTO_INCREMENT PRIMARY KEY", "VARCHAR(100)"),
        _ => ("INTEGER PRIMARY KEY AUTOINCREMENT", "TEXT"),
    };
    let sql = format!(
        "{}; \
         CREATE TABLE se_users (id {id}, display_name {text} NOT NULL, api_token {text} NOT NULL); \
         CREATE TABLE se_profiles (id {id}, user_id BIGINT NOT NULL, bio {text} NOT NULL); \
         CREATE TABLE se_posts (id {id}, user_id BIGINT NOT NULL, title {text} NOT NULL, votes BIGINT NOT NULL); \
         CREATE TABLE se_roles (id {id}, name {text} NOT NULL); \
         CREATE TABLE se_role_user (user_id BIGINT NOT NULL, role_id BIGINT NOT NULL, level {text} NOT NULL); \
         CREATE TABLE se_images (id {id}, url {text} NOT NULL, imageable_type {text} NOT NULL, \
         imageable_id BIGINT NOT NULL)",
        drop_tables()
    );
    samavaya::driver::raw_sql(samavaya::driver::AssertSqlSafe(sql))
        .execute(&db::default_connection()?)
        .await?;
    Ok(())
}

fn to_json(value: &impl Serialize) -> Value {
    serde_json::to_value(value).expect("serializes")
}

#[test]
fn models_relations_and_pages_serialize() {
    for (kind, url) in targets() {
        run(async {
            let name = format!("serialize-{kind}");
            db::register(&name, AnyPool::connect(&url).await.unwrap());
            let result = db::using_connection(&name, async {
                create_tables().await?;
                scenario().await
            })
            .await;
            if let Ok(conn) = db::connection(&name) {
                let _ = samavaya::driver::raw_sql(samavaya::driver::AssertSqlSafe(drop_tables()))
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
    let ann = create!(User {
        display_name: "Ann",
        api_token: "secret",
    })
    .await?;
    let ben = create!(User {
        display_name: "Ben",
        api_token: "secret",
    })
    .await?;
    let first = create!(ann.blog_posts() { title: "First", votes: 3 }).await?;
    create!(ann.blog_posts() { title: "Second", votes: 4 }).await?;
    create!(Profile {
        user_id: ann.id,
        bio: "Writes",
    })
    .await?;
    let admin = create!(Role { name: "admin" }).await?;
    ann.roles()
        .attach((&admin, joined!(Membership { level: "owner" })))
        .await?;

    // Columns only: a skipped field and the unloaded relations are left out, and `rename_all`
    // applies.
    assert_eq!(to_json(&ann), json!({ "id": ann.id, "displayName": "Ann" }));

    // Loaded relations under their fields' names, and the aggregates beside them, renamed with the
    // model's rule. A missing has-one is `null`; a related model keeps its own keys.
    let user = User::query()
        .with(User::blog_posts)
        .with(User::profile)
        .with(User::roles)
        .with_count(User::blog_posts)
        .with_exists(User::profile)
        .with_sum(User::blog_posts, Post::votes)
        .with_max(User::blog_posts, Post::votes)
        .order_by(User::id)
        .get()
        .await?;
    let json = to_json(&user[0]);
    assert_eq!(
        json["blogPosts"][0],
        json!({ "id": first.id, "user_id": ann.id, "title": "First", "votes": 3 })
    );
    assert_eq!(json["blogPostsCount"], json!(2));
    assert_eq!(json["blogPostsSumVotes"], json!(7));
    assert_eq!(json["blogPostsMaxVotes"], json!(4));
    assert_eq!(json["profileExists"], json!(true));
    assert_eq!(json["profile"]["bio"], json!("Writes"));
    // A related model with its join row under `join`.
    assert_eq!(
        json["roles"],
        json!([{ "id": admin.id, "name": "admin", "join": { "level": "owner" } }])
    );
    assert!(json.get("apiToken").is_none());

    let json = to_json(&user[1]);
    assert_eq!(json["profile"], Value::Null);
    assert_eq!(json["blogPostsCount"], json!(0));
    assert_eq!(json["blogPostsMaxVotes"], Value::Null);

    // `without_relations` drops the loaded relations and their aggregates.
    assert_eq!(
        to_json(&user[0].without_relations()),
        json!({ "id": ann.id, "displayName": "Ann" })
    );

    // A belongs-to, nested in the related model.
    let post = Post::query().with(Post::user).find(first.id).await?.expect("post");
    assert_eq!(to_json(&post)["user"], json!({ "id": ann.id, "displayName": "Ann" }));

    // A `MorphTo` serializes as its model, untagged; its type column as the morph name.
    create!(Image {
        url: "a.png",
        imageable: &first,
    })
    .await?;
    create!(Image {
        url: "b.png",
        imageable: &ben,
    })
    .await?;
    let images = Image::query().with(Image::imageable).order_by(Image::id).get().await?;
    assert_eq!(to_json(&images[0])["imageable_type"], json!("post"));
    assert_eq!(to_json(&images[0])["imageable"]["title"], json!("First"));
    assert_eq!(
        to_json(&images[1])["imageable"],
        json!({ "id": ben.id, "displayName": "Ben" })
    );
    assert_eq!(
        to_json(&MorphKey::<Imageable>::of(&first)),
        json!({ "type": "post", "id": first.id })
    );

    // Pages: the paginator's keys, without URLs.
    let page = User::query().order_by(User::id).paginate(1).page(2).await?;
    assert_eq!(
        to_json(&page),
        json!({
            "current_page": 2,
            "data": [{ "id": ben.id, "displayName": "Ben" }],
            "from": 2,
            "last_page": 2,
            "per_page": 1,
            "to": 2,
            "total": 2,
        })
    );
    let page = User::query().order_by(User::id).simple_paginate(5).page(3).await?;
    assert_eq!(
        to_json(&page),
        json!({ "current_page": 3, "data": [], "from": null, "per_page": 5, "to": null })
    );
    let page = User::query().order_by(User::id).cursor_paginate(1).await?;
    let json = to_json(&page);
    assert_eq!(json["data"], json!([{ "id": ann.id, "displayName": "Ann" }]));
    assert_eq!(json["per_page"], json!(1));
    assert_eq!(json["next_cursor"], json!(page.next_cursor().map(ToString::to_string)));
    assert_eq!(json["prev_cursor"], Value::Null);

    Ok(())
}
