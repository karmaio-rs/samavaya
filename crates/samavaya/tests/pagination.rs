//! Pagination: by page number, without the count, and by cursor.
//!
//! One scenario runs against SQLite, and against Postgres and MySQL (or MariaDB) when
//! `SAMAVAYA_POSTGRES_URL` and `SAMAVAYA_MYSQL_URL` are set.

#![cfg(all(feature = "postgres", feature = "mysql", feature = "_sqlite", feature = "jiff"))]

use samavaya::db::{self, col};
use samavaya::driver::any::{AnyKind, AnyPool};
use samavaya::driver::types::jiff::Timestamp;
use samavaya::driver::types::jiff::civil::date;
use samavaya::driver::types::jiff::tz::Offset;
use samavaya::model::{BelongsTo, create, model};
use samavaya::pagination::{Cursor, CursorPaginator};
use samavaya::{Error, FromRow, Result};

#[model(table = "pg_users")]
pub struct User {
    pub id: i64,
    pub name: String,
}

#[model(table = "pg_posts")]
pub struct Post {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
    pub votes: i64,
    pub posted_at: Timestamp,

    pub user: BelongsTo<User>,
}

#[derive(FromRow, Debug, PartialEq)]
struct Row {
    id: i64,
    title: String,
}

fn run<F: Future>(future: F) -> F::Output {
    karmaio::Runtime::new().expect("runtime").block_on(future)
}

