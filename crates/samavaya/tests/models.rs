//! `#[model]`, `create!`, `update!`, fill structs and hooks.
//!
//! One scenario runs against SQLite, and against Postgres and MySQL (or MariaDB) when
//! `SAMAVAYA_POSTGRES_URL` and `SAMAVAYA_MYSQL_URL` are set. Model events have their own binary,
//! `tests/model_events.rs`, since the event sink is process-wide.

#![cfg(all(
    feature = "postgres",
    feature = "mysql",
    feature = "_sqlite",
    feature = "jiff",
    feature = "uuid"
))]

use samavaya::db::{self, col};
use samavaya::driver::any::{AnyKind, AnyPool};
use samavaya::driver::types::Uuid;
use samavaya::driver::types::jiff::Timestamp;
use samavaya::model::{Changes, CreateMany, Draft, Fill, Hooks, Keys, Model, OptionalValue, create, model, update};
use samavaya::{Error, Result};

#[model]
pub struct Post {
    pub id: i64,
    pub title: String,
    pub body: Option<String>,
    #[samavaya(db_default)]
    pub views: i64,
    pub published_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// A string key, a renamed column, and hooks.
#[model(table = "mt_tags", hooks)]
pub struct Tag {
    #[samavaya(key)]
    pub slug: String,
    #[samavaya(rename = "label")]
    pub name: String,
    pub locked: bool,
}

impl Hooks for Tag {
    async fn creating(draft: &mut Draft<Self>) -> Result<()> {
        if !draft.has(Tag::slug)
            && let Some(name) = draft.get(Tag::name)
        {
            let slug = name.to_lowercase().replace(' ', "-");
            draft.set(Tag::slug, slug);
        }
        Ok(())
    }

    async fn updating(&mut self, changes: &Changes<Self>) -> Result<()> {
        if changes.old(Tag::locked) == &true {
            return Err(Error::other("the tag is locked"));
        }
        if changes.has(Tag::name) {
            self.name = self.name.trim().to_owned();
        }
        Ok(())
    }

    async fn deleting(&self) -> Result<()> {
        if self.locked {
            return Err(Error::other("the tag is locked"));
        }
        Ok(())
    }
}

/// A generated UUID key.
#[model(table = "mt_tokens")]
pub struct Token {
    pub id: Uuid,
    pub label: String,
}

/// The columns a form may write.
#[derive(Fill)]
#[samavaya(fills = Post)]
pub struct NewPost {
    pub title: String,
    #[samavaya(rename = "body")]
    pub text: Option<String>,
    #[samavaya(skip)]
    #[allow(dead_code, reason = "a field the form has but the model doesn't")]
    pub tags: Vec<String>,
}

/// A fill struct with a number, which an update may count up instead.
#[derive(Fill)]
#[samavaya(fills = Post)]
pub struct Counted {
    pub title: String,
    pub views: i64,
}

/// A form field a request may leave out, as a framework defines one.
pub enum Sometimes<T> {
    Missing,
    Present(T),
}

impl<T> OptionalValue for Sometimes<T> {
    type Value = T;

    fn into_optional(self) -> Option<T> {
        match self {
            Self::Missing => None,
            Self::Present(value) => Some(value),
        }
    }
}

impl<'a, T> OptionalValue for &'a Sometimes<T> {
    type Value = &'a T;

    fn into_optional(self) -> Option<&'a T> {
        match self {
            Sometimes::Missing => None,
            Sometimes::Present(value) => Some(value),
        }
    }
}

/// An edit that sends only what changed.
#[derive(Fill)]
#[samavaya(fills = Post)]
pub struct EditPost {
    #[samavaya(sometimes)]
    pub title: Sometimes<String>,
    #[samavaya(sometimes, rename = "body")]
    pub text: Option<Option<String>>,
}

#[derive(Fill)]
#[samavaya(fills = Token)]
pub struct EditToken {
    #[samavaya(sometimes)]
    pub label: Option<String>,
}

