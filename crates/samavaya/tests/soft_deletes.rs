//! Local scopes and soft deletes: trashed rows left out of model queries and relations,
//! `with_trashed`, `only_trashed`, restoring and force deleting.
//!
//! One scenario runs against SQLite, and against Postgres and MySQL (or MariaDB) when
//! `SAMAVAYA_POSTGRES_URL` and `SAMAVAYA_MYSQL_URL` are set. The events soft deletes report are
//! covered in `tests/model_events.rs`.

#![cfg(all(feature = "postgres", feature = "mysql", feature = "_sqlite", feature = "jiff"))]

use samavaya::db::{self, Builder, Condition};
use samavaya::driver::any::{AnyKind, AnyPool};
use samavaya::driver::types::jiff::Timestamp;
use samavaya::model::{BelongsTo, HasMany, HasOne, Hooks, create, model, update};
use samavaya::{Dialect, Error, Result};

#[model(table = "sd_authors")]
pub struct Author {
    pub id: i64,
    pub name: String,

    pub articles: HasMany<Article>,
    #[samavaya(with_trashed)]
    pub all_articles: HasMany<Article>,
    #[samavaya(latest_of_many)]
    pub latest_article: HasOne<Option<Article>>,
}

#[model(table = "sd_articles", soft_deletes, hooks)]
pub struct Article {
    pub id: i64,
    pub author_id: i64,
    pub title: String,
    pub votes: i64,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub deleted_at: Option<Timestamp>,

    pub author: BelongsTo<Author>,
    pub comments: HasMany<Comment>,
}

impl Article {
    /// A local scope that filters.
    pub fn popular() -> Condition {
        Article::votes.gt(10)
    }

    /// A local scope that orders and limits.
    pub fn top(query: Builder<Article>) -> Builder<Article> {
        query.order_by(Article::votes.desc()).limit(2)
    }
}

impl Hooks for Article {
    async fn deleting(&self) -> Result<()> {
        if self.title == "Pinned" {
            return Err(Error::other("pinned articles stay"));
        }
        Ok(())
    }

    async fn restoring(&self) -> Result<()> {
        if self.title == "Spam" {
            return Err(Error::other("spam stays deleted"));
        }
        Ok(())
    }
}

#[model(table = "sd_comments")]
pub struct Comment {
    pub id: i64,
    pub article_id: i64,
    pub body: String,

    #[samavaya(with_trashed)]
    pub article: BelongsTo<Article>,
}

#[test]
fn soft_deleting_queries_leave_out_trashed_rows() {
    let sql = |query: Builder<Article>| query.to_sql(Dialect::Postgres).unwrap();
    assert_eq!(
        sql(Article::query().filter(Article::popular())),
        r#"SELECT "sd_articles".* FROM "sd_articles" WHERE "sd_articles"."deleted_at" IS NULL AND "sd_articles"."votes" > $1"#
    );
    assert_eq!(
        sql(Article::query().filter(Article::popular()).with_trashed()),
        r#"SELECT "sd_articles".* FROM "sd_articles" WHERE "sd_articles"."votes" > $1"#
    );
    assert_eq!(
        sql(Article::query().only_trashed()),
        r#"SELECT "sd_articles".* FROM "sd_articles" WHERE "sd_articles"."deleted_at" IS NOT NULL"#
    );
    assert_eq!(
        sql(Article::query().only_trashed().with_trashed()),
        r#"SELECT "sd_articles".* FROM "sd_articles""#
    );

    // A model without soft deletes takes `with_trashed` too, which changes nothing.
    let plain = |query: Builder<Author>| query.to_sql(Dialect::Postgres).unwrap();
    assert_eq!(
        plain(Author::query().filter(Author::name.eq("Ada")).with_trashed()),
        plain(Author::query().filter(Author::name.eq("Ada")))
    );
}