fn targets() -> Vec<(&'static str, String)> {
    let path = std::env::temp_dir().join(format!("samavaya-pagination-{}.db", std::process::id()));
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

const DROP: &str = "DROP TABLE IF EXISTS pg_users; DROP TABLE IF EXISTS pg_posts";

async fn create_tables() -> Result<()> {
    let kind = db::default_connection()?.kind();
    let (id, time, text) = match kind {
        AnyKind::Postgres => ("BIGSERIAL PRIMARY KEY", "TIMESTAMPTZ", "TEXT"),
        AnyKind::MySql => ("BIGINT AUTO_INCREMENT PRIMARY KEY", "DATETIME(6)", "VARCHAR(100)"),
        _ => ("INTEGER PRIMARY KEY AUTOINCREMENT", "TEXT", "TEXT"),
    };
    let sql = format!(
        "{DROP}; CREATE TABLE pg_users (id {id}, name {text} NOT NULL); \
         CREATE TABLE pg_posts (id {id}, user_id BIGINT NOT NULL, title {text} NOT NULL, votes BIGINT NOT NULL, \
         posted_at {time} NOT NULL)"
    );
    samavaya::driver::raw_sql(samavaya::driver::AssertSqlSafe(sql))
        .execute(&db::default_connection()?)
        .await?;
    Ok(())
}

#[test]
fn pages_by_number_and_by_cursor() {
    for (kind, url) in targets() {
        run(async {
            let name = format!("pagination-{kind}");
            db::register(&name, AnyPool::connect(&url).await.unwrap());
            let result = db::using_connection(&name, async {
                create_tables().await?;
                seed().await?;
                by_number().await?;
                without_count().await?;
                by_cursor().await?;
                errors().await
            })
            .await;
            let _ = db::query!("DROP TABLE IF EXISTS pg_users; DROP TABLE IF EXISTS pg_posts")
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

/// 23 posts by two users, with repeated votes and times, and times with microseconds.
async fn seed() -> Result<()> {
    let alice = create!(User { name: "Alice" }).await?;
    let bob = create!(User { name: "Bob" }).await?;
    let start = Offset::UTC
        .to_timestamp(date(2026, 12, 10).at(9, 0, 0, 0))
        .unwrap()
        .as_microsecond();
    for i in 0..23_i64 {
        let author = if i % 3 == 0 { &bob } else { &alice };
        let posted_at = Timestamp::from_microsecond(start + (i / 2) * 1_500_123).unwrap();
        create!(Post {
            title: format!("post {:02}", (i * 7) % 23),
            votes: i % 5,
            posted_at,
            user: author
        })
        .await?;
    }
    Ok(())
}

fn ids(posts: &[Post]) -> Vec<i64> {
    posts.iter().map(|post| post.id).collect()
}

async fn by_number() -> Result<()> {
    let query = Post::query().with(Post::user).order_by(Post::id);
    let first = query.paginate(10).await?;
    assert_eq!(ids(first.items()), (1..=10).collect::<Vec<_>>());
    assert_eq!(
        (
            first.total(),
            first.last_page(),
            first.current_page(),
            first.next_page()
        ),
        (23, 3, 1, Some(2))
    );
    // Eager relations load for the page.
    assert_eq!(first.items()[0].user.name, "Bob");

    let last = query.paginate(10).page(3).await?;
    assert_eq!(ids(last.items()), [21, 22, 23]);
    assert_eq!(
        (last.first_item(), last.last_item(), last.has_more_pages()),
        (Some(21), Some(23), false)
    );
    let past = query.paginate(10).page(9).await?;
    assert!(past.is_empty());
    assert_eq!((past.total(), past.first_item()), (23, None));
    assert_eq!(query.paginate(10).page(None).await?.current_page(), 1);

    // Filters, relation queries and `db::table` paginate the same way.
    let bob = User::find_or_fail(2).await?;
    let page = Post::query()
        .filter(Post::votes.ge(3))
        .order_by(Post::id.desc())
        .paginate(4)
        .page(2)
        .await?
        .map(|post| post.id);
    assert_eq!((page.items(), page.total()), (&[10, 9, 5, 4][..], 8));
    assert_eq!(bob.posts_count().await?, 8);
    let page = db::table("pg_posts")
        .select(["id", "title"])
        .order_by("id")
        .paginate::<Row>(5)
        .page(5)
        .await?;
    assert_eq!(page.items().iter().map(|r| r.id).collect::<Vec<_>>(), [21, 22, 23]);
    let page = db::table("pg_posts")
        .filter(col("user_id").eq(2))
        .order_by("id")
        .paginate::<(i64,)>(3)
        .await?;
    assert_eq!((page.total(), page.last_page()), (8, 3));
    Ok(())
}

impl User {
    async fn posts_count(&self) -> Result<u64> {
        Post::query().filter(Post::user_id.eq(self.id)).count().await
    }
}

async fn without_count() -> Result<()> {
    let query = Post::query().order_by(Post::id);
    let page = query.simple_paginate(10).page(2).await?;
    assert_eq!(ids(page.items()), (11..=20).collect::<Vec<_>>());
    assert!(page.has_more_pages());
    let page = query.simple_paginate(10).page(3).await?;
    assert_eq!((page.len(), page.has_more_pages(), page.next_page()), (3, false, None));
    let page = query.simple_paginate(23).await?;
    assert!(!page.has_more_pages());
    Ok(())
}

/// Every page from the first, following next cursors; then back again with previous cursors.
async fn walk(query: &db::Builder<Post>, per_page: u64) -> Result<(Vec<Vec<i64>>, Vec<Vec<i64>>)> {
    let mut forward = Vec::new();
    let mut page: CursorPaginator<Post> = query.cursor_paginate(per_page).await?;
    assert!(page.on_first_page());
    loop {
        forward.push(ids(page.items()));
        let Some(next) = page.next_cursor().cloned() else { break };
        // Cursors travel as text.
        page = query.cursor_paginate(per_page).cursor(next.to_string()).await?;
        assert!(!page.on_first_page());
    }
    let mut backward = vec![ids(page.items())];
    while let Some(previous) = page.previous_cursor().cloned() {
        assert!(previous.points_to_previous());
        page = query.cursor_paginate(per_page).cursor(&previous).await?;
        backward.push(ids(page.items()));
    }
    backward.reverse();
    Ok((forward, backward))
}

async fn by_cursor() -> Result<()> {
    let orders: Vec<db::Builder<Post>> = vec![
        // A model query without an order is ordered by its key.
        Post::query(),
        Post::query().order_by(Post::votes.desc()).order_by(Post::id.desc()),
        Post::query().order_by(Post::title).order_by(Post::id),
        Post::query().order_by(Post::posted_at.desc()).order_by(Post::id),
        Post::query()
            .filter(Post::votes.ne(2))
            .order_by(Post::posted_at)
            .order_by(Post::votes.desc())
            .order_by(Post::id.desc()),
    ];
    for query in &orders {
        let expected = ids(&query.clone().reorder().order_by(Post::id).get().await?);
        let ordered = if query.to_sql(samavaya::Dialect::Postgres)?.contains("ORDER BY") {
            ids(&query.get().await?)
        } else {
            expected.clone()
        };
        for per_page in [4, 7, 23, 30] {
            let (forward, backward) = walk(query, per_page).await?;
            assert_eq!(forward.concat(), ordered, "per page {per_page}: {query:?}");
            assert_eq!(forward, backward, "per page {per_page}");
            assert!(forward.iter().all(|page| page.len() as u64 <= per_page));
        }
        let mut sorted = ordered.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, expected);
    }

    // Eager relations load for each page.
    let page = Post::query().with(Post::user).cursor_paginate(5).await?;
    assert_eq!(page.items()[0].user.name, "Bob");

    // `db::table` queries select their ordered columns as they like.
    let query = db::table("pg_posts").select(["id", "title"]).order_by(col("id").desc());
    let first = query.cursor_paginate::<Row>(10).await?;
    let next = query.cursor_paginate::<Row>(10).cursor(first.next_cursor()).await?;
    assert_eq!(next.items().first().map(|r| r.id), Some(13));
    // Without a selection, rows have every column.
    let page = db::table("pg_posts").order_by("id").cursor_paginate::<Row>(3).await?;
    assert_eq!(page.items().iter().map(|r| r.id).collect::<Vec<_>>(), [1, 2, 3]);
    Ok(())
}

async fn errors() -> Result<()> {
    let bad = Post::query().cursor_paginate(5).cursor("not a cursor").await;
    assert!(matches!(bad, Err(Error::InvalidCursor)), "{bad:?}");

    // A cursor from a query with another order doesn't fit.
    let page = Post::query()
        .order_by(Post::votes)
        .order_by(Post::id)
        .cursor_paginate(5)
        .await?;
    let cursor: Cursor = page.next_cursor().cloned().expect("a next page");
    let other = Post::query().cursor_paginate(5).cursor(cursor).await;
    assert!(matches!(other, Err(Error::InvalidCursor)), "{other:?}");

    let unordered = db::table("pg_posts").cursor_paginate::<Row>(5).await;
    assert!(matches!(unordered, Err(Error::InvalidQuery(_))), "{unordered:?}");
    let empty = Post::query().paginate(0).await;
    assert!(matches!(empty, Err(Error::InvalidQuery(_))), "{empty:?}");
    Ok(())
}