#[test]
fn models_follow_conventions() {
    assert_eq!(Post::TABLE, "posts");
    assert_eq!((Tag::TABLE, Tag::KEY), ("mt_tags", "slug"));
    assert_eq!(Tag::name.name(), "label");
    assert_eq!(
        Post::query()
            .filter(Post::views.gt(10))
            .to_sql(samavaya::Dialect::Postgres)
            .unwrap(),
        r#"SELECT "posts".* FROM "posts" WHERE "posts"."views" > $1"#
    );
}

fn run<F: Future>(future: F) -> F::Output {
    karmaio::Runtime::new().expect("runtime").block_on(future)
}

fn targets() -> Vec<(&'static str, String)> {
    let path = std::env::temp_dir().join(format!("samavaya-models-{}.db", std::process::id()));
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

async fn create_tables() -> Result<()> {
    let kind = db::default_connection()?.kind();
    let (id, time, text) = match kind {
        AnyKind::Postgres => ("BIGSERIAL PRIMARY KEY", "TIMESTAMPTZ", "TEXT"),
        AnyKind::MySql => ("BIGINT AUTO_INCREMENT PRIMARY KEY", "DATETIME(6)", "VARCHAR(100)"),
        _ => ("INTEGER PRIMARY KEY AUTOINCREMENT", "TEXT", "TEXT"),
    };
    let uuid = if kind == AnyKind::Postgres { "UUID" } else { "BLOB" };
    let uuid = if kind == AnyKind::MySql { "BINARY(16)" } else { uuid };
    let sql = format!(
        "DROP TABLE IF EXISTS posts; DROP TABLE IF EXISTS mt_tags; DROP TABLE IF EXISTS mt_tokens; \
         CREATE TABLE posts (id {id}, title {text} NOT NULL, body {text}, views BIGINT NOT NULL DEFAULT 0, \
         published_at {time}, created_at {time} NOT NULL, updated_at {time} NOT NULL); \
         CREATE TABLE mt_tags (slug VARCHAR(100) PRIMARY KEY, label {text} NOT NULL, locked BOOLEAN NOT NULL); \
         CREATE TABLE mt_tokens (id {uuid} PRIMARY KEY, label {text} NOT NULL)"
    );
    samavaya::driver::raw_sql(samavaya::driver::AssertSqlSafe(sql))
        .execute(&db::default_connection()?)
        .await?;
    Ok(())
}

#[test]
fn models_read_and_write() {
    for (kind, url) in targets() {
        run(async {
            let name = format!("models-{kind}");
            db::register(&name, AnyPool::connect(&url).await.unwrap());
            let result = db::using_connection(&name, async {
                create_tables().await?;
                creates().await?;
                reads().await?;
                updates().await?;
                deletes().await?;
                hooks().await?;
                helpers().await?;
                replicas().await?;
                lists().await
            })
            .await;
            let _ =
                db::query!("DROP TABLE IF EXISTS posts; DROP TABLE IF EXISTS mt_tags; DROP TABLE IF EXISTS mt_tokens")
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

async fn creates() -> Result<()> {
    // `create!` returns the model as stored: key, timestamps and database defaults.
    let post = create!(Post { title: "Hello" }).await?;
    assert!(post.id > 0);
    assert_eq!((post.views, post.body.as_deref()), (0, None));
    assert_eq!(post.created_at, post.updated_at);
    assert_eq!(Post::find(post.id).await?, Some(post.clone()));

    let body = String::from("Body");
    let second = create!(Post {
        title: "Second",
        body: &body,
        views: 5
    })
    .await?;
    assert_eq!(
        (second.id, second.views, second.body.as_deref()),
        (post.id + 1, 5, Some("Body"))
    );

    // A fill struct writes only its fields; `..` defers the required-field check to run time.
    let input = NewPost {
        title: "From a form".into(),
        text: Some("Text".into()),
        tags: vec!["rust".into()],
    };
    let filled = create!(Post { views: 1, ..&input }).await?;
    assert_eq!(
        (filled.title.as_str(), filled.body.as_deref()),
        ("From a form", Some("Text"))
    );
    // Fields named beside a fill struct win, and may read it before the fill moves it.
    let input = NewPost {
        title: "input".into(),
        text: Some("Text".into()),
        tags: Vec::new(),
    };
    let named = create!(Post {
        title: format!("named, not {}", input.title),
        ..input
    });
    let mut named = named.await?;
    assert_eq!(
        (named.title.as_str(), named.body.as_deref()),
        ("named, not input", Some("Text"))
    );
    let counts = Counted {
        title: "input".into(),
        views: 50,
    };
    update!(named {
        title: "updated",
        ..&counts
    })
    .await?;
    assert_eq!((named.title.as_str(), named.views), ("updated", 50));
    update!(named { views += 1, ..&counts }).await?;
    assert_eq!((named.title.as_str(), named.views), ("input", 51));
    assert_eq!(named.fresh().await?, Some(named.clone()));
    let id = named.id;
    let query = || Post::query().filter(Post::id.eq(id));
    update!(query() { title: "bulk", views -= 1, ..&counts }).await?;
    let stored = named.fresh().await?.expect("stored");
    assert_eq!((stored.title.as_str(), stored.views), ("bulk", 50));
    // Through the builder, the later write wins.
    named.update().set(Post::views, 7).increment(Post::views, 1).await?;
    assert_eq!(named.fresh().await?.map(|p| p.views), Some(51));
    named.update().increment(Post::views, 1).set(Post::views, 7).await?;
    named.refresh().await?;
    assert_eq!(named.views, 7);
    // Several increments of a column add up, in the row and in memory.
    named
        .update()
        .increment(Post::views, 10)
        .increment(Post::views, 20)
        .await?;
    update!(named { views += 5, views -= 2, title: "added" }).await?;
    assert_eq!(named.views, 40);
    assert_eq!(named.fresh().await?, Some(named.clone()));
    update!(query() { views += 5, views -= 2 }).await?;
    assert_eq!(named.fresh().await?.map(|p| p.views), Some(43));
    update!(query() { views: 1, views += 5, views += 2 }).await?;
    assert_eq!(named.fresh().await?.map(|p| p.views), Some(50));
    update!(query() { views += 5, views: 1 }).await?;
    assert_eq!(named.fresh().await?.map(|p| p.views), Some(1));
    named.delete().await?;
    let missing = create!(Post { body: "no title", .. }).await;
    assert!(
        matches!(missing, Err(Error::MissingColumns { ref fields, .. }) if fields == &["title"]),
        "{missing:?}"
    );

    // The builder, and generated keys.
    let built = Post::create().set(Post::title, "Built").set(Post::views, 2).await?;
    assert_eq!(built.views, 2);
    let token = create!(Token { label: "api" }).await?;
    assert_eq!(token.id.get_version_num(), 7);
    assert_eq!(Token::find(token.id).await?.map(|t| t.label), Some("api".into()));
    Ok(())
}

async fn reads() -> Result<()> {
    assert_eq!(Post::all().await?.len(), 4);
    let hello = Post::first_where(Post::title.eq("Hello")).await?.expect("hello");
    assert_eq!(Post::find_or_fail(hello.id).await?.title, "Hello");
    // It takes the keys `find` takes, a borrowed one included.
    assert_eq!(Post::find_or_fail(&hello.id).await?.title, "Hello");
    assert_eq!(
        Post::query().find(hello.id).await?.map(|p| p.title).as_deref(),
        Some("Hello")
    );
    assert!(matches!(
        Post::find_or_fail(9999).await,
        Err(Error::ModelNotFound { model: "Post", key: Some(ref key) }) if key == "9999"
    ));
    assert!(matches!(
        Post::query().filter(Post::views.gt(100)).first_or_fail().await,
        Err(Error::ModelNotFound { key: None, .. })
    ));

    let many = Post::find_many([hello.id, hello.id + 1]).await?;
    assert_eq!(
        many.iter().map(|p| p.title.as_str()).collect::<Vec<_>>(),
        ["Hello", "Second"]
    );
    assert_eq!(many.keys(), [hello.id, hello.id + 1]);

    let titles = Post::query()
        .filter(Post::views.ge(1))
        .order_by(Post::title)
        .pluck(Post::title)
        .await?;
    assert_eq!(titles, ["Built", "From a form", "Second"]);
    assert_eq!(Post::query().sum(Post::views).await?, Some(8));

    let (all, first, only) = generic_reads(Post::query().filter(Post::title.eq("Hello"))).await?;
    assert_eq!((all.len(), first.map(|p| p.title)), (1, Some("Hello".to_owned())));
    assert_eq!(only.title, "Hello");
    Ok(())
}

/// Code generic over models reads a query's rows with no bound but `Model`.
async fn generic_reads<M: Model>(query: db::Builder<M, M::Db>) -> Result<(Vec<M>, Option<M>, M)> {
    Ok((query.get().await?, query.first().await?, query.sole().await?))
}

async fn updates() -> Result<()> {
    let mut post = Post::first_where(Post::title.eq("Hello")).await?.expect("hello");
    let created = post.created_at;

    // Only changed columns are written; `+=` is atomic; `updated_at` moves.
    update!(post { title: "Hello again", views += 3 }).await?;
    assert_eq!((post.title.as_str(), post.views), ("Hello again", 3));
    assert!(post.updated_at >= created);
    assert_eq!(post.fresh().await?, Some(post.clone()));

    // Nothing changed: nothing runs, so `updated_at` stays.
    let stamp = post.updated_at;
    update!(post { title: "Hello again" }).await?;
    assert_eq!(post.updated_at, stamp);

    // Through the builder, a fill struct, and the model's methods.
    let edit = NewPost {
        title: "Edited".into(),
        text: None,
        tags: Vec::new(),
    };
    update!(post { ..edit }).await?;
    post.update().set(Post::published_at, Timestamp::now()).await?;
    post.increment(Post::views, 10).await?;
    post.decrement(Post::views, 1).await?;
    let stored = post.fresh().await?.expect("stored");
    assert_eq!((stored.title.as_str(), stored.views), ("Edited", 12));
    assert!(stored.published_at.is_some());

    // Fields that may be left out write only the columns they have a value for.
    let edit = EditPost {
        title: Sometimes::Missing,
        text: Some(Some("Text".into())),
    };
    update!(post { ..&edit }).await?;
    assert_eq!((post.title.as_str(), post.body.as_deref()), ("Edited", Some("Text")));
    let edit = EditPost {
        title: Sometimes::Present("Retitled".into()),
        text: None,
    };
    update!(post { ..edit }).await?;
    assert_eq!((post.title.as_str(), post.body.as_deref()), ("Retitled", Some("Text")));
    let clear = EditPost {
        title: Sometimes::Missing,
        text: Some(None),
    };
    update!(Post::query().filter(Post::id.eq(post.id)) { ..&clear }).await?;
    post.refresh().await?;
    assert_eq!((post.title.as_str(), post.body.as_deref()), ("Retitled", None));
    // With every field left out, nothing is written: not `updated_at`, on a model or a query.
    let nothing = EditPost {
        title: Sometimes::Missing,
        text: None,
    };
    update!(post { ..&nothing }).await?;
    let rows = update!(Post::query().filter(Post::id.eq(post.id)) { ..&nothing }).await?;
    assert_eq!((rows, post.fresh().await?), (0, Some(post.clone())));
    // Nor is it an error for a model without `updated_at`.
    assert_eq!(update!(Token::query() { ..EditToken { label: None } }).await?, 0);
    let incomplete = create!(Post { ..&clear }).await;
    assert!(
        matches!(incomplete, Err(Error::MissingColumns { ref fields, .. }) if fields == &["title"]),
        "{incomplete:?}"
    );

    // Another write meanwhile; `refresh` reloads.
    db::table("posts")
        .filter(col("id").eq(post.id))
        .update(samavaya::values! { views: 100 })
        .await?;
    post.refresh().await?;
    assert_eq!(post.views, 100);

    // A query: every matching row, in one statement.
    let updated = update!(Post::query().filter(Post::views.lt(10)) { views += 1, body: "bulk" }).await?;
    assert_eq!(updated, 3);
    let counted = Post::query().filter(Post::views.ge(100)).set(Post::views, 0).await?;
    assert_eq!(counted, 1);
    assert_eq!(Post::query().filter(Post::body.eq("bulk")).count().await?, 3);

    // A typed expression as the new value.
    let bulk = || Post::query().filter(Post::body.eq("bulk"));
    let before = bulk().sum(Post::views).await?.expect("views");
    let doubled = update!(bulk() { views: Post::views.mul(2) }).await?;
    assert_eq!(doubled, 3);
    assert_eq!(bulk().sum(Post::views).await?, Some(before * 2));
    bulk().set(Post::views, Post::views.div(2)).await?;
    assert_eq!(bulk().sum(Post::views).await?, Some(before));
    Ok(())
}

async fn deletes() -> Result<()> {
    let post = Post::first_where(Post::title.eq("Built")).await?.expect("built");
    post.delete().await?;
    assert_eq!(Post::query().count().await?, 3);

    let keys = Post::query().order_by(Post::id).pluck(Post::id).await?;
    assert_eq!(Post::destroy([keys[0], keys[1]]).await?, 2);
    assert_eq!(Post::all().await?.len(), 1);
    Ok(())
}

async fn hooks() -> Result<()> {
    // `creating` derives the key.
    let mut tag = create!(Tag {
        name: "Rust Lang",
        locked: false
    })
    .await?;
    assert_eq!(tag.slug, "rust-lang");

    // `updating` sees the changes and can change the model too.
    update!(tag { name: "  Rust  " }).await?;
    assert_eq!(tag.name, "Rust");
    assert_eq!(Tag::find("rust-lang").await?.map(|t| t.name), Some("Rust".into()));

    // A hook's error stops the write and leaves the model as it was.
    update!(tag { locked: true }).await?;
    let rejected = update!(tag { name: "Other" }).await;
    assert!(rejected.is_err());
    assert_eq!(tag.name, "Rust");
    assert!(tag.clone().delete().await.is_err());
    assert!(Tag::find("rust-lang").await?.is_some());
    Ok(())
}

async fn helpers() -> Result<()> {
    let survivor = Post::all().await?.remove(0);
    let existing = Post::query()
        .filter(Post::title.eq(&survivor.title))
        .first_or_create(create!(Post { title: "Unused" }))
        .await?;
    assert_eq!(existing.id, survivor.id);
    let made = Post::query()
        .filter(Post::title.eq("Fresh"))
        .first_or_create(create!(Post {
            title: "Fresh",
            views: 7
        }))
        .await?;
    assert_ne!(existing.id, made.id);
    assert_eq!(Post::query().count().await?, 2);

    let updated = Post::query()
        .filter(Post::title.eq("Fresh"))
        .update_or_create(create!(Post {
            title: "Fresh",
            views: 8
        }))
        .await?;
    assert_eq!((updated.id, updated.views), (made.id, 8));
    let created = Post::query()
        .filter(Post::title.eq("Newer"))
        .update_or_create(create!(Post { title: "Newer" }))
        .await?;
    assert_eq!(Post::query().count().await?, 3);

    // Inside a transaction, model writes join it.
    let result: Result<()> = db::transaction(async |_| {
        create!(Post { title: "Rolled back" }).await?;
        Err(Error::other("roll back"))
    })
    .await;
    assert!(result.is_err());
    assert!(Post::first_where(Post::title.eq("Rolled back")).await?.is_none());
    let _ = created;
    Ok(())
}

async fn replicas() -> Result<()> {
    let past = Timestamp::from_second(1_700_000_000).unwrap();
    let original = create!(Post {
        title: "Original",
        body: "Body",
        views: 5,
        published_at: past,
        created_at: past,
        updated_at: past
    })
    .await?;
    assert_eq!(original.created_at, past);

    // Every column but the key and the timestamps; the fields named replace the copies.
    let copy = create!(Post {
        title: "Copy",
        ..original.replicate()
    })
    .await?;
    assert_ne!(copy.id, original.id);
    assert_eq!(
        (copy.title.as_str(), copy.body.as_deref(), copy.views, copy.published_at),
        ("Copy", Some("Body"), 5, Some(past))
    );
    assert!(copy.created_at > past && copy.updated_at > past);

    // Columns left out get their defaults.
    let bare = create!(Post {
        ..original.replicate().except((Post::body, Post::views))
    })
    .await?;
    assert_eq!(
        (bare.title.as_str(), bare.body.as_deref(), bare.views),
        ("Original", None, 0)
    );
    let bare = create!(Post {
        ..original.replicate().except([Post::published_at])
    })
    .await?;
    assert_eq!(
        (bare.body.as_deref(), bare.published_at, bare.views),
        (Some("Body"), None, 5)
    );

    // Through a builder, a column set before or after the fill wins.
    let built = Post::create()
        .set(Post::title, "Before")
        .fill(original.replicate())
        .set(Post::views, 9)
        .await?;
    assert_eq!((built.title.as_str(), built.views), ("Before", 9));

    // A key the input supplies is left to the create: here, the `creating` hook makes it.
    let tag = create!(Tag {
        name: "First Tag",
        locked: true
    })
    .await?;
    let other = create!(Tag {
        name: "Second Tag",
        ..tag.replicate()
    })
    .await?;
    assert_eq!((other.slug.as_str(), other.locked), ("second-tag", true));

    // An update fills the columns it doesn't set.
    let mut target = create!(Post { title: "Target" }).await?;
    update!(target {
        title: "Kept",
        ..original.replicate().except([Post::views])
    })
    .await?;
    assert_eq!(
        (target.title.as_str(), target.body.as_deref(), target.views),
        ("Kept", Some("Body"), 0)
    );
    Ok(())
}

async fn lists() -> Result<()> {
    // `create!([..])` creates in one transaction and returns the models in order.
    let posts = create!([Post { title: "L1" }, Post { title: "L2", views: 3 }]).await?;
    assert_eq!(
        posts.iter().map(|p| (p.title.as_str(), p.views)).collect::<Vec<_>>(),
        [("L1", 0), ("L2", 3)]
    );
    assert!(posts[0].id < posts[1].id);

    // A failure writes none of them; inside a transaction, it undoes only its own.
    let failed = create!([
        Post { title: "L3" },
        Post {
            id: posts[0].id,
            title: "Taken"
        }
    ])
    .await;
    assert!(failed.is_err());
    assert!(Post::first_where(Post::title.eq("L3")).await?.is_none());
    db::transaction(async |_| {
        let failed = create!([
            Post { title: "L3" },
            Post {
                id: posts[0].id,
                title: "Taken"
            }
        ])
        .await;
        assert!(failed.is_err());
        create!(Post { title: "L4" }).await?;
        Ok(())
    })
    .await?;
    assert!(Post::first_where(Post::title.eq("L3")).await?.is_none());
    assert!(Post::first_where(Post::title.eq("L4")).await?.is_some());

    // Items may be builders' expansions of any form.
    let input = NewPost {
        title: "L5".into(),
        text: None,
        tags: Vec::new(),
    };
    let mixed = create!([
        Post { ..&input },
        Post {
            title: "L6",
            ..original_of(&posts[1])
        }
    ])
    .await?;
    assert_eq!((mixed[0].title.as_str(), mixed[1].views), ("L5", 3));
    assert!(CreateMany::<Post>::new([]).await?.is_empty());
    Ok(())
}

fn original_of(post: &Post) -> samavaya::model::Replica<'_, Post> {
    post.replicate()
}

#[test]
fn fill_structs_list_their_columns() {
    fn assert_fill<T: Fill<Post>>() {}
    assert_fill::<NewPost>();
    assert_fill::<&NewPost>();
}