fn run<F: Future>(future: F) -> F::Output {
    karmaio::Runtime::new().expect("runtime").block_on(future)
}

fn targets() -> Vec<(&'static str, String)> {
    let path = std::env::temp_dir().join(format!("samavaya-soft-deletes-{}.db", std::process::id()));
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

const DROP: &str =
    "DROP TABLE IF EXISTS sd_authors; DROP TABLE IF EXISTS sd_articles; DROP TABLE IF EXISTS sd_comments";

async fn create_tables() -> Result<()> {
    let (id, time, text) = match db::default_connection()?.kind() {
        AnyKind::Postgres => ("BIGSERIAL PRIMARY KEY", "TIMESTAMPTZ", "TEXT"),
        AnyKind::MySql => ("BIGINT AUTO_INCREMENT PRIMARY KEY", "DATETIME(6)", "VARCHAR(100)"),
        _ => ("INTEGER PRIMARY KEY AUTOINCREMENT", "TEXT", "TEXT"),
    };
    let sql = format!(
        "{DROP}; \
         CREATE TABLE sd_authors (id {id}, name {text} NOT NULL); \
         CREATE TABLE sd_articles (id {id}, author_id BIGINT NOT NULL, title {text} NOT NULL, \
         votes BIGINT NOT NULL, created_at {time} NOT NULL, updated_at {time} NOT NULL, deleted_at {time}); \
         CREATE TABLE sd_comments (id {id}, article_id BIGINT NOT NULL, body {text} NOT NULL)"
    );
    samavaya::driver::raw_sql(samavaya::driver::AssertSqlSafe(sql))
        .execute(&db::default_connection()?)
        .await?;
    Ok(())
}

#[test]
fn soft_deletes_hide_restore_and_force_delete() {
    for (kind, url) in targets() {
        run(async {
            let name = format!("soft-deletes-{kind}");
            db::register(&name, AnyPool::connect(&url).await.unwrap());
            let result = db::using_connection(&name, async {
                create_tables().await?;
                seed().await?;
                scopes().await?;
                single_models().await?;
                relations().await?;
                bulk_writes().await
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

async fn seed() -> Result<()> {
    let ada = create!(Author { name: "Ada" }).await?;
    for (title, votes) in [("Pinned", 1), ("One", 5), ("Two", 20), ("Three", 30)] {
        create!(Article {
            author_id: ada.id,
            title,
            votes
        })
        .await?;
    }
    let three = Article::first_where(Article::title.eq("Three")).await?.expect("three");
    create!(Comment {
        article_id: three.id,
        body: "Great"
    })
    .await?;
    Ok(())
}

async fn titles(query: Builder<Article>) -> Result<Vec<String>> {
    query.order_by(Article::id).pluck(Article::title).await
}

async fn scopes() -> Result<()> {
    let top = Article::query()
        .filter(Article::popular())
        .scope(Article::top)
        .pluck(Article::title)
        .await?;
    assert_eq!(top, ["Three", "Two"]);
    Ok(())
}

async fn single_models() -> Result<()> {
    // A soft delete sets `deleted_at`; the row stays, but model queries leave it out.
    let three = Article::first_where(Article::title.eq("Three")).await?.expect("three");
    let id = three.id;
    three.delete().await?;
    assert!(Article::find(id).await?.is_none());
    assert_eq!(titles(Article::query()).await?, ["Pinned", "One", "Two"]);
    assert_eq!(
        titles(Article::query().with_trashed()).await?,
        ["Pinned", "One", "Two", "Three"]
    );
    assert_eq!(titles(Article::query().only_trashed()).await?, ["Three"]);
    assert_eq!(db::table("sd_articles").count().await?, 4);

    // A trashed model can still be reloaded and updated.
    let mut three = Article::query().with_trashed().find(id).await?.expect("trashed");
    assert!(three.trashed());
    assert!(three.fresh().await?.is_some_and(|fresh| fresh.trashed()));
    update!(three { votes: 31 }).await?;
    assert_eq!(Article::query().only_trashed().pluck(Article::votes).await?, [31]);

    // Restoring clears `deleted_at`, here and in the database.
    three.restore().await?;
    assert!(!three.trashed());
    assert!(Article::find(id).await?.is_some_and(|article| !article.trashed()));

    // `restoring` can refuse.
    let spam = create!(Article {
        author_id: three.author_id,
        title: "Spam",
        votes: 0
    })
    .await?;
    let spam_id = spam.id;
    spam.delete().await?;
    let mut spam = Article::query().with_trashed().find(spam_id).await?.expect("spam");
    assert!(spam.restore().await.is_err());
    assert!(spam.trashed());

    // A force delete removes the row, even a trashed one.
    spam.force_delete().await?;
    assert!(Article::query().with_trashed().find(spam_id).await?.is_none());

    // `deleting` runs before soft and force deletes alike.
    let pinned = Article::first_where(Article::title.eq("Pinned"))
        .await?
        .expect("pinned");
    assert!(pinned.clone().delete().await.is_err());
    assert!(pinned.force_delete().await.is_err());
    assert_eq!(titles(Article::query()).await?, ["Pinned", "One", "Two", "Three"]);

    // `destroy` soft-deletes too.
    let one = Article::first_where(Article::title.eq("One")).await?.expect("one");
    assert_eq!(Article::destroy([one.id]).await?, 1);
    assert_eq!(titles(Article::query().only_trashed()).await?, ["One"]);
    Ok(())
}

async fn relations() -> Result<()> {
    // "One" and "Three" are trashed: relations leave them out, unless declared `with_trashed`.
    let three = Article::first_where(Article::title.eq("Three")).await?.expect("three");
    three.delete().await?;

    let ada = Author::query()
        .with((Author::articles, Author::all_articles, Author::latest_article))
        .first_or_fail()
        .await?;
    let names = |articles: &[Article]| {
        let mut names = articles.iter().map(|a| a.title.clone()).collect::<Vec<_>>();
        names.sort();
        names
    };
    assert_eq!(names(&ada.articles), ["Pinned", "Two"]);
    assert_eq!(names(&ada.all_articles), ["One", "Pinned", "Three", "Two"]);
    assert_eq!(ada.latest_article.as_ref().map(|a| a.title.as_str()), Some("Two"));
    let counted = Author::query()
        .with_count((Author::articles, Author::all_articles))
        .first_or_fail()
        .await?;
    assert_eq!((counted.articles.count(), counted.all_articles.count()), (2, 4));
    assert_eq!(ada.articles().count().await?, 2);
    assert!(
        Author::query()
            .has_where(Author::articles, Article::title.eq("Three"))
            .first()
            .await?
            .is_none()
    );

    // A comment's article is declared `with_trashed`, so it loads the trashed one.
    let comment = Comment::query().with(Comment::article).first_or_fail().await?;
    assert_eq!(comment.article.title, "Three");
    assert!(comment.article.trashed());

    Article::query().only_trashed().restore().await?;
    Ok(())
}

async fn bulk_writes() -> Result<()> {
    // A query's `delete` soft-deletes, without hooks: "Pinned" goes too.
    assert_eq!(Article::query().filter(Article::votes.lt(25)).delete().await?, 3);
    assert_eq!(titles(Article::query()).await?, ["Three"]);

    // `restore` restores only trashed rows.
    assert_eq!(Article::query().filter(Article::votes.lt(10)).restore().await?, 2);
    assert_eq!(titles(Article::query()).await?, ["Pinned", "One", "Three"]);

    // `force_delete` removes matching rows, trashed or not.
    assert_eq!(Article::query().filter(Article::votes.gt(10)).force_delete().await?, 2);
    assert_eq!(titles(Article::query().with_trashed()).await?, ["Pinned", "One"]);
    Ok(())
}
